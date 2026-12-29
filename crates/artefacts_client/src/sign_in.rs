use std::net::Ipv4Addr;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use runtime_client::browser::wait_for_return;
use runtime_protocol::mcp::Secret;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use url::Url;
use uuid::Uuid;

use crate::{
    Address, Problem,
    client::{accept, http, not_artefacts, unreachable, whole},
};

const CLIENT: &str = "workspaces";
/// The service takes no longer name.
const LONGEST_NAME: usize = 60;

/// A sign-in that waits for the person in the browser.
pub struct SignIn {
    address: Address,
    listener: TcpListener,
    returns_to: String,
    verifier: String,
    state: String,
    page: String,
}

#[derive(Deserialize)]
struct Granted {
    access_token: Secret,
}

impl SignIn {
    /// `device` is how the person knows this computer.
    pub async fn start(address: Address, device: &str) -> Result<Self, Problem> {
        let no_port = |error: std::io::Error| Problem::NoPort(error.to_string());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.map_err(no_port)?;
        let port = listener.local_addr().map_err(no_port)?.port();
        let returns_to = format!("http://127.0.0.1:{port}/callback");
        let verifier = random();
        let state = random();
        let device: String = device.trim().chars().take(LONGEST_NAME).collect();
        let mut page = address.at("/oauth/authorize");
        page.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", CLIENT)
            .append_pair("redirect_uri", &returns_to)
            .append_pair("code_challenge", &challenge(&verifier))
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state);
        if !device.is_empty() {
            page.query_pairs_mut().append_pair("device", &device);
        }

        Ok(Self {
            address,
            listener,
            returns_to,
            verifier,
            state,
            page: page.into(),
        })
    }

    /// What to open in the browser.
    pub fn page(&self) -> &str {
        &self.page
    }

    /// Waits for the person, and returns the token of the connection.
    pub async fn finish(self) -> Result<Secret, Problem> {
        let returned = wait_for_return(&self.listener).await;
        let returned = returned.map_err(|error| Problem::NoPort(error.to_string()))?;
        let code = self.code(&returned)?;
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("client_id", CLIENT),
            ("redirect_uri", self.returns_to.as_str()),
            ("code_verifier", self.verifier.as_str()),
        ];
        let request = http(&self.address)?.post(self.address.at("/oauth/token"));
        let answer = request.form(&form).send().await;
        let answer = answer.map_err(|_| unreachable(&self.address))?;
        if answer.status() == reqwest::StatusCode::BAD_REQUEST {
            return Err(Problem::OtherSignIn);
        }

        let answer = accept(&self.address, answer).await?;
        let granted = whole(&self.address, answer).await?;
        let granted: Granted =
            serde_json::from_slice(&granted).map_err(|_| not_artefacts(&self.address))?;
        Ok(granted.access_token)
    }

    /// The code in the address that the browser returned to, if it answers this
    /// sign-in and comes from this service.
    fn code(&self, returned: &str) -> Result<String, Problem> {
        let returned = Url::parse(&self.returns_to).and_then(|base| base.join(returned));
        let returned = returned.map_err(|_| Problem::OtherSignIn)?;
        let value = |name: &str| {
            let mut pairs = returned.query_pairs();
            let (_, value) = pairs.find(|(known, _)| known == name)?;
            Some(value.into_owned())
        };
        let is_ours = value("state").as_ref() == Some(&self.state)
            && value("iss")
                .is_some_and(|issuer| issuer.trim_end_matches('/') == self.address.origin());
        if !is_ours {
            return Err(Problem::OtherSignIn);
        }

        if value("error").is_some() {
            return Err(Problem::NotAllowed);
        }

        value("code").ok_or(Problem::OtherSignIn)
    }
}

/// 244 random bits, in letters that a code verifier may have.
fn random() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn challenge(verifier: &str) -> String {
    BASE64.encode(Sha256::digest(verifier))
}

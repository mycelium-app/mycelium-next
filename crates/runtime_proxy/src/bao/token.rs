//! What OpenBao says about a token, and what the token may do.

use std::{collections::BTreeMap, time::Duration};

use hyper::{
    Method, StatusCode,
    header::{HeaderName, HeaderValue, USER_AGENT},
};
use reqwest::{Client, Url};
use runtime_protocol::{bao::Action, id::Timestamp, mcp::Secret};
use runtime_proxy::messages::bao::{Login, Look, Looked, Operation, Request, TokenState};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::target::{self, Mount, encoded, is_plain};
use crate::git::{
    authority,
    forge::ForgeError,
    request::{pasted, small},
};

pub const TOKEN: HeaderName = HeaderName::from_static("x-vault-token");

/// An agent waits meanwhile, and several tokens may have to be asked about.
const ANSWER_TIME: Duration = Duration::from_secs(10);
const LARGEST_ANSWER: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Answer<T> {
    data: T,
}

#[derive(Deserialize)]
struct Found {
    policies: Option<Vec<String>>,
    identity_policies: Option<Vec<String>>,
    #[serde(default)]
    renewable: bool,
    expire_time: Option<jiff::Timestamp>,
    issue_time: jiff::Timestamp,
    last_renewal: Option<jiff::Timestamp>,
    creation_ttl: u64,
    explicit_max_ttl: Option<u64>,
    period: Option<u64>,
}

#[derive(Deserialize)]
struct FoundMount {
    path: String,
    #[serde(rename = "type")]
    kind: String,
    options: Option<BTreeMap<String, Option<String>>>,
}

/// Sends the token to its own server and nowhere else.
struct Bao<'a> {
    client: &'a Client,
    server: Url,
    token: HeaderValue,
}

/// Its characters can all be in a header, and it is never shown.
pub fn header(token: &Secret) -> Option<HeaderValue> {
    let mut token = HeaderValue::from_str(pasted(token)).ok()?;
    token.set_sensitive(true);

    Some(token)
}

pub async fn check(client: &Client, login: &Login) -> Result<TokenState, ForgeError> {
    Bao::new(client, login)?.state().await
}

pub async fn renew(client: &Client, login: &Login) -> Result<TokenState, ForgeError> {
    let bao = Bao::new(client, login)?;
    bao.ask::<Value>(Method::POST, "auth/token/renew-self", Some(json!({})))
        .await?;

    bao.state().await
}

/// Another machine named the path and what it does there, so neither is relied on.
pub async fn look(client: &Client, look: &Look) -> Result<Looked, ForgeError> {
    let bao = Bao::new(client, &look.login)?;
    if !is_plain(&look.path) {
        return Ok(Looked::NeverPassedOn);
    }

    let operation = match look.request {
        Request::LookUpToken => return Ok(Looked::May(Action::Read)),
        Request::LookUpMount => {
            let mount = bao.mount(&look.path).await?;

            return Ok(mount.map_or(Looked::MayNot, |_| Looked::May(Action::Read)));
        }
        Request::Use { operation, .. } => operation,
    };
    let action = match target::action(operation, &look.path) {
        Err(_) => return Ok(Looked::NeverPassedOn),
        Ok(Some(action)) => action,
        Ok(None) => {
            let Some(mount) = bao.mount(&look.path).await? else {
                return Ok(Looked::MayNot);
            };
            let Some(action) = mount.action(operation, &look.path) else {
                return Ok(Looked::NeverPassedOn);
            };

            action
        }
    };
    if look.is_one_of_several && !bao.may(operation, &look.path).await? {
        return Ok(Looked::MayNot);
    }

    Ok(Looked::May(action))
}

impl<'a> Bao<'a> {
    fn new(client: &'a Client, login: &Login) -> Result<Self, ForgeError> {
        Ok(Self {
            client,
            server: authority::https(&login.address)?,
            token: header(&login.token).ok_or(ForgeError::Token)?,
        })
    }

    async fn ask<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, ForgeError> {
        let mut address = self.server.clone();
        address.set_path(&format!("/v1/{path}"));
        let mut request = self
            .client
            .request(method, address)
            .header(TOKEN, &self.token)
            .header(USER_AGENT, "mycelium-runtime");
        if let Some(body) = body {
            request = request.json(&body);
        }

        let answer = async {
            let reply = request.send().await.ok()?;
            let status = reply.status();

            Some((status, small(reply, LARGEST_ANSWER).await?))
        };
        let answer = timeout(ANSWER_TIME, answer).await.ok().flatten();
        let (status, answer) = answer.ok_or(ForgeError::Unreachable)?;
        match status {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(ForgeError::LoginRefused);
            }
            status => return Err(ForgeError::Status(status.as_u16())),
        }

        serde_json::from_slice(&answer).map_err(|_| ForgeError::NotAForge("OpenBao"))
    }

    async fn state(&self) -> Result<TokenState, ForgeError> {
        let answer = self.ask(Method::GET, "auth/token/lookup-self", None);
        let Answer { data } = answer.await?;
        let Found {
            policies,
            identity_policies,
            renewable,
            expire_time,
            issue_time,
            last_renewal,
            creation_ttl,
            explicit_max_ttl,
            period,
        } = data;
        let most = explicit_max_ttl.filter(|most| *most > 0);
        let mut policies = policies.unwrap_or_default();
        policies.extend(identity_policies.unwrap_or_default());
        policies.sort();
        policies.dedup();
        let given = [period, Some(creation_ttl)].into_iter().flatten();
        let lifetime = given.filter(|given| *given > 0).min().unwrap_or_default();

        Ok(TokenState {
            policies,
            is_renewable: renewable,
            ends_at: expire_time.map(at),
            never_after: most.map(|most| Timestamp(at(issue_time).0 + most.saturating_mul(1000))),
            made_at: at(issue_time),
            renewed_at: last_renewal.map(at),
            lifetime: lifetime.saturating_mul(1000),
        })
    }

    /// `None` if there is none that the token may use.
    async fn mount(&self, path: &str) -> Result<Option<Mount>, ForgeError> {
        let path = format!("sys/internal/ui/mounts/{}", encoded(path));
        let found = self.ask(Method::GET, &path, None).await;
        let Answer::<FoundMount> { data } = match found {
            Err(ForgeError::LoginRefused | ForgeError::Status(404)) => return Ok(None),
            found => found?,
        };
        let version = data.options.and_then(|mut all| all.remove("version")?);

        Ok(Some(Mount {
            path: data.path,
            kind: data.kind,
            has_versions: version.as_deref() == Some("2"),
        }))
    }

    async fn may(&self, operation: Operation, path: &str) -> Result<bool, ForgeError> {
        let (needed, path): (&[&str], _) = match operation {
            Operation::Read => (&["read"], path.to_owned()),
            Operation::List => (&["list"], with_slash(path)),
            Operation::Scan => (&["scan"], with_slash(path)),
            Operation::Write => (&["create", "update"], path.to_owned()),
            Operation::Patch => (&["patch"], path.to_owned()),
            Operation::Delete => (&["delete"], path.to_owned()),
        };
        let asked = json!({ "paths": [path] });
        let answer = self
            .ask(Method::POST, "sys/capabilities-self", Some(asked))
            .await;
        let Answer::<BTreeMap<String, Vec<String>>> { data } = match answer {
            Err(ForgeError::LoginRefused) => return Ok(false),
            answer => answer?,
        };
        let granted = data.get(&path).map_or(&[][..], Vec::as_slice);

        Ok(granted
            .iter()
            .any(|granted| granted == "root" || needed.contains(&granted.as_str())))
    }
}

/// OpenBao checks a list against the path with a slash at its end.
fn with_slash(path: &str) -> String {
    format!("{}/", path.trim_end_matches('/'))
}

fn at(time: jiff::Timestamp) -> Timestamp {
    Timestamp(u64::try_from(time.as_millisecond()).unwrap_or_default())
}

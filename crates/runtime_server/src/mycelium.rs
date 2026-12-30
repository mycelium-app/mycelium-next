//! Reads what a person imports out of a Mycelium, with a login that can do nothing else.

use std::{net::IpAddr, time::Duration};

use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, redirect::Policy};
use runtime_import::{Conversation, Event};
use runtime_protocol::{
    account::SignInPage,
    id::{ChatId, GroupId, ImportedId},
    mcp::Secret,
};
use rustix::system::uname;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::time::{Instant, sleep, timeout};

/// The kind of login that can read chats, and everything else that is imported.
const SETUP: &str = "setup";
/// All that an older Mycelium offers. It can only read chats.
const CHATS: &str = "chats";
const CONNECT_WITHIN: Duration = Duration::from_secs(10);
const ANSWER_WITHIN: Duration = Duration::from_secs(60);
const END_WITHIN: Duration = Duration::from_secs(10);
/// As the standard for this sign-in, RFC 8628, says.
const SLOWER_BY: Duration = Duration::from_secs(5);
const EVENTS_AT_ONCE: usize = 1000;
/// The answers while Mycelium restarts behind a proxy, or wants to be asked less often.
const AWAY: [StatusCode; 4] = [
    StatusCode::TOO_MANY_REQUESTS,
    StatusCode::BAD_GATEWAY,
    StatusCode::SERVICE_UNAVAILABLE,
    StatusCode::GATEWAY_TIMEOUT,
];
/// How long a question is asked again while a person waits for the answer.
const PATIENCE: Duration = Duration::from_secs(4);
/// Mycelium can restart in this time.
const PATIENCE_OF_IMPORT: Duration = Duration::from_secs(120);
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(2);

/// Every text is for a person to read.
#[derive(Debug, Error)]
pub enum Problem {
    #[error("Enter the address of Mycelium, such as https://mycelium.example.com")]
    NoAddress,
    #[error("Enter an address that starts with https://, so that nobody else can read the login")]
    NotSafe,
    #[error("Mycelium could not be reached at {0}. Check the address, then try again")]
    Unreachable(String),
    #[error(
        "Mycelium at {0} does not let Runtime read chats. Check the address, or update Mycelium first"
    )]
    NotOffered(String),
    #[error("The sign-in was refused in Mycelium")]
    Refused,
    #[error("The sign-in was not allowed in time. Sign in again")]
    TooLate,
    #[error("Mycelium does not accept the sign-in any more. Sign in again")]
    SignedOut,
    #[error("Mycelium does not let this sign-in read this")]
    NotAllowed,
    #[error("Mycelium does not have this chat any more")]
    Gone,
    #[error("Mycelium does not have this file any more")]
    FileGone,
    #[error("This Mycelium is too old for this. Update it, then sign in again")]
    TooOld,
    #[error("Mycelium could not answer (status {0}). Try again")]
    Failed(u16),
    #[error("Mycelium at {0} is not available now. Try again in a few minutes")]
    Unavailable(String),
    #[error("Mycelium gave an answer that Runtime cannot read")]
    Unreadable,
}

impl Problem {
    /// Whether nothing else can be read either.
    pub fn is_general(&self) -> bool {
        matches!(
            self,
            Self::Unreachable(_) | Self::Unavailable(_) | Self::SignedOut
        )
    }
}

type Result<T> = std::result::Result<T, Problem>;

/// A login that waits for a person to allow it.
pub struct SignInAttempt {
    client: Client,
    address: String,
    kind: &'static str,
    device: Device,
}

#[derive(Deserialize)]
struct Device {
    device_code: Secret,
    user_code: Secret,
    verification_uri_complete: Secret,
    interval: u64,
    expires_in: u64,
}

impl SignInAttempt {
    pub async fn begin(address: &str) -> Result<Self> {
        let address = origin(address)?;
        let client = client(&address).map_err(|_| Problem::Unreachable(address.clone()))?;
        let ask_for = |kind| {
            client
                .post(format!("{address}/api/v1/device"))
                .json(&json!({
                    "kind": kind,
                    "label": "Mycelium Runtime",
                    "hostname": uname().nodename().to_string_lossy(),
                    "os": "",
                    "arch": "",
                }))
        };
        let mut kind = SETUP;
        let mut answer = send(&address, ask_for(kind)).await?;
        if answer.status().is_client_error() {
            kind = CHATS;
            answer = send(&address, ask_for(kind)).await?;
        }

        if !answer.status().is_success() {
            return Err(match answer.status() {
                status if status.is_server_error() => Problem::Failed(status.as_u16()),
                _ => Problem::NotOffered(address),
            });
        }

        let device: Device = answer
            .json()
            .await
            .map_err(|_| Problem::NotOffered(address.clone()))?;
        if !is_safe(device.verification_uri_complete.expose()) {
            return Err(Problem::Unreadable);
        }

        Ok(Self {
            client,
            address,
            kind,
            device,
        })
    }

    pub fn page(&self) -> SignInPage {
        SignInPage {
            address: self.device.verification_uri_complete.clone(),
            code: Some(self.device.user_code.clone()),
            gives_code: false,
        }
    }

    /// Waits until the person has answered on the page.
    pub async fn finish(self) -> Result<Login> {
        let time_left = Duration::from_secs(self.device.expires_in);
        let allowed = timeout(time_left, self.wait()).await;
        allowed.unwrap_or(Err(Problem::TooLate))
    }

    async fn wait(self) -> Result<Login> {
        #[derive(Deserialize)]
        struct Allowed {
            kind: String,
            token: Secret,
        }

        #[derive(Deserialize)]
        struct NotAllowed {
            error: String,
        }

        let address = format!("{}/api/v1/device/token", self.address);
        let question = json!({ "device_code": self.device.device_code });
        let mut interval = Duration::from_secs(self.device.interval.max(1));
        loop {
            sleep(interval).await;
            let answer = send(&self.address, self.client.post(&address).json(&question)).await;
            let answer = match answer {
                Ok(answer) if answer.status().is_server_error() => continue,
                Err(Problem::Unreachable(_)) => continue,
                answer => answer?,
            };
            if answer.status().is_success() {
                let allowed: Allowed = read(answer).await?;
                let login = Login {
                    client: self.client,
                    address: self.address,
                    token: allowed.token,
                    reads_setup: self.kind == SETUP,
                    patience: PATIENCE,
                };
                if allowed.kind != self.kind {
                    login.end().await;
                    return Err(Problem::Unreadable);
                }

                return Ok(login);
            }

            let answer: NotAllowed = read(answer).await?;
            match answer.error.as_str() {
                "authorization_pending" => {}
                "slow_down" => interval += SLOWER_BY,
                "access_denied" => return Err(Problem::Refused),
                "expired_token" => return Err(Problem::TooLate),
                _ => return Err(Problem::Unreadable),
            }
        }
    }
}

/// Lives only in memory.
#[derive(Clone)]
pub struct Login {
    client: Client,
    address: String,
    token: Secret,
    reads_setup: bool,
    patience: Duration,
}

#[derive(Deserialize)]
pub struct ListedGroup {
    pub id: GroupId,
    pub name: String,
}

#[derive(Deserialize)]
pub struct ListedChat {
    pub id: ChatId,
    #[serde(default)]
    pub title: String,
    pub group_id: Option<GroupId>,
    pub updated_at: jiff::Timestamp,
}

impl Login {
    pub fn address(&self) -> &str {
        &self.address
    }

    /// Asks on for as long as a restart of Mycelium takes.
    pub fn for_import(self) -> Self {
        Self {
            patience: PATIENCE_OF_IMPORT,
            ..self
        }
    }

    pub async fn groups(&self) -> Result<Vec<ListedGroup>> {
        self.get("groups").await
    }

    /// Also the archived ones. Last used first.
    pub async fn chats(&self) -> Result<Vec<ListedChat>> {
        let mut chats: Vec<ListedChat> = self.get("conversations").await?;
        let archived: Vec<ListedChat> = self.get("conversations?archived=true").await?;
        chats.extend(archived);
        chats.sort_by_key(|chat| std::cmp::Reverse(chat.updated_at));
        Ok(chats)
    }

    pub async fn chat(&self, chat: ChatId) -> Result<Conversation> {
        self.get(&format!("conversations/{chat}")).await
    }

    pub async fn events(&self, chat: ChatId) -> Result<Vec<Event>> {
        let mut events = Vec::new();
        let mut after = 0;
        loop {
            let page = format!("conversations/{chat}/events?after={after}&limit={EVENTS_AT_ONCE}");
            let found: Vec<Value> = self.get(&page).await?;
            let Some(last) = found.last() else {
                return Ok(events);
            };
            let last = last["seq"].as_u64().filter(|last| *last > after);
            after = last.ok_or(Problem::Unreadable)?;
            let found = found.into_iter().map(serde_json::from_value);
            let found = found.collect::<serde_json::Result<Vec<Event>>>();
            events.extend(found.map_err(|_| Problem::Unreadable)?);
        }
    }

    /// Everything but chats that can be imported, as Mycelium's setup export says.
    pub async fn setup(&self) -> Result<Map<String, Value>> {
        if !self.reads_setup {
            return Err(Problem::TooOld);
        }

        self.get("export/setup").await
    }

    pub async fn assistant_file(&self, assistant: ImportedId, path: &str) -> Result<Vec<u8>> {
        if !self.reads_setup {
            return Err(Problem::TooOld);
        }

        let path = in_address(path).ok_or(Problem::FileGone)?;
        let path = format!("export/setup/assistants/{assistant}/files/{path}");
        let (status, file) = self.ask(&path).await?;
        match status {
            status if status.is_success() => Ok(file),
            StatusCode::NOT_FOUND => Err(Problem::FileGone),
            status => Err(refused(status)),
        }
    }

    /// `None` if Mycelium does not give it.
    pub async fn picture(&self, digest: &str) -> Result<Option<Vec<u8>>> {
        if !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(None);
        }

        let (status, picture) = self.ask(&format!("attachments/{digest}")).await?;
        match status {
            status if status.is_success() => Ok(Some(picture)),
            StatusCode::UNAUTHORIZED => Err(Problem::SignedOut),
            status if status.is_server_error() => Err(Problem::Failed(status.as_u16())),
            _ => Ok(None),
        }
    }

    /// Makes Mycelium forget the login. Without an answer it ends after a day.
    pub async fn end(self) {
        let request = self.client.post(format!("{}/auth/logout", self.address));
        let request = request.bearer_auth(self.token.expose());
        let _ = timeout(END_WITHIN, request.send()).await;
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let (status, answer) = self.ask(path).await?;
        match status {
            status if status.is_success() => {
                serde_json::from_slice(&answer).map_err(|_| Problem::Unreadable)
            }
            StatusCode::NOT_FOUND => Err(Problem::Gone),
            status => Err(refused(status)),
        }
    }

    /// Asks again while Mycelium is away, also if it goes in the middle of an answer.
    async fn ask(&self, path: &str) -> Result<(StatusCode, Vec<u8>)> {
        let give_up_at = Instant::now() + self.patience;
        loop {
            let answer = self.ask_once(path).await;
            if !matches!(&answer, Err(problem) if problem.is_general())
                || Instant::now() >= give_up_at
            {
                return answer;
            }

            sleep(TRY_AGAIN_AFTER).await;
        }
    }

    async fn ask_once(&self, path: &str) -> Result<(StatusCode, Vec<u8>)> {
        let request = self.client.get(format!("{}/api/v1/{path}", self.address));
        let answer = send(&self.address, request.bearer_auth(self.token.expose())).await?;
        let status = answer.status();
        if AWAY.contains(&status) {
            return Err(Problem::Unavailable(self.address.clone()));
        }

        let answer = answer.bytes().await;
        let answer = answer.map_err(|_| Problem::Unreachable(self.address.clone()))?;
        Ok((status, answer.into()))
    }
}

fn refused(status: StatusCode) -> Problem {
    match status {
        StatusCode::UNAUTHORIZED => Problem::SignedOut,
        StatusCode::FORBIDDEN => Problem::NotAllowed,
        status => Problem::Failed(status.as_u16()),
    }
}

/// The path of a file as the end of an address. `None` if it could lead to another
/// address.
fn in_address(path: &str) -> Option<String> {
    let mut address = String::new();
    for name in path.split('/') {
        if matches!(name, "" | "." | "..") {
            return None;
        }

        if !address.is_empty() {
            address.push('/');
        }

        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                address.push(char::from(byte));
            } else {
                address.push_str(&format!("%{byte:02X}"));
            }
        }
    }

    Some(address)
}

/// Follows no redirect, which could take the login to another address. An address
/// without https is on this machine, and a proxy could read the login on the way there.
fn client(address: &str) -> reqwest::Result<Client> {
    let client = Client::builder()
        .connect_timeout(CONNECT_WITHIN)
        .read_timeout(ANSWER_WITHIN)
        .redirect(Policy::none());
    let client = if address.starts_with("https://") {
        client
    } else {
        client.no_proxy()
    };
    client.build()
}

async fn send(address: &str, request: RequestBuilder) -> Result<Response> {
    let answer = request.send().await;
    answer.map_err(|_| Problem::Unreachable(address.to_owned()))
}

async fn read<T: DeserializeOwned>(answer: Response) -> Result<T> {
    answer.json().await.map_err(|_| Problem::Unreadable)
}

fn origin(address: &str) -> Result<String> {
    let address = address.trim();
    if address.is_empty() {
        return Err(Problem::NoAddress);
    }

    let address = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let url = Url::parse(&address).map_err(|_| Problem::NoAddress)?;
    if !is_safe(&address) {
        return Err(Problem::NotSafe);
    }

    Ok(url.origin().ascii_serialization())
}

/// Whether nobody between this machine and the address can read along.
fn is_safe(address: &str) -> bool {
    let Ok(url) = Url::parse(address) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    let is_here = host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback());
    url.scheme() == "https" || (url.scheme() == "http" && is_here)
}

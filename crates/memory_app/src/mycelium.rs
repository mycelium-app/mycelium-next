//! Reads memories out of Mycelium, once the person has allowed it there.
//!
//! The token stays in here, and nothing about it is logged.

use std::{thread, time::Duration};

use jiff::Timestamp;
use memory_protocol::memory::MemoryId;
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url, redirect::Policy};
use runtime_protocol::id::{ChatId, GroupId};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use tokio::{
    sync::mpsc,
    time::{sleep, timeout},
};

const PATIENCE: Duration = Duration::from_secs(30);
const SLOWER: Duration = Duration::from_secs(5);
const ATTEMPTS: usize = 3;
const END_WITHIN: Duration = Duration::from_secs(5);
const NO_ANSWER: &str =
    "Nothing answers at this address. Check it, and that Mycelium is running, then sign in again";
const NOT_READY: &str =
    "No Mycelium that can hand over memories answers here. Check the address, or update Mycelium";
const EXPIRED: &str = "The approval was not given in time. Sign in again";

/// How far it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The person has to approve the import at this address.
    Approve(String),
    /// The last step.
    Read(Read),
    /// The last step. What went wrong and how to fix it.
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Read {
    pub memories: Vec<Exported>,
    /// How many only some models may read. Nothing else is kept of them, because
    /// here every model could.
    pub staying: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Exported {
    pub id: MemoryId,
    pub text: String,
    /// Every group may read it, and `groups` is empty.
    pub global: bool,
    /// Those that may read it otherwise. None if its group was deleted.
    pub groups: Vec<ExportedGroup>,
    pub project: Option<String>,
    pub author: Author,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct ExportedGroup {
    pub name: String,
    pub id: GroupId,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Author {
    /// `None` once that chat was deleted.
    pub chat_id: Option<ChatId>,
}

#[derive(Deserialize)]
struct Device {
    device_code: String,
    verification_uri_complete: String,
    interval: u64,
    expires_in: u64,
}

#[derive(Deserialize)]
struct Allowed {
    token: String,
}

#[derive(Deserialize)]
struct Refusal {
    error: String,
}

#[derive(Deserialize)]
struct Page {
    memories: Vec<Listed>,
    next: Option<String>,
}

#[derive(Deserialize)]
struct Listed {
    models: Models,
    #[serde(flatten)]
    memory: Exported,
}

/// Which models may read a memory.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Models {
    Cloud,
    #[serde(other)]
    Some,
}

/// Signs in to the Mycelium at `address` and reads its memories. `computer` is
/// what the person is asked to approve.
pub fn read(address: String, computer: String) -> mpsc::UnboundedReceiver<Step> {
    let (steps, received) = mpsc::unbounded_channel();
    let work = move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build();
        let Ok(runtime) = runtime else {
            let _ = steps.send(Step::Failed(
                "The import could not start. Try again".to_owned(),
            ));
            return;
        };
        runtime.block_on(read_into(steps, &address, &computer));
    };
    drop(thread::spawn(work));
    received
}

/// Ends early when the receiver is dropped. Also then it ends the login.
pub async fn read_into(steps: mpsc::UnboundedSender<Step>, address: &str, computer: &str) {
    let login = tokio::select! {
        () = steps.closed() => return,
        login = sign_in(address, computer, &steps) => login,
    };
    let login = match login {
        Ok(login) => login,
        Err(problem) => {
            let _ = steps.send(Step::Failed(problem));
            return;
        }
    };

    tokio::select! {
        () = steps.closed() => {}
        read = login.memories() => {
            let _ = steps.send(read.map_or_else(Step::Failed, Step::Read));
        }
    }

    login.end().await;
}

async fn sign_in(
    address: &str,
    computer: &str,
    steps: &mpsc::UnboundedSender<Step>,
) -> Result<Login, String> {
    let mycelium = Mycelium::at(address)?;
    let device = mycelium.start_sign_in(computer).await?;
    let approve = Url::parse(&device.verification_uri_complete);
    let approve = approve.ok().filter(is_private).ok_or(NOT_READY)?;
    let _ = steps.send(Step::Approve(approve.into()));
    let life = Duration::from_secs(device.expires_in);
    let token = timeout(life, mycelium.wait_for_token(&device)).await;
    let token = token.map_err(|_| EXPIRED)??;
    Ok(Login {
        mycelium,
        token,
        pause: Duration::from_secs(device.interval),
    })
}

struct Mycelium {
    client: Client,
    origin: String,
}

impl Mycelium {
    fn at(address: &str) -> Result<Self, String> {
        let address = address.trim();
        let address = match address.contains("://") {
            true => address.to_owned(),
            false => format!("https://{address}"),
        };
        let address = Url::parse(&address)
            .map_err(|_| "Enter the address of Mycelium, such as https://mycelium.example.com")?;
        if !is_private(&address) {
            return Err("Enter an address that starts with https://".to_owned());
        }

        // A redirect could lead the token to another site.
        let client = Client::builder().redirect(Policy::none()).timeout(PATIENCE);
        // A proxy could read what is sent unencrypted, and does not reach this computer.
        let client = match is_here(&address) {
            true => client.no_proxy(),
            false => client,
        };
        Ok(Self {
            client: client
                .build()
                .map_err(|_| "The import could not start. Try again")?,
            origin: address.origin().ascii_serialization(),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.origin)
    }

    async fn start_sign_in(&self, computer: &str) -> Result<Device, String> {
        let start = self.client.post(self.url("device")).json(&json!({
            "kind": "memories",
            "label": "Memories",
            "hostname": computer,
            "os": "",
            "arch": "",
        }));
        let answer = send(start).await?;
        let status = answer.status();
        let is_unknown = matches!(status.as_u16(), 400 | 404 | 405 | 422);
        if status.is_redirection() || is_unknown {
            return Err(NOT_READY.to_owned());
        }

        read_answer(answer).await
    }

    /// Asks until the person has decided. An answer that does not come is not a
    /// decision.
    async fn wait_for_token(&self, device: &Device) -> Result<String, String> {
        let mut pause = Duration::from_secs(device.interval);
        loop {
            sleep(pause).await;
            let ask = self.client.post(self.url("device/token"));
            let ask = ask.json(&json!({ "device_code": device.device_code }));
            let Ok(answer) = send(ask).await else {
                continue;
            };
            let status = answer.status();
            if status.is_success() {
                return read_answer(answer).await.map(|Allowed { token }| token);
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                pause += SLOWER;
                continue;
            }

            if status.is_server_error() {
                continue;
            }

            let refusal: Refusal = answer.json().await.map_err(|_| NOT_READY)?;
            match refusal.error.as_str() {
                "authorization_pending" => {}
                "access_denied" => {
                    return Err(
                        "The import was denied in Mycelium. Sign in again to approve it".to_owned(),
                    );
                }
                _ => return Err(EXPIRED.to_owned()),
            }
        }
    }
}

struct Login {
    mycelium: Mycelium,
    token: String,
    /// Between two attempts.
    pause: Duration,
}

impl Login {
    async fn memories(&self) -> Result<Read, String> {
        let mut read = Read::default();
        let mut after: Option<String> = None;
        loop {
            let page = self.page(after.as_deref()).await?;
            let page: Page = read_answer(page).await?;
            for listed in page.memories {
                match listed.models {
                    Models::Cloud => read.memories.push(listed.memory),
                    Models::Some => read.staying += 1,
                }
            }

            after = page.next;
            if after.is_none() {
                return Ok(read);
            }
        }
    }

    /// Asks again after a short outage, so that the person need not approve twice.
    async fn page(&self, after: Option<&str>) -> Result<Response, String> {
        let mut attempt = 1;
        loop {
            let address = self.mycelium.url("export/memories");
            let page = self.mycelium.client.get(address);
            let page = page.bearer_auth(&self.token).query(&[("after", after)]);
            let answer = send(page).await;
            let is_outage = match &answer {
                Ok(answer) => answer.status().is_server_error(),
                Err(_) => true,
            };
            if !is_outage || attempt == ATTEMPTS {
                return answer;
            }

            attempt += 1;
            sleep(self.pause).await;
        }
    }

    /// Asks Mycelium to forget the login. Older versions refuse, which does not
    /// matter to the import.
    async fn end(self) {
        let address = format!("{}/auth/logout", self.mycelium.origin);
        let request = self.mycelium.client.post(address).bearer_auth(self.token);
        let _ = timeout(END_WITHIN, request.send()).await;
    }
}

/// Whether nobody on the way can read what is sent there.
fn is_private(address: &Url) -> bool {
    address.scheme() == "https" || (address.scheme() == "http" && is_here(address))
}

fn is_here(address: &Url) -> bool {
    let host = address.host_str().unwrap_or_default();
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

async fn send(request: RequestBuilder) -> Result<Response, String> {
    request.send().await.map_err(|_| NO_ANSWER.to_owned())
}

async fn read_answer<T: DeserializeOwned>(answer: Response) -> Result<T, String> {
    let status = answer.status();
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        return Err("Mycelium no longer allows this import. Sign in again".to_owned());
    }

    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err("Mycelium was asked too often. Wait a minute, then sign in again".to_owned());
    }

    if !status.is_success() {
        let status = status.as_u16();
        return Err(format!(
            "Mycelium answered with an error ({status}). Try again later"
        ));
    }

    answer.json().await.map_err(|_| NOT_READY.to_owned())
}

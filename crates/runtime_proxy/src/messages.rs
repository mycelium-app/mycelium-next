//! What the server and `runtime_proxy` say to each other: one JSON line each
//! way at the start of a connection to a Unix socket.

pub mod bao;
pub mod git;

use std::{collections::BTreeSet, fmt, io};

use runtime_protocol::{
    account::{OfferedModel, Spending},
    git::{CheckedToken, FoundRepository},
    id::{AccountId, ChatId, MachineId, ModelId, Timestamp},
    settings::ApiFormat,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const LONGEST_LINE: u64 = 16 * 1024 * 1024;

/// Every line that the server gets on its socket. The answer to each kind is its own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Asked {
    Model(Question),
    Git(git::Question),
    Bao(bao::Question),
}

/// Sent to the server's socket for each request an agent makes to a provider.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub caller: Caller,
    pub format: ApiFormat,
    /// Every model the request names. All of them must be allowed.
    pub models: BTreeSet<ModelId>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Caller {
    /// What an agent on this machine gave as its key. It may be made up.
    Pass(String),
    /// As the server said in [`Command::Serve`].
    Chat { machine: MachineId, chat: ChatId },
}

impl fmt::Debug for Caller {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pass(_) => formatter.write_str("Pass(hidden)"),
            Self::Chat { machine, chat } => write!(formatter, "Chat({machine}, {chat})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Only on a control plane node, because it holds the key. What the request
    /// costs is counted for `account`.
    Call {
        account: AccountId,
        provider: Provider,
    },
    /// The rest of this connection is HTTP/1.1. The server carries its bytes to
    /// a control plane node, and gives them to the proxy there after a
    /// [`Command::Serve`].
    PassOn,
    /// `reason` is shown to the agent.
    Refuse { reason: String },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    /// Up to and including its version, such as `https://example.com/api/v1`.
    pub address: String,
    pub key: String,
}

impl fmt::Debug for Provider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Provider(hidden)")
    }
}

/// Sent to the proxy's socket by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// Answered with [`Reply::Status`].
    Status,
    /// Answered with [`Reply::Models`] or [`Reply::Failed`].
    ListModels(Provider),
    /// Answered with [`Reply::KeyChecked`], or [`Reply::Failed`] if the provider
    /// cannot be reached. Never makes a request that costs money.
    CheckKey(Provider),
    /// Answered with [`Reply::Key`] or [`Reply::Failed`].
    ReadKey {
        account: AccountId,
        provider: Provider,
    },
    /// Has no reply line. The rest of the connection is HTTP/1.1 from this
    /// chat's agent, which the server has already checked.
    Serve { machine: MachineId, chat: ChatId },
    /// The same for one request of Git.
    ServeGit(git::Serve),
    /// Answered with [`Reply::Certificate`] or [`Reply::Failed`].
    UseGitServers(git::Servers),
    /// Whether a token works, and whose it is. Answered with [`Reply::TokenChecked`],
    /// [`Reply::LoginRefused`] or [`Reply::Failed`].
    CheckToken(git::Login),
    /// Answered with [`Reply::Repositories`], [`Reply::LoginRefused`] or [`Reply::Failed`].
    ListRepositories(git::ListRepositories),
    /// Whether a login reaches a repository. Answered with [`Reply::LoginAccepted`], with
    /// [`Reply::LoginRefused`] also if the repository does not exist, or with
    /// [`Reply::Failed`] if the server does not say.
    TryLogin(git::TryLogin),
    /// Has no reply line, as [`Command::ServeGit`], for one request to OpenBao.
    ServeBao(bao::Serve),
    /// The same as [`Command::UseGitServers`], with a certificate of its own.
    UseBaoServers(git::Servers),
    /// Answered with [`Reply::BaoToken`], [`Reply::LoginRefused`] or [`Reply::Failed`].
    CheckBaoToken(bao::Login),
    /// Lets a token live longer, and then answers as [`Command::CheckBaoToken`].
    RenewBaoToken(bao::Login),
    /// Answered with [`Reply::Looked`] or [`Reply::Failed`].
    LookAtBao(bao::Look),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// `port` on 127.0.0.1 is where agents send their requests.
    Status {
        port: u16,
        version: String,
    },
    Models(Vec<OfferedModel>),
    KeyChecked(KeyCheck),
    Key(KeyState),
    /// What an agent's program has to trust, as PEM, for the addresses in the command only.
    /// It stays the same for the same hosts, also after a restart.
    Certificate {
        pem: String,
    },
    TokenChecked(CheckedToken),
    Repositories {
        found: Vec<FoundRepository>,
        next: Option<String>,
    },
    LoginAccepted,
    BaoToken(bao::TokenState),
    Looked(bao::Looked),
    /// The Git server or OpenBao refuses the token.
    LoginRefused,
    Failed {
        reason: String,
    },
}

/// Each `reason` is for a person to read, and has nothing of the key in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyCheck {
    /// The provider accepts this key and not any other.
    Works,
    Refused {
        reason: String,
    },
    /// The provider answers, but does not say whether the key is good.
    Unknown {
        reason: String,
    },
}

/// What the calls of one machine cost since the start of a calendar month in UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counted {
    /// In millionths of a US dollar.
    pub used: u64,
    pub since: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyState {
    /// What the provider said last. `None` until this proxy has made a request
    /// with the key.
    pub works: Option<bool>,
    /// [`Spending::ThroughRuntime`] is the same as `counted`. `None` if there is nothing
    /// to go by.
    pub spending: Option<Spending>,
    /// This machine's calls, also if the provider says what the key has spent. `None`
    /// if no price is known.
    #[serde(default)]
    pub counted: Option<Counted>,
    /// In millionths of a US dollar. `None` if the provider does not tell this key, or
    /// not in time.
    pub credits_left: Option<u64>,
}

pub async fn write<M: Serialize>(
    stream: &mut (impl AsyncWrite + Unpin),
    message: &M,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stream.write_all(&line).await?;

    stream.flush().await
}

/// Takes one line and nothing after it. The stream has to stay in its reader,
/// which may already hold what follows.
pub async fn read<M: DeserializeOwned>(stream: &mut (impl AsyncBufRead + Unpin)) -> io::Result<M> {
    let mut line = Vec::new();
    stream
        .take(LONGEST_LINE)
        .read_until(b'\n', &mut line)
        .await?;
    if line.last() != Some(&b'\n') {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }

    Ok(serde_json::from_slice(&line)?)
}

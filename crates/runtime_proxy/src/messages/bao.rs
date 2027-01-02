//! What the two say about the OpenBao requests of agents.

use std::fmt;

use runtime_protocol::{
    bao::Action,
    id::{ChatId, MachineId, Timestamp},
    mcp::Secret,
};
use serde::{Deserialize, Serialize};

use super::Caller;

/// Sent to the server's socket for each request of an agent's `bao`. Answered with an
/// [`Answer`]. A request that is never passed on is refused before, and nobody is asked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub caller: Caller,
    /// Such as `https://bao.example.com`.
    pub server: String,
    /// Such as `secret/data/harvest`, with nothing encoded, no `..` and no empty part. A
    /// list may end in a slash.
    pub path: String,
    pub request: Request,
    /// On a control plane node: [`Serve::number`]. Otherwise `None`.
    pub number: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// What the token itself may do and until when. The answer comes without the token.
    LookUpToken,
    /// What `bao kv` asks first: which engine keeps the path.
    LookUpMount,
    Use {
        operation: Operation,
        /// `None` if only the mounts of the server tell, as in [`Look`].
        action: Option<Action>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Read,
    List,
    /// A list with everything below it.
    Scan,
    /// A `POST` or a `PUT`.
    Write,
    Patch,
    Delete,
}

/// The server can take as long as a person needs, as for Git.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Only on a control plane node. The proxy sends one [`Ended`](super::git::Ended) on
    /// this connection when the request is over.
    Call { token: Secret },
    /// The rest of this connection is HTTP/1.1. The server carries its bytes to a control
    /// plane node, and gives them to the proxy there after a [`Serve`].
    PassOn,
    /// `bao` prints `reason`.
    Refuse { reason: String },
}

/// What a control plane node's server has checked about a request from another machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Serve {
    pub machine: MachineId,
    pub chat: ChatId,
    /// Of this one request. It comes back in the [`Question`].
    pub number: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    /// Such as `https://bao.example.com`.
    pub address: String,
    pub token: Secret,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Login(hidden)")
    }
}

/// Whether a token may do something, and what that is. It changes nothing on the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub login: Login,
    pub path: String,
    pub request: Request,
    /// Ask about the policies of the token too. A token without the policy `default` may not
    /// be able to say.
    pub is_one_of_several: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Looked {
    May(Action),
    /// The policies of the token do not allow it, or there is nothing at the path.
    MayNot,
    /// The path belongs to the server's own system or to its logins.
    NeverPassedOn,
}

/// What OpenBao says about a token, without the token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenState {
    pub policies: Vec<String>,
    pub is_renewable: bool,
    /// `None` if it never ends.
    pub ends_at: Option<Timestamp>,
    /// When it ends however often it is renewed, if OpenBao says so.
    pub never_after: Option<Timestamp>,
    pub made_at: Timestamp,
    pub renewed_at: Option<Timestamp>,
    /// In milliseconds: how long it lives from when it is made or renewed, if nothing limits
    /// it.
    pub lifetime: u64,
}

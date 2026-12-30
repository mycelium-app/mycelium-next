//! What a window and the server say to each other on a channel.

use runtime_protocol::app::{Address, Record};
use serde::{Deserialize, Serialize};

use crate::{action::Action, id::AgentId, import::Found};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromWindow {
    /// The server answers with every record the window may see, also if there are
    /// none, and reports each change from then on.
    Open,
    /// The window has read the last records, and more may come.
    Next,
    /// Answered by [`FromServer::Done`] or [`FromServer::Refused`].
    Act { request: u64, action: Action },
    /// What is in a folder of the agent's chat, answered by
    /// [`FromServer::Files`]. Only the machine of the chat can answer.
    ListFiles {
        request: u64,
        agent: AgentId,
        /// Below the chat's folder. Empty is that folder itself.
        folder: String,
    },
    /// Answered by [`FromServer::File`].
    ReadFile {
        request: u64,
        agent: AgentId,
        path: String,
    },
    /// Which agents Mycelium has, with the login of this machine. Answered by
    /// [`FromServer::InMycelium`] for each and then [`FromServer::Done`], or by
    /// [`FromServer::MyceliumNeeds`].
    FindInMycelium { request: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromServer {
    Records {
        changed: Vec<Record>,
        gone: Vec<Address>,
        /// More follow once the window asks with [`FromWindow::Next`].
        more: bool,
    },
    Reach(Reach),
    /// The records that the action changed were sent before this.
    Done {
        request: u64,
    },
    Refused {
        request: u64,
        /// What went wrong and how to fix it, for a person to read.
        message: String,
    },
    Files {
        request: u64,
        files: Vec<File>,
    },
    File {
        request: u64,
        /// `None` if it is not text, or too long to show.
        text: Option<String>,
    },
    InMycelium {
        request: u64,
        found: Box<Found>,
    },
    MyceliumNeeds {
        request: u64,
        needs: Needs,
    },
}

/// What a person has to do before the agents of Mycelium can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Needs {
    SignIn,
    /// Mycelium is too old to give its agents.
    Update,
}

/// Whether anything can be changed at the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    Store,
    /// Too few machines are reachable. What was there can be read.
    OutOfReach,
    /// This machine is in no network, and agents need one.
    NoNetwork,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct File {
    pub is_folder: bool,
    pub name: String,
}

//! What the two say about the Git requests of agents.

use std::{collections::BTreeSet, fmt};

use runtime_protocol::{
    git::{Forge, GitRef, RepositorySearch},
    id::{ChatId, MachineId},
    mcp::Secret,
};
use serde::{Deserialize, Serialize};

use super::Caller;

/// Sent to the server's socket for each request that Git makes. Answered with an
/// [`Answer`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub caller: Caller,
    pub session: Session,
    /// The HTTPS address without `.git`, such as `https://git.example.com/sam/harvest`.
    /// It has no login, no query, no `..` and nothing encoded. The server finds the tool
    /// that it belongs to, and refuses if there is none.
    pub repository: String,
    pub request: Request,
    /// Nobody is to be asked again: the server let an earlier request of this session
    /// fetch from this repository, or do the same with its files. On a control plane node:
    /// what [`Serve::allowed`] said. A denied request stays denied.
    pub allowed: bool,
}

/// One Git command on one repository, with all of its requests. Made up at random by the
/// proxy of the chat's machine. Files of LFS have a session of their own, which ends when
/// none were sent for a minute.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Session(pub String);

/// A command makes several of these, in this order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// What a clone or a fetch starts with, and all that `git ls-remote` does. The rule for
    /// fetching counts.
    ListForFetch,
    /// Can come more than once in a session. `is_clone` if the agent names nothing that it
    /// has. That is a clone, or a file that a partial clone left out.
    Fetch {
        is_clone: bool,
    },
    /// What a push starts with. Refused if pushing and deleting are both denied. Nobody
    /// is asked.
    ListForPush,
    Push(Push),
    /// Files of LFS. The rule for fetching counts.
    DownloadFiles(Files),
    /// Files of LFS, sent before the push that names them. The rule for pushing counts.
    UploadFiles {
        files: Files,
        /// What the push is for. `None` if Git LFS does not say, and once the session is
        /// allowed.
        reference: Option<GitRef>,
    },
}

/// Never without a change.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Push {
    /// Each needs its own rule: a push that also deletes needs both.
    pub changes: Vec<Change>,
    /// From `git push -o`. They can make the Git server do more, such as merge the branch
    /// later, so a person has to see them.
    pub options: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub reference: GitRef,
    pub kind: ChangeKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Create,
    /// Also if it replaces commits, which cannot be told from here.
    Update,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Files {
    pub count: u64,
    /// `None` if Git did not say.
    pub bytes: Option<u64>,
}

/// The server can take as long as a person needs. If the agent leaves meanwhile, the proxy
/// closes the connection, and the person needs to be asked no longer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The proxy calls the Git server. Without a login the agent gets only what everyone
    /// can read. Git prints `without_login` where the server refuses with 401, 403 or 404,
    /// the same for each, so a private repository looks like one that does not exist. With
    /// `None` it prints that there is no repository. With a login it has no effect.
    ///
    /// The proxy sends one [`Ended`] on this connection when the request is over. If it
    /// closes without, how the request ended is not known.
    Call {
        login: Option<Secret>,
        without_login: Option<String>,
    },
    /// The rest of this connection is HTTP/1.1. The server carries its bytes to a control
    /// plane node, and gives them to the proxy there after a [`Serve`].
    PassOn,
    /// Git prints `reason`, for a push once for each branch.
    Refuse { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    Succeeded,
    /// The Git server took the push, but not these.
    Rejected(Vec<GitRef>),
    /// The Git server refuses the login.
    LoginRefused,
    /// The Git server refused the request with this status.
    Refused {
        status: u16,
    },
    /// The Git server did not answer, or the connection to it broke.
    Unreachable,
}

/// What a control plane node's server has checked about a request from another machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Serve {
    pub machine: MachineId,
    pub chat: ChatId,
    /// These two are as the chat's machine said, and come back in the [`Question`].
    pub session: Session,
    pub allowed: bool,
}

/// Every Git server of the network, by its web address. It replaces what was sent before,
/// also for agents that already run. Answered with
/// [`Reply::Certificate`](super::Reply::Certificate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Servers(pub BTreeSet<String>);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Login {
    pub forge: Forge,
    /// Its web address, such as `https://git.example.com`.
    pub address: String,
    pub token: Secret,
}

impl fmt::Debug for Login {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Login(hidden)")
    }
}

/// The server has checked that the group may clone from this tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListRepositories {
    pub login: Login,
    pub search: RepositorySearch,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TryLogin {
    pub login: Login,
    /// Such as `sam/harvest`, at the address of the login.
    pub repository: String,
    pub direction: Direction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Fetch,
    /// Also for a deletion.
    Push,
}

//! Bringing chats here from Mycelium, or from the agents on this machine.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    account::SignInPage,
    id::{ChatId, GroupId, HarnessId, Timestamp},
};

/// All but `Find` are answered with
/// [`Reply::ChatImport`](crate::command::Reply::ChatImport).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Read,
    /// Asks the Mycelium at this address for a login that can only read chats. It is
    /// kept in memory until the import ends.
    SignIn {
        address: String,
    },
    /// Also forgets a login that no import uses, and ends a `Find`.
    CancelSignIn,
    /// Answered with
    /// [`Reply::ChatsToImport`](crate::command::Reply::ChatsToImport). Ends an earlier
    /// one that has no answer yet.
    Find(Source),
    /// Goes on without the client. Refused while another import runs.
    Start(Start),
    /// Keeps the chats that are imported already.
    Stop,
    /// Forgets the result of an import that has ended.
    Dismiss,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The one that is signed in to.
    Mycelium,
    /// An agent on this machine, with its own login.
    Agent(HarnessId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// The chats keep their IDs and groups. A group that does not exist here is made.
    Mycelium { chats: BTreeSet<ChatId> },
    /// The sessions of an agent, all into one group.
    Agent {
        harness: HarnessId,
        sessions: BTreeSet<String>,
        group: Option<GroupId>,
    },
}

/// Chats that belong together.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Collection {
    pub place: Place,
    /// Last used first.
    pub chats: Vec<Found>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    NoGroup,
    Group {
        group: GroupId,
        name: String,
        /// Importing one of its chats makes the group.
        is_new: bool,
    },
    Folder(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// The chat's ID in Mycelium, or the agent's own for the session.
    pub id: String,
    pub title: String,
    pub last_used: Option<Timestamp>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// The agents on this machine whose chats can be listed.
    pub agents: Vec<HarnessId>,
    pub sign_in: SignIn,
    /// The import that runs, or the last one until it is dismissed.
    pub run: Option<Run>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignIn {
    #[default]
    SignedOut,
    /// Waits for a person to allow it on this page.
    Waiting(SignInPage),
    SignedIn {
        address: String,
    },
    /// The text is for a person to read.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub total: usize,
    /// How many chats were tried, whatever became of them.
    pub done: usize,
    /// How many of them are here now, also if they were before.
    pub imported: usize,
    pub state: RunState,
    /// The chats that failed or lost something. Failures come first.
    pub problems: Vec<Problem>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    /// Every chat was tried.
    Finished,
    /// A person stopped it.
    Stopped,
    /// It could not go on. The text is for a person to read.
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    /// As in [`Found::id`].
    pub id: String,
    pub title: String,
    pub kind: ProblemKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemKind {
    /// The chat here was left as it is.
    AlreadyHereAndDifferent,
    /// Nothing of the chat was saved. The text is for a person to read.
    Failed(String),
    /// The chat was imported without these, counted by kind.
    LeftOut(BTreeMap<String, usize>),
}

/// The kinds of [`ProblemKind::LeftOut`].
pub const PICTURES: &str = "picture";
/// Attached files that are no pictures.
pub const FILES: &str = "file";
pub const QUEUED_MESSAGES: &str = "queued_message";
/// Mycelium did not say whether messages were waiting. Counted once for the chat.
pub const UNKNOWN_QUEUE: &str = "unknown_queue";
pub const TOOL_OUTPUTS: &str = "tool_output";

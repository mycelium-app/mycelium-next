//! Bringing chats and rules here from Mycelium, and chats from the agents on this machine.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    account::SignInPage,
    id::{ChatId, GroupId, HarnessId, Timestamp},
};

/// All but `Find`, `FindRules` and `ImportRules` are answered with
/// [`Reply::ChatImport`](crate::command::Reply::ChatImport).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    Read,
    /// Asks the Mycelium at this address for a login that can only read what is
    /// imported. It serves every import, and is kept in memory until nobody used it for
    /// half an hour.
    SignIn {
        address: String,
    },
    /// Also forgets a login that no import uses, and ends a `Find` or `FindRules`.
    CancelSignIn,
    /// Answered with
    /// [`Reply::ChatsToImport`](crate::command::Reply::ChatsToImport). Ends an earlier
    /// `Find` or `FindRules` that has no answer yet.
    Find(Source),
    /// Goes on without the client. Refused while another import runs.
    Start(Start),
    /// Keeps the chats that are imported already.
    Stop,
    /// Forgets the result of an import that has ended.
    Dismiss,
    /// Answered with
    /// [`Reply::RulesToImport`](crate::command::Reply::RulesToImport). Ends an earlier
    /// one as `Find` does.
    FindRules,
    /// Saves the rules of these groups, all at once. `None` is No Group. A group that
    /// does not exist here is made. A rule that is set here already is kept. Goes on
    /// without the client. Answered with
    /// [`Reply::RulesImported`](crate::command::Reply::RulesImported). If it is refused,
    /// nothing was saved.
    ImportRules {
        groups: BTreeSet<Option<GroupId>>,
    },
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

/// The rules of one group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleCollection {
    /// Never a folder.
    pub place: Place,
    pub rules: usize,
    /// How many MCP servers they are about.
    pub servers: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportedRules {
    /// The rules of the chosen groups.
    pub total: usize,
    /// How many of them count here now, also if they did before.
    pub imported: usize,
    /// What was denied in a group that was here already, and no longer is.
    pub opened: Vec<OpenedTools>,
    /// One for each group, server and kind.
    pub problems: Vec<RuleProblem>,
}

/// The tools of one MCP server that the import allows a group, asking first or not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenedTools {
    pub place: Place,
    /// By its name here.
    pub server: String,
    /// Those that Mycelium names, in the order of their names.
    pub tools: Vec<String>,
    /// Also every tool without a rule of its own.
    pub other_tools: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleProblem {
    pub place: Place,
    /// By its name in Mycelium.
    pub server: String,
    pub kind: RuleProblemKind,
    pub rules: usize,
}

/// Rules of the first four kinds were not imported. Those of the others were, as rules that
/// allow less, because Runtime has no equal ones. One rule can be of several of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleProblemKind {
    /// The MCP server is not here.
    NoServer,
    /// More than one MCP server here can be the one that is meant.
    SeveralServers,
    /// Another rule is set here.
    KeptHere,
    /// Mycelium hides a part of the address, because it can hold a key.
    AddressShortened,
    /// Mycelium allows only some values of a field.
    FieldLimits,
    /// In Mycelium, a person edits the answer before the agent gets it.
    EditedAnswers,
    /// Mycelium blocks some kinds of model.
    KindsOfModel,
}

/// The kinds of [`ProblemKind::LeftOut`].
pub const PICTURES: &str = "picture";
/// Attached files that are no pictures.
pub const FILES: &str = "file";
pub const QUEUED_MESSAGES: &str = "queued_message";
/// Mycelium did not say whether messages were waiting. Counted once for the chat.
pub const UNKNOWN_QUEUE: &str = "unknown_queue";
pub const TOOL_OUTPUTS: &str = "tool_output";

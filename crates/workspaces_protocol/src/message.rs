//! The messages of the channel between a window and a server.
//!
//! A window follows the records on the server of its own machine, and asks about
//! a chat's folder on the machine that has it.

use std::fmt;

use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, PromptId, RouteId, Timestamp},
    raw::RawJson,
};
use serde::{Deserialize, Serialize};

use crate::{
    files, git, import,
    record::{AssistantId, GoalLimits, Item, Key, Schedule, ScheduleId, WorkflowId},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromWindow {
    /// The answer carries the same number.
    pub id: u64,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "one is held at a time, so a box would save nothing"
)]
pub enum ToWindow {
    Answer {
        id: u64,
        /// The error is for a person to read.
        result: Result<Reply, String>,
    },
    /// A record is new or changed. Sent after `follow`.
    Item {
        group: Option<GroupId>,
        key: Key,
        item: Item,
    },
    Gone {
        group: Option<GroupId>,
        key: Key,
    },
    /// Whether changes to the records still arrive, and can be made.
    InReach(bool),
    /// Files in the folder of a watched chat changed, or only now it is known where it is.
    FolderChanged {
        chat: ChatId,
    },
    /// What a terminal wrote, in base64.
    Output {
        terminal: TerminalId,
        bytes: String,
    },
    /// Its shell has ended.
    TerminalEnded {
        terminal: TerminalId,
    },
}

/// Chosen by the server, and only good for one channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TerminalId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Sends every record as [`ToWindow::Item`], answers, and then each change.
    Follow,
    Change(Change),
    /// Starts the chat of an assistant if it has not started. Answered by
    /// [`Reply::Started`].
    StartAssistant {
        group: Option<GroupId>,
        assistant: AssistantId,
    },
    /// Sends a message to an assistant, and starts its chat if it has none.
    /// Answered by [`Reply::Started`].
    WriteToAssistant {
        group: Option<GroupId>,
        assistant: AssistantId,
        prompt: PromptId,
        /// A list of ACP content blocks.
        content: RawJson,
    },
    /// The folders inside a folder of this machine, answered by [`Reply::Folders`].
    /// `None` is the person's home folder.
    Folders {
        path: Option<String>,
    },
    /// The branch of each chat's folder on this machine, answered by
    /// [`Reply::Branches`]. A chat without one is left out.
    Branches {
        chats: Vec<ChatId>,
    },
    Git {
        chat: ChatId,
        request: git::Request,
    },
    Files {
        chat: ChatId,
        request: files::Request,
    },
    /// Reports changes in the folder as [`ToWindow::FolderChanged`]. It replaces
    /// the chat watched before.
    Watch {
        chat: Option<ChatId>,
    },
    /// Answered by [`Reply::Terminal`].
    OpenTerminal {
        chat: ChatId,
        size: Size,
    },
    /// In base64.
    Type {
        terminal: TerminalId,
        bytes: String,
    },
    Resize {
        terminal: TerminalId,
        size: Size,
    },
    CloseTerminal {
        terminal: TerminalId,
    },
    /// The window has shown this much of what the terminal wrote. The server sends
    /// no more than [`MOST_OUTPUT_WAITING`] ahead of it.
    Shown {
        terminal: TerminalId,
        bytes: u64,
    },
    /// What Mycelium has. Only from a window on this machine, which has to be signed in to
    /// Mycelium. Answered by [`Reply::Import`], as `Import` is.
    FindToImport,
    Import(import::Choice),
    /// Only from a server, for a tool that an agent called there. Starts a
    /// workspace in a folder of this machine, answered by [`Reply::Started`].
    StartWorkspace(StartWorkspace),
    /// Only from a server, for a tool that the agent of the chat called there. Starts a
    /// program on the desktop of the chat, which runs on this machine.
    RunOnDesktop {
        chat: ChatId,
        command: Vec<String>,
    },
    /// Only from a server, for what a phone asked it. Carries [`Request::StartAssistant`] or
    /// [`Request::WriteToAssistant`], and is answered as that is. The group has to be open to
    /// the phone and to the machine in between. A version that does not know this refuses it.
    ForPhone {
        phone: MachineId,
        request: Box<Request>,
    },
}

/// Bytes of a terminal's output that the window has not shown yet.
pub const MOST_OUTPUT_WAITING: u64 = 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartWorkspace {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    /// The chat whose agent starts it.
    pub by: ChatId,
    /// An absolute path. `None` is a new folder for this chat alone.
    pub folder: Option<String>,
    pub name: Option<String>,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub rows: u16,
    pub columns: u16,
}

/// What a person changes. Each is answered by [`Reply::Done`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub group: Option<GroupId>,
    pub what: What,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    /// `None` shows the title of the chat again.
    Rename {
        chat: ChatId,
        name: Option<String>,
    },
    Seen {
        chat: ChatId,
        at: Timestamp,
    },
    /// Removes what is kept about a chat that was deleted.
    Forget {
        chat: ChatId,
    },
    /// Sets the chat's goal, or changes its text and limits and goes on with it.
    SetGoal {
        chat: ChatId,
        text: String,
        limits: GoalLimits,
    },
    PauseGoal {
        chat: ChatId,
    },
    ResumeGoal {
        chat: ChatId,
    },
    RemoveGoal {
        chat: ChatId,
    },
    DismissFlag {
        chat: ChatId,
    },
    SaveAssistant {
        assistant: AssistantId,
        look: AssistantLook,
    },
    SaveInstructions {
        assistant: AssistantId,
        text: String,
    },
    /// Its schedules, secrets and chat go with it.
    DeleteAssistant {
        assistant: AssistantId,
    },
    SaveSchedule {
        assistant: AssistantId,
        schedule: ScheduleId,
        to: Schedule,
    },
    DeleteSchedule {
        assistant: AssistantId,
        schedule: ScheduleId,
    },
    SaveSecret {
        assistant: AssistantId,
        name: String,
        value: SecretValue,
    },
    /// Also declines one that the assistant asked for.
    RemoveSecret {
        assistant: AssistantId,
        name: String,
    },
    StartWorkflow {
        workflow: WorkflowId,
    },
    /// Declines one that is proposed, or an approval that it waits for.
    DeclineWorkflow {
        workflow: WorkflowId,
    },
    /// Approves the step that waits for a person.
    ApproveStep {
        workflow: WorkflowId,
        step: String,
    },
    /// Removes the mark that this machine had a sign-in to Artefacts of its own.
    ForgetArtefactsSignIn {
        machine: MachineId,
    },
}

/// What a person sets when they make or edit an assistant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssistantLook {
    pub name: String,
    pub icon: String,
    pub colour: String,
    pub route: Option<RouteId>,
    pub machine: Option<MachineId>,
}

/// Never shown, also not in a log.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretValue(pub String);

impl fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretValue(..)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    Started { chat: ChatId },
    Folders { path: String, folders: Vec<String> },
    Branches(Vec<(ChatId, String)>),
    Git(git::Reply),
    Files(files::Reply),
    Terminal(TerminalId),
    Import(import::Answer),
}

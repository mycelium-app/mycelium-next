use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    app::AgentInputs,
    git::Repository,
    id::{
        AccountId, AppId, GroupId, HarnessId, MachineId, Mark, McpServerId, ModelId, Position,
        PromptId, RouteId, SessionId, Tag, Term, Timestamp,
    },
    raw::RawJson,
    settings::{LimitChoices, PlaceChoice},
};

/// One line of a chat's log, in the form it is stored and copied.
///
/// A machine keeps and forwards an entry whose `kind` or fields it does not
/// know, so nothing is lost when machines run different versions. Use
/// [`Entry::read`] to learn what it says.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub position: Position,
    pub term: Term,
    pub at: Timestamp,
    pub kind: String,
    pub data: RawJson,
}

impl Entry {
    pub fn mark(&self) -> Mark {
        Mark {
            position: self.position,
            term: self.term,
        }
    }
}

macro_rules! entry_kinds {
    ($($(#[$doc:meta])* $name:literal => $variant:ident),+ $(,)?) => {
        /// What happened in a chat.
        #[derive(Clone, Debug, PartialEq, Eq)]
        pub enum Event {
            $($(#[$doc])* $variant($variant),)+
        }

        impl Event {
            pub fn kind(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)+
                }
            }

            pub fn data(&self) -> serde_json::Result<RawJson> {
                match self {
                    $(Self::$variant(data) => RawJson::of(data),)+
                }
            }
        }

        impl Entry {
            /// What the entry says, or `None` if a newer version wrote a kind
            /// this one does not know.
            pub fn read(&self) -> serde_json::Result<Option<Event>> {
                match self.kind.as_str() {
                    $($name => self.data.read().map(Event::$variant).map(Some),)+
                    _ => Ok(None),
                }
            }
        }

        $(impl From<$variant> for Event {
            fn from(data: $variant) -> Self {
                Self::$variant(data)
            }
        })+
    };
}

entry_kinds! {
    /// The first entry of every log.
    "chat_created" => ChatCreated,
    /// The complete new set of tags.
    "tags_changed" => TagsChanged,
    /// The complete new set of the chat's own limits.
    "limits_changed" => LimitsChanged,
    /// A person chose how the chat goes on from its next turn.
    "route_changed" => RouteChanged,
    /// A person chose where the chat runs and in which sandbox, from its next turn.
    "place_changed" => PlaceChanged,
    /// A person started the chat with a repository, or had it cloned again. It is cloned into the chat's folder before
    /// the first turn.
    "repository_chosen" => RepositoryChosen,
    /// The repository is in the chat's folder, and is never cloned again.
    "repository_cloned" => RepositoryCloned,
    /// A person put the chat away or took it back. A new prompt or a question of its
    /// agent takes it back too, without an entry of its own.
    "archive_changed" => ArchiveChanged,
    /// A person answered "allow for this chat" when an MCP tool asked.
    "tool_allowed" => ToolAllowed,
    /// An app's tool has something to show the person in the chat.
    "app_noted" => AppNoted,
    /// An app gave the agent of its chat instructions or an environment.
    "inputs_given" => InputsGiven,
    /// A prompt joined the queue.
    "prompt_queued" => PromptQueued,
    /// A queued prompt left the queue without running.
    "prompt_withdrawn" => PromptWithdrawn,
    /// The agent accepted a queued prompt.
    "prompt_accepted" => PromptAccepted,
    /// The agent began to work and nobody had asked for it, such as when its command in the
    /// background ended.
    "turn_started" => TurnStarted,
    /// Nothing the chat may use can run it at the moment.
    "chat_paused" => ChatPaused,
    /// The last entry of a machine that gives a chat up to another.
    "chat_leaving" => ChatLeaving,
    /// The first entry of the machine a chat moved to.
    "chat_moved" => ChatMoved,
    /// The model that worked on the chat summed it up for the next session.
    "summary_written" => SummaryWritten,
    /// Runtime wanted to shorten the chat and could not. It goes on in its session.
    "chat_not_shortened" => ChatNotShortened,
    /// The next agent does not get images that are in the chat.
    "images_left_out" => ImagesLeftOut,
    /// The chat's policy keeps Git from working in its folder.
    "git_out_of_reach" => GitOutOfReach,
    /// The machine cannot enforce a part of the chat's policy. The agent runs without it.
    "not_enforced" => NotEnforced,
    /// An agent process is being started for the chat.
    "agent_starting" => AgentStarting,
    /// The agent has a session and can take prompts.
    "session_ready" => SessionReady,
    /// An ACP message, unaltered.
    "acp_message" => AcpMessage,
    /// A person or app asked for the turn to stop.
    "stop_requested" => StopRequested,
    "turn_ended" => TurnEnded,
    /// The agent process is gone.
    "agent_exited" => AgentExited,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCreated {
    /// `None` is No Group. A chat never changes group.
    pub group: Option<GroupId>,
    pub folder: ChatFolder,
    pub tags: BTreeSet<Tag>,
    /// `None` is the group's default route, or the harness's own login if No Group
    /// has no routes.
    pub route: Option<RouteId>,
    /// Limits the choice to this part of the route. `None` lets Runtime choose.
    pub agent: Option<AgentChoice>,
    #[serde(default)]
    pub limits: LimitChoices,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChoice {
    pub harness: HarnessId,
    pub model: Option<ModelId>,
}

/// Where a chat's agent works.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatFolder {
    /// A folder the person chose, as an absolute path on the machine the chat started on.
    Chosen(String),
    /// An empty folder of the chat's own, deleted with the chat.
    Throwaway,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagsChanged {
    pub tags: BTreeSet<Tag>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitsChanged {
    pub limits: LimitChoices,
}

/// Replaces the choice in [`ChatCreated`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteChanged {
    pub route: Option<RouteId>,
    pub agent: Option<AgentChoice>,
}

/// The complete new choice. It has an entry of its own also when the chat starts
/// with one, so that a version that does not know it leaves the chat alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceChanged {
    pub place: PlaceChoice,
}

/// An entry of its own, so that a version that does not know it leaves the chat alone
/// instead of starting it in an empty folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryChosen {
    pub repository: Repository,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositoryCloned {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveChanged {
    pub archived: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAllowed {
    pub server: McpServerId,
    pub tool: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppNoted {
    pub app: AppId,
    /// One line. An agent may have chosen words in it.
    pub text: String,
}

/// Names records of the app and never what they hold, so that whoever runs the chat
/// next can read them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputsGiven {
    pub app: AppId,
    pub inputs: AgentInputs,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptQueued {
    pub prompt: PromptId,
    /// A list of ACP content blocks.
    pub content: RawJson,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptWithdrawn {
    pub prompt: PromptId,
    #[serde(default)]
    pub by: WithdrawnBy,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WithdrawnBy {
    /// A person or app took it back, or stopped the chat before the agent had
    /// it.
    #[default]
    Person,
    /// The agent refused it, so a person may want to send it again.
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAccepted {
    pub prompt: PromptId,
    /// The agent's own ID for the message.
    pub message_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStarted {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPaused {
    /// When Runtime tries again by itself. `None` until something other than
    /// usage changes.
    pub until: Option<Timestamp>,
    /// Why, and what to do about it, for a person to read.
    pub detail: String,
    /// The chat's repository could not be cloned, or a person stopped it. Its messages wait
    /// for [`Command::CloneAgain`](crate::command::Command::CloneAgain).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub clone_failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatLeaving {
    /// The machine that may take the chat. If another one has it afterwards,
    /// this move did not happen.
    pub to: MachineId,
    pub reason: MoveReason,
    /// What agents used for the turn that goes on, and that no `TurnEnded` counts yet. The
    /// machine that takes the chat adds it to the next one. `None` if no agent said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncounted_tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMoved {
    pub machine: MachineId,
    /// The chat's folder on that machine, as an absolute path.
    pub folder: String,
    /// Files that were not copied, such as large and ignored ones.
    pub missing_files: Vec<String>,
}

/// Covers every entry before it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryWritten {
    pub text: String,
    /// Why the chat goes on in another session. With `Compaction` the same agent carries
    /// on, so this is where the chat was shortened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<MoveReason>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatNotShortened {
    /// Why, for a person to read.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImagesLeftOut {
    pub count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitOutOfReach {
    /// What fails and what to do about it, for a person to read.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotEnforced {
    /// What is missing and what to do about it, for a person to read.
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentStarting {
    /// `None` if the machine is in no network of machines.
    pub machine: Option<MachineId>,
    /// `None` is the login the harness already has.
    pub account: Option<AccountId>,
    pub harness: HarnessId,
    pub model: Option<ModelId>,
    /// The folder on the machine that starts the agent.
    pub folder: String,
    /// `None` if the chat was not moved.
    pub moved: Option<MoveReason>,
    /// Whether the agent runs under a policy, with a login of its own.
    #[serde(default)]
    pub sandboxed: bool,
}

/// Why a chat left the machine, account or model it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoveReason {
    UsageLimit,
    /// The login that the agent had did not offer the model.
    ModelNotOffered,
    MachineOffline,
    Compaction,
    /// A person or app asked for it.
    Requested,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionReady {
    pub session: SessionId,
    pub origin: SessionOrigin,
    /// The agent's ACP answer that opened the session, unaltered. It holds the
    /// options a person can change.
    pub setup: RawJson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionOrigin {
    New,
    /// The harness continued a session it already had.
    Resumed,
    /// A new session that was given a summary of the log.
    Summarised,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcpMessage {
    pub from: AcpSide,
    pub message: RawJson,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcpSide {
    Client,
    /// Runtime answers the permission requests in these messages itself. They
    /// are not questions for a person.
    Agent,
    /// Runtime itself asks a person, because a rule says "ask". The client
    /// answers it like a request of the agent.
    /// Its request IDs are strings that start with `mycelium-runtime/` and are
    /// never used twice, so an answer cannot be taken for one to the agent.
    Runtime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopRequested {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnEnded {
    pub outcome: TurnOutcome,
    /// Everything the turn used, read and written. `None` if the agent did not
    /// say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Finished,
    Stopped,
    /// The model declined, or reached a length or request limit.
    CutShort {
        reason: String,
    },
    /// The account has no usage left.
    OutOfUsage {
        resets_at: Option<Timestamp>,
    },
    Failed {
        message: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentExited {
    pub cause: ExitCause,
    /// What happened and what to do about it, for a person to read.
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitCause {
    /// Runtime stopped it on purpose.
    Stopped,
    Crashed,
    /// The machine or its keeper stopped while the agent was running.
    Interrupted,
    /// The harness no longer has the session. A new one needs a summary.
    SessionLost,
    ModelNotOffered,
    SignedOut,
    NotInstalled,
}

/// What a chat is doing, worked out from its log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Starting,
    Working,
    /// The agent asked something and cannot continue without an answer.
    Waiting,
    Idle,
    /// It has work and nowhere to do it, such as with no usage left.
    Paused,
    Failed,
}

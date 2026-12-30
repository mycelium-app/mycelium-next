//! What `runtime_server` and `runtime_mcp` say to each other: one JSON value
//! per line, over the module's standard input and output.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use serde::{Deserialize, Serialize};

use crate::{
    app::{ChannelId, Kind},
    id::{AppId, ChatId, GroupId, MachineId, McpServerId, Tag, Timestamp},
    raw::RawJson,
    settings::Rule,
};

/// A value that must not appear in logs. Printing it for debugging hides it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[hidden]")
    }
}

/// What a person enters for a server and never sees again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSecrets {
    /// Can hold a key in its path or query, so it is a secret.
    pub address: Option<Secret>,
    pub headers: BTreeMap<String, Secret>,
    /// For a server that has no sign-in of its own.
    pub token: Option<Secret>,
    /// Belongs to the client ID in the server's setting.
    pub client_secret: Option<Secret>,
    /// For a program.
    pub environment: BTreeMap<String, Secret>,
}

/// One agent's connection to its tools. Never used twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConnectionId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToMcp {
    /// The complete list of servers. Replaces the one before.
    Servers(Vec<McpServer>),
    FollowInstructions(Option<Vec<NamedGroup>>),
    /// An agent connected. The server vouches for all of it: nothing here may
    /// come from what the worker or the agent says about itself.
    ChatOpened(ChatOpened),
    /// One MCP message from the agent.
    FromAgent {
        connection: ConnectionId,
        message: RawJson,
    },
    ChatClosed {
        connection: ConnectionId,
    },
    /// One MCP message from an app's server.
    FromApp {
        channel: ChannelId,
        message: RawJson,
    },
    AppClosed {
        channel: ChannelId,
        reason: Option<String>,
    },
    /// What a group may use has changed.
    RulesChanged,
    /// Answers the question with the same `id`.
    Answer {
        id: u64,
        answer: Answer,
    },
    /// The reply carries the same `id`, which the server chooses.
    Request {
        id: u64,
        request: Request,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromMcp {
    Instructions {
        server: McpServerId,
        address: Secret,
        instructions: Instructions,
    },
    InstructionsDisconnected {
        server: McpServerId,
        address: Secret,
    },
    /// One MCP message for the agent.
    ToAgent {
        connection: ConnectionId,
        message: RawJson,
    },
    /// Opens a channel to an app's server on this machine. This side chooses the
    /// ID, and never uses it again.
    OpenApp {
        channel: ChannelId,
        app: AppId,
    },
    ToApp {
        channel: ChannelId,
        message: RawJson,
    },
    CloseApp {
        channel: ChannelId,
    },
    /// An app's tool gave the person a line to read in the chat.
    Noted {
        connection: ConnectionId,
        app: AppId,
        text: String,
    },
    Ask {
        id: u64,
        question: Question,
    },
    /// The answer to this question is no longer needed, whether or not it was
    /// sent. Gives back the right that [`Question::LockLogin`] gave.
    Withdraw {
        id: u64,
    },
    Reply {
        id: u64,
        result: Result<Reply, String>,
    },
    ServerChanged(ServerStatus),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatOpened {
    pub connection: ConnectionId,
    pub chat: ChatId,
    /// `None` is No Group.
    pub group: Option<GroupId>,
    pub worker: MachineId,
    /// The name an app's server gets for the agent: the chat's title, or its
    /// harness.
    pub agent: String,
    /// How long a person has to answer. It must be shorter than the time the
    /// chat's harness waits for a tool.
    pub answer_within_ms: u64,
    /// The chat's tags. `None` if the chat's machine did not say, which is not
    /// the same as a chat without tags.
    #[serde(default)]
    pub tags: Option<BTreeSet<Tag>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedGroup {
    pub id: GroupId,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instructions {
    pub for_all: String,
    pub groups: BTreeMap<GroupId, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub id: McpServerId,
    /// As the person typed it. Agents see a plain name made from it.
    pub name: String,
    pub kind: ServerKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerKind {
    Http(HttpServer),
    Program(ProgramServer),
    /// An app's server on this machine, reached through `runtime_server`.
    App(AppServer),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppServer {
    pub app: AppId,
    /// The network's ID, for the signature on each call.
    pub network: String,
    /// The private Ed25519 key of the network, as a JWK.
    pub key: Secret,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpServer {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<Signing>,
    /// Can hold a key in its query, so it is a secret.
    pub address: Secret,
    /// The person confirmed that this server is on a private network.
    pub allow_private_addresses: bool,
    pub headers: BTreeMap<String, Secret>,
    /// Entered by the person for a server that has no sign-in of its own.
    pub token: Option<Secret>,
    /// Entered by the person after registering Runtime with the server.
    pub client: Option<RegisteredClient>,
    /// What [`Question::SaveLogin`] last saved.
    pub login: Option<Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signing {
    pub network: String,
    pub key: Secret,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredClient {
    pub client_id: String,
    pub client_secret: Option<Secret>,
}

/// A program started on this machine, which speaks MCP on its input and output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramServer {
    pub command: String,
    pub arguments: Vec<String>,
    /// Added to a few basic variables. Runtime's own are not passed on.
    pub environment: BTreeMap<String, Secret>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// What the chat's group may do with these tools. Answered by
    /// [`Answer::Rules`], in the same order.
    CheckTools {
        connection: ConnectionId,
        tools: Vec<CheckedTool>,
    },
    /// Whether this one call may go ahead. Answered by [`Answer::Person`].
    AskPerson {
        connection: ConnectionId,
        call: ToolCall,
    },
    /// Asks to be the only node that refreshes this login. Answered by
    /// [`Answer::LoginLocked`] with the newest login, once nobody else holds
    /// the right. It lasts until [`FromMcp::Withdraw`] with the same `id`.
    /// `address` is the one the login is for: if the person has entered another
    /// one since, the answer is [`Answer::Failed`].
    LockLogin {
        server: McpServerId,
        address: Secret,
    },
    /// Answered by [`Answer::LoginSaved`] once the ledger holds it.
    SaveLogin { server: McpServerId, login: Secret },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Rules(Vec<Rule>),
    Person(PersonAnswer),
    LoginLocked {
        login: Option<Secret>,
    },
    LoginSaved,
    /// The server could not answer. The text is for a person to read.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersonAnswer {
    Allowed,
    Rejected,
    /// No app that could ask has the chat open.
    NobodyToAsk,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedTool {
    pub tool: ToolId,
    /// Set for a tool of an internal server.
    pub kind: Option<Kind>,
}

/// A tool, as its own server names it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ToolId {
    pub server: McpServerId,
    pub tool: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool: ToolId,
    pub server_name: String,
    /// The server's own words about the tool, not checked by anyone.
    pub title: Option<String>,
    pub description: Option<String>,
    pub arguments: RawJson,
    /// The app behind the tool answered `AskFirst`, so the answer counts for this one call.
    #[serde(default)]
    pub app_asks: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Starts signing in to a server, and forgets an attempt that is not finished.
    StartSignIn {
        server: McpServerId,
        /// Where the browser returns to: an address on the computer that runs the app.
        return_address: String,
        /// Asks for these permissions on top of those already given. Empty
        /// asks for what the server says it needs.
        more_permissions: Vec<String>,
    },
    /// The whole address the browser ended on, from the app or pasted by the person.
    FinishSignIn {
        server: McpServerId,
        returned_to: Secret,
    },
    CancelSignIn {
        server: McpServerId,
    },
    ListCalls(CallFilter),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    /// Open this address in any browser.
    SignInStarted {
        address: String,
    },
    /// The server lets nobody register by itself. Register Runtime there with
    /// this return address, and enter the client ID in the server's setting.
    NeedsClient {
        return_address: String,
    },
    /// Newest first.
    Calls(Vec<RecordedCall>),
    /// The calls of all control plane nodes, newest first.
    NetworkCalls {
        calls: Vec<RecordedCall>,
        missing: Vec<MissingCalls>,
    },
}

/// The most calls that one reply lists.
pub const MOST_CALLS_AT_ONCE: u32 = 500;

/// Every field that is set has to match.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallFilter {
    pub group: GroupFilter,
    pub worker: Option<MachineId>,
    pub chat: Option<ChatId>,
    pub server: Option<McpServerId>,
    /// Only calls older than this one. Counts only without `pages`.
    pub before: Option<u64>,
    pub limit: u32,
    /// With it the answer is [`Reply::NetworkCalls`], without it [`Reply::Calls`]
    /// with the calls of one node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<CallPages>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallPages {
    /// The calls of all control plane nodes that are older than this one, or
    /// the newest.
    Network(Option<CallPosition>),
    /// Only the calls of the node that is asked, that are older than `at`, or
    /// of the same time with a smaller `id`.
    Node { at: Timestamp, id: u64 },
}

/// A call's place among those of all control plane nodes: newest first, then by
/// `node` ascending, then by `id` descending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallPosition {
    pub at: Timestamp,
    pub node: MachineId,
    pub id: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupFilter {
    #[default]
    Any,
    NoGroup,
    Group(GroupId),
}

/// One call, without its arguments or result: those are in the chat's log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedCall {
    pub id: u64,
    pub at: Timestamp,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: MachineId,
    pub tool: ToolId,
    /// The server's name when the call was made.
    pub server_name: String,
    /// A person was asked.
    pub asked: bool,
    pub outcome: Outcome,
    pub took_ms: Option<u64>,
    /// The control plane node that recorded it. `None` from an older version,
    /// and in the list of one node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<MachineId>,
}

/// A control plane node whose calls are not in the list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingCalls {
    pub node: MachineId,
    pub reason: MissingReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingReason {
    NotAnswered,
    /// Its version lists only its own calls, and not by this position.
    OlderVersion,
    /// The node that answered has an older version: the list has its calls only,
    /// and those of all others are missing.
    OnlyItsOwn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// Still running, or this process stopped before it ended.
    Unfinished,
    Succeeded,
    /// The tool ran and reported an error.
    ToolFailed,
    /// The server did not give a result. The tool may have run.
    ServerFailed,
    Denied,
    Rejected,
    /// Nobody could be asked, or nobody answered in time.
    NotAnswered,
    /// The agent took the call back.
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub server: McpServerId,
    /// Set for an internal server, which is not among the settings.
    pub app: Option<InternalApp>,
    /// The address as a person may see it again: with `••••` for each value after `?`,
    /// and without the path unless each part of it is a plain word of at most 12 ASCII
    /// letters and digits, because either can hold a key. `None` for a program.
    pub shown_address: Option<String>,
    pub state: ServerState,
    /// Kept while a server that worked before is unreachable.
    pub tools: Vec<ToolSummary>,
    /// Definitions that were left out, each with the reason.
    pub skipped: Vec<String>,
    /// The server says that it gives instructions for the agents of a whole network. Known
    /// before a sign-in only if it says so to everyone.
    #[serde(default)]
    pub offers_instructions: bool,
    /// Runtime keeps instructions that the server sent, and chats use them.
    #[serde(default)]
    pub has_saved_instructions: bool,
    /// The server refused the client ID in its setting. Stays until that ID or its
    /// secret changes, or a sign-in succeeds.
    pub is_client_refused: bool,
    pub has_client_secret: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalApp {
    pub app: AppId,
    /// What people see.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerState {
    Connecting,
    Ready,
    /// Nothing works until the person signs in or enters a new token.
    NeedsLogin,
    /// It works, but a call was refused for lack of these permissions.
    NeedsPermissions {
        permissions: Vec<String>,
        /// The tool that was called, if one was.
        tool: Option<String>,
    },
    /// The address, or what its name led to, is on a private network, and the
    /// person has not confirmed that.
    PrivateAddress {
        host: String,
    },
    /// It is tried again on its own.
    Unreachable(String),
    /// It cannot work until its settings are changed.
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSummary {
    pub tool: String,
    /// Set for a tool of an internal server.
    pub kind: Option<Kind>,
    pub title: Option<String>,
    pub description: Option<String>,
}

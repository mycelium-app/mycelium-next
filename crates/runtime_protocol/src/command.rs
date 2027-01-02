//! What a client and a server say to each other: one JSON value per line.
//!
//! Every enum here is externally tagged, because the messages carry
//! [`RawJson`].

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    account::{AccountModels, AccountStatus, Login, RouteStatus, SignInEvent},
    app, backup, bao,
    git::{self, Repository},
    harness::HarnessSettingList,
    id::{
        AccountId, BaoToolId, ChatId, GitToolId, GroupId, HarnessId, MachineId, Mark, McpServerId,
        ModelId, Position, PromptId, RouteId, Tag, Timestamp,
    },
    import,
    log::{AgentChoice, ChatFolder, Entry, Status},
    mcp::{self, McpSecrets, Secret, ServerStatus},
    notifications,
    raw::RawJson,
    search::Found,
    settings::{self, AccountKind, LimitChoices, PlaceChoice, Role, SettingId},
    updates::UpdateStatus,
};

/// Goes up when an older client or server can no longer be understood.
pub const VERSION: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "one is held at a time, so a box would save nothing"
)]
pub enum FromClient {
    /// The first message on a connection.
    Hello { version: u32 },
    /// The answer carries the same `id`, which the client chooses.
    Request { id: u64, command: Command },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromServer {
    /// Answers the client's `hello`. The server closes the connection if it
    /// does not support the client's version.
    Hello { version: u32 },
    Answer {
        id: u64,
        result: Result<Reply, CommandError>,
    },
    /// Entries of a chat the client follows, in order and without gaps.
    Entries { chat: ChatId, entries: Vec<Entry> },
    /// Drop every entry after `to` of a chat the client follows, or all of
    /// them. They were written by an owner that had been cut off. The entries
    /// that replace them follow.
    Rewound { chat: ChatId, to: Option<Position> },
    /// A chat the client follows changed status, or got further.
    StatusChanged {
        chat: ChatId,
        status: Status,
        /// Why its next message has not started, if its log does not say so. For a person
        /// to read. A server before 0.12.2 never says it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waits_for: Option<String>,
        /// What the chat is doing, if that can take long. `None` from older servers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<ChatProgress>,
    },
    /// A chat in a list the client follows is new or changed.
    ChatChanged(ChatSummary),
    /// A chat the client follows, by itself or in a list, was deleted, or this
    /// machine may no longer open it.
    ChatGone { chat: ChatId },
    /// A machine used this connection's invitation. It is let in with
    /// `confirm_machine`, once the person has seen the same pictures there. It
    /// takes the place of one that was still waiting.
    MachineJoining {
        machine: MachineId,
        /// What it calls itself. Nobody has checked it.
        name: Option<String>,
        pictures: Vec<Picture>,
    },
    /// Something that `list_machines`, `list_relays`, `read_settings`, `list_accounts`,
    /// `list_routes` or `list_mcp_servers` answers may be different now, on any machine of
    /// the network. Sent after `follow_network`.
    NetworkChanged,
    /// About the sign-in that this connection started.
    SignIn(SignInEvent),
    /// For an app's server, and for the channels this connection opened.
    App(app::Event),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatProgress {
    /// For a person to read, such as "Moving to orion".
    pub text: String,
    /// `None` while nobody knows how much there is to do.
    pub amount: Option<ProgressAmount>,
    /// How far it is, where only that is known. At most 100. Left out where `amount` is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
}

/// In bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressAmount {
    pub done: u64,
    pub total: u64,
}

/// A turn that has not ended, by what it can be stopped with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunningTurn {
    /// The newest prompt that the turn works on.
    Prompt(PromptId),
    /// The entry that says the agent started it by itself.
    Own(Mark),
}

impl RunningTurn {
    pub fn prompt(self) -> Option<PromptId> {
        match self {
            Self::Prompt(prompt) => Some(prompt),
            Self::Own(_) => None,
        }
    }

    pub fn stop(self, chat: ChatId) -> Command {
        match self {
            Self::Prompt(prompt) => Command::StopTurn { chat, prompt },
            Self::Own(started) => Command::StopOwnTurn { chat, started },
        }
    }
}

/// Everything a client can ask for. Each command is safe to send again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "one is held at a time, so a box would save nothing"
)]
pub enum Command {
    StartChat(StartChat),
    /// Chats that have all of `tags`, most recently active first.
    ListChats {
        tags: BTreeSet<Tag>,
    },
    /// Chats with a title or message that has every word of `text`, or a word that begins
    /// with it. Only chats that have all of `tags`. Newest first, at most `limit` finds.
    SearchChats {
        text: String,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        tags: BTreeSet<Tag>,
        limit: u32,
    },
    /// Answers as `list_chats` does, and then reports each change to a chat
    /// that has all of `tags`. It replaces the list followed before.
    FollowChats {
        tags: BTreeSet<Tag>,
    },
    /// The agent programs of this machine, and whether each can be used. One entry
    /// for each login: the harness's own, and each subscription account.
    ListHarnesses,
    /// The machines of the network, also those that are offline. Empty if this
    /// machine is in none.
    ListMachines,
    /// Has a machine install the version that its [`UpdateStatus`] calls newer, also if
    /// that one failed before. Answers once the machine has agreed, and refused with the
    /// reason if this machine may not change settings, if the other was installed through
    /// Nix, is offline or has nothing newer, or if the network could not vote meanwhile.
    UpdateMachine {
        machine: MachineId,
    },
    /// The relays of the `relays` setting, in its order. Empty outside a network.
    ListRelays,
    /// Starts a network with only this machine in it, called `name`. Refused if
    /// it is already in one.
    CreateNetwork {
        name: String,
    },
    /// Lets machines ask to join, until the invitation expires or this connection
    /// closes. A second invitation ends the first.
    Invite,
    /// Lets a machine in that asked on this connection, as
    /// [`FromServer::MachineJoining`] reports. Answers once the person has
    /// confirmed there too.
    ConfirmMachine {
        machine: MachineId,
        name: String,
        role: Role,
    },
    /// Finds the network that an invitation's code belongs to, and changes
    /// nothing yet. Refused if this machine is already in one.
    JoinNetwork {
        code: String,
        /// What this machine calls itself. The other side can change it.
        name: Option<String>,
    },
    /// Joins the network that `join_network` found on this connection, once the
    /// person has seen the same pictures there. Answers once the person has
    /// confirmed there too.
    ConfirmNetwork,
    /// Stops this machine's agents and deletes its key and what it knows of the
    /// network. Its chats stay, and can only be read and deleted. Refused on the
    /// only control plane node. The other machines go on listing this one until
    /// somebody removes it there.
    LeaveNetwork,
    /// What a person sees and does not need to hear about. Answered by `Done`.
    Notifications(notifications::Request),
    /// Reports each change to the network as [`FromServer::NetworkChanged`], for as
    /// long as this connection is open. Works outside a network too, and then
    /// reports when this machine joins or starts one.
    FollowNetwork,
    /// The settings of the network. No secret is among them.
    ReadSettings,
    /// Sets each setting, or removes it if it has no value, all together or not
    /// at all. A machine is added only by an invitation, and keeps the role it
    /// was given then. If a setting in `based_on` no longer has that value, as
    /// [`Command::ReadSettings`] gave it, nothing is changed and the answer is
    /// [`ErrorReason::Changed`]. A change that is already in place is done.
    ChangeSettings {
        changes: Vec<(SettingId, Option<RawJson>)>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        based_on: Vec<(SettingId, Option<RawJson>)>,
    },
    /// Replaces a secret, or removes it if it has no value. Nothing can read it
    /// back.
    SetSecret(SecretChange),
    /// Whether a key works at its address, without saving either.
    CheckAccount {
        kind: AccountKind,
        key: Secret,
    },
    /// Whether a machine finds the login of a command, without saving anything.
    CheckCommandLogin {
        machine: MachineId,
        login: settings::Login,
    },
    /// The settings of a harness that is installed on this machine.
    ListHarnessSettings {
        harness: HarnessId,
    },
    /// The accounts of the network, with their logins and usage.
    ListAccounts,
    /// The models an account offers, as they were last read. `refresh` reads them
    /// again first. [`AccountId::OPENCODE_FREE`] needs no account, and its models are
    /// read if they never were.
    ListModels {
        account: AccountId,
        refresh: bool,
    },
    /// How each choice of each route is doing.
    ListRoutes,
    /// Runs the harness's own sign-in on the login's machine, and reports it as
    /// [`FromServer::SignIn`]. A second one on this connection ends the first, and
    /// so does closing the connection. No network is needed for this machine.
    StartSignIn(Login),
    /// Types into the sign-in, with its control codes. A code from the page needs a
    /// line end.
    SendSignInInput(Secret),
    CancelSignIn,
    /// Removes the login from its machine. Refused while a chat uses it.
    SignOut(Login),
    NetworkIdentity,
    /// The MCP servers of the network, and the tools of each.
    ListMcpServers,
    /// Signs in to an MCP server, or lists the calls made to its tools.
    Mcp(mcp::Request),
    /// The Git servers of the network, their repositories, and what chats did there.
    Git(git::Request),
    /// The OpenBao tools of the network.
    Bao(bao::Request),
    /// Sets up backup, or restores from one.
    Backup(backup::Request),
    /// Imports chats and rules from Mycelium, or chats from the agents on this machine.
    ImportChats(import::Request),
    /// The store of an app, and the channels between its windows and servers.
    App(app::Command),
    /// Changes one of the options in [`SessionReady::setup`], to a value in the
    /// form ACP gives it. The agent reports the change in its log.
    ///
    /// [`SessionReady::setup`]: crate::log::SessionReady::setup
    SetOption {
        chat: ChatId,
        option: String,
        value: RawJson,
    },
    SetTags {
        chat: ChatId,
        tags: BTreeSet<Tag>,
    },
    /// Refused if the chat's policy does not offer one of them, and for an app's
    /// server. A chat without a policy can only turn web search off. They apply from
    /// the next turn.
    SetLimits {
        chat: ChatId,
        limits: LimitChoices,
    },
    /// Refused if the chat's group does not allow the route. It applies from the next
    /// turn, and a chat that is held tries again at once.
    SetRoute {
        chat: ChatId,
        /// `None` is the group's default route.
        route: Option<RouteId>,
        /// Limits the choice to this part of the route. `None` lets Runtime choose.
        agent: Option<AgentChoice>,
    },
    /// Applies from the next turn. Refused for an app's server, because only a person
    /// may choose. A policy is refused if this machine cannot change settings, unless
    /// the chat is to run only on this machine. A policy that was chosen on a
    /// machine that can change settings can only be changed on such a machine.
    SetPlace {
        chat: ChatId,
        place: PlaceChoice,
    },
    /// Puts the chat away or takes it back. A new prompt or a question of its agent
    /// takes it back by itself. Its turn, session and waiting prompts go on.
    SetArchived {
        chat: ChatId,
        archived: bool,
    },
    DeleteChat {
        chat: ChatId,
    },
    /// Stops the chat's agent and lets another machine carry on. `None` lets
    /// Runtime choose the machine.
    MoveChat {
        chat: ChatId,
        to: Option<MachineId>,
    },
    SendPrompt {
        chat: ChatId,
        prompt: PromptId,
        /// A list of ACP content blocks.
        content: RawJson,
    },
    /// Takes back a prompt the agent does not have yet.
    WithdrawPrompt {
        chat: ChatId,
        prompt: PromptId,
    },
    /// Stops the turn that works on `prompt`. Does nothing once that turn is
    /// over, so a repeat cannot stop a later one. Queued prompts stay queued.
    /// While the chat's repository is cloned, the first prompt stops the clone.
    StopTurn {
        chat: ChatId,
        prompt: PromptId,
    },
    /// Clones the chat's repository from the start after [`ChatPaused::clone_failed`]. Does
    /// nothing while it is being cloned or once it is there.
    ///
    /// [`ChatPaused::clone_failed`]: crate::log::ChatPaused::clone_failed
    CloneAgain {
        chat: ChatId,
    },
    /// Stops a turn that the agent started by itself. Does nothing once that turn is over.
    StopOwnTurn {
        chat: ChatId,
        /// The entry that says it started.
        started: Mark,
    },
    /// Answers a request the agent made, such as for permission.
    AnswerAgent {
        chat: ChatId,
        /// The entry that holds the agent's request. Refused if another entry
        /// has taken its place.
        request: Mark,
        /// The ACP result of that request.
        result: RawJson,
    },
    /// Sends the chat's entries from `from`, and then each new one.
    Follow {
        chat: ChatId,
        from: FollowFrom,
    },
    /// Reads the entries before one that the client has, without following them. A server
    /// that gives no context with `following` does not know this command.
    ReadEarlier {
        chat: ChatId,
        /// The first entry of those the client has without a gap.
        before: Mark,
        /// At most this many, and fewer when they are large.
        count: u32,
        /// Reads on until this entry is there too, however many that takes.
        back_to: Option<Mark>,
    },
    Unfollow {
        chat: ChatId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartChat {
    /// Chosen by the client, so a repeat does not start a second chat.
    pub chat: ChatId,
    /// `None` is No Group.
    pub group: Option<GroupId>,
    pub folder: ChatFolder,
    pub tags: BTreeSet<Tag>,
    /// `None` is the group's default route.
    pub route: Option<RouteId>,
    /// Limits the choice to this part of the route. `None` lets Runtime choose.
    pub agent: Option<AgentChoice>,
    #[serde(default)]
    pub limits: LimitChoices,
    /// Refused as for [`Command::SetPlace`].
    #[serde(default)]
    pub place: PlaceChoice,
    /// Only an app's server can give any.
    #[serde(default)]
    pub inputs: app::AgentInputs,
    /// Cloned into the chat's folder before its first turn. Only with
    /// [`ChatFolder::Throwaway`], and refused for an app's server, because only a person may
    /// choose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretChange {
    /// The API key of an account.
    Account {
        account: AccountId,
        key: Option<Secret>,
    },
    /// Replaces all of a server's secrets together, and signs it out.
    McpServer {
        server: McpServerId,
        secrets: Option<McpSecrets>,
    },
    /// Replaces only the secret of a server's client ID. The rest stays, and so does
    /// the server's login.
    McpClient {
        server: McpServerId,
        secret: Option<Secret>,
    },
    /// Replaces only a server's token. The rest stays.
    McpToken {
        server: McpServerId,
        token: Option<Secret>,
    },
    /// The access token of a Git server.
    GitTool {
        tool: GitToolId,
        token: Option<Secret>,
    },
    BaoTool {
        tool: BaoToolId,
        token: Option<Secret>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowFrom {
    Start,
    /// The entry after this one.
    After(Mark),
    /// Only this many of the newest entries: fewer when they are large, and more if a
    /// question that is still open is older.
    Newest(u32),
}

/// What a client has to know of the entries that it did not get, which are those before the
/// first one it got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    /// Those that still count where the client begins, oldest first and with gaps: how the
    /// chat was created, the newest of each choice, the prompts that wait, and where the
    /// turn, the message and the tool calls that go on began. They are not the history.
    pub entries: Vec<Entry>,
    /// Whether there is anything to read with `read_earlier`.
    pub has_earlier: bool,
}

/// A part of a chat's history without a gap, which ends right before what the client had.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Earlier {
    pub entries: Vec<Entry>,
    /// Takes the place of the context that the client had.
    pub context: Context,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    Chats(Vec<ChatSummary>),
    /// Answers `search_chats`.
    Found(Vec<Found>),
    /// Answers `follow`. History ends at `newest`.
    Following {
        newest: Option<Mark>,
        status: Status,
        /// What the chat is doing, if that can take long. `None` from older servers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<ChatProgress>,
        /// Only for `newest`. `None` from older servers, which send nothing but the entries.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<Context>,
    },
    /// Answers `read_earlier`. Refused with `changed` if `before` was replaced.
    Earlier(Earlier),
    Harnesses(Vec<HarnessSummary>),
    Machines(Vec<MachineSummary>),
    Relays(Vec<RelayStatus>),
    HarnessSettings(HarnessSettingList),
    Accounts(Vec<AccountStatus>),
    Models(AccountModels),
    Routes(Vec<RouteStatus>),
    /// Answers `invite`. Whoever has the code can ask to join, and no more.
    Invitation {
        code: String,
        expires_at: Timestamp,
    },
    /// Answers `join_network`, with the machine that made the code.
    Joining {
        machine: MachineId,
        pictures: Vec<Picture>,
    },
    Settings(Vec<(SettingId, RawJson)>),
    NetworkIdentity(app::NetworkIdentity),
    McpServers(Vec<ServerStatus>),
    /// Answers `mcp`.
    Mcp(mcp::Reply),
    /// Answers `git`.
    Git(git::Reply),
    /// Answers `bao`.
    Bao(bao::Reply),
    Backup(backup::Status),
    Snapshots(Vec<backup::Snapshot>),
    ChatImport(import::Status),
    ChatsToImport(Vec<import::Collection>),
    RulesToImport(Vec<import::RuleCollection>),
    RulesImported(import::ImportedRules),
    /// Answers `app`.
    App(app::Reply),
}

/// One of the seven pictures that two machines both show, in the same order,
/// unless someone is in between.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    /// The place in the list of Matrix's specification, from 0.
    pub number: u8,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineSummary {
    pub machine: MachineId,
    pub name: String,
    pub is_this_machine: bool,
    pub is_online: bool,
    /// Not online, but its notifications reach it as far as this machine knows. Only a
    /// machine that shows chats rests, such as a phone whose app is closed.
    #[serde(default)]
    pub is_resting: bool,
    /// `None` until the machine has told it.
    pub version: Option<String>,
    pub joined_at: Option<Timestamp>,
    /// `None` while it is online, and when nobody saw it go.
    pub offline_since: Option<Timestamp>,
    /// Its connections to the other machines, as it last told them.
    pub links: Vec<MachineLink>,
    /// The chats it runs an agent for. `None` while it is offline.
    pub chats: Option<Vec<MachineChat>>,
    /// What its sandboxes cannot do, each as a sentence for a person, as it last
    /// told it.
    pub sandbox_gaps: Vec<String>,
    /// The installed version of each harness that says it, as the machine last told it.
    #[serde(default)]
    pub harness_versions: BTreeMap<HarnessId, String>,
    /// `None` from a machine that does not tell it, such as an older version.
    #[serde(default)]
    pub updates: Option<UpdateStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineLink {
    pub to: MachineId,
    /// The address of the relay between them. `None` is a direct connection.
    pub relay: Option<String>,
    /// There and back.
    pub took_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineChat {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub harness: HarnessId,
    pub account: Option<AccountId>,
    pub status: Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayStatus {
    pub address: String,
    /// Whether this machine reaches it.
    pub is_online: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessSummary {
    pub harness: HarnessId,
    /// Whose login folder this is about. `None` is the harness's own login.
    #[serde(default)]
    pub account: Option<AccountId>,
    /// Whether this is the login of chats that run in a sandbox, which is
    /// separate from the one of other chats.
    #[serde(default)]
    pub sandboxed: bool,
    pub name: String,
    pub state: HarnessState,
    /// Whether the agent announces that it takes images. It does not know this of each
    /// model, so a prompt with an image can still be refused. A machine that does not
    /// say so counts as `true`.
    #[serde(default = "takes_images_unless_it_says_no")]
    pub takes_images: bool,
    /// Empty if they cannot be read until it is ready.
    pub models: Vec<ModelSummary>,
}

fn takes_images_unless_it_says_no() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessState {
    Ready,
    /// `command` signs in when run in a terminal on this machine.
    SignedOut {
        command: String,
    },
    /// `help` says how to get it.
    NotInstalled {
        help: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSummary {
    pub model: ModelId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSummary {
    pub chat: ChatId,
    /// The agent's own title, or the start of the first prompt until it gives one.
    pub title: Option<String>,
    pub group: Option<GroupId>,
    /// Runs the chat, and has its folder. `None` in no network: this one.
    pub machine: Option<MachineId>,
    pub place: PlaceChoice,
    pub folder: ChatFolder,
    /// Where the chat's folder is on `machine`, as an absolute path. `None` until an
    /// agent first starts.
    pub path: Option<String>,
    /// The agent that was started last, or the one a person chose while none was.
    #[serde(default)]
    pub agent: Option<HarnessId>,
    pub tags: BTreeSet<Tag>,
    pub status: Status,
    /// When a person last sent a message or a turn last ended.
    pub last_active: Timestamp,
    pub archived: bool,
    /// The repository that its folder was cloned from, or will be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandError {
    pub reason: ErrorReason,
    /// What went wrong and how to fix it, for a person to read.
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorReason {
    ChatNotFound,
    /// The chat with this ID was deleted, and not every machine has removed it yet.
    ChatDeleted,
    /// The ID is already used for something else.
    Conflict,
    NotAllowed,
    InvalidRequest,
    /// A record is no longer what the write expected. Nothing was written.
    Changed,
    /// More than Runtime takes. The message names the limit.
    TooLarge,
    /// Nothing can do this at the moment. The same command may work later.
    Unavailable,
    /// A write may or may not have been made. Read again before you write again. Older
    /// apps read this as [`ErrorReason::Unknown`].
    Unsure,
    /// A login is missing or has expired. A person has to sign in first.
    SignInNeeded,
    Internal,
    #[serde(other)]
    Unknown,
}

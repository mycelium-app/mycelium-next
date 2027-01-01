//! What Runtime and the server of an app built on it say to each other, on top
//! of the ordinary commands. `docs-agent/apps.md` has the rules.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    id::{AppId, ChatId, GroupId, MachineId, McpServerId},
    mcp::Secret,
    mycelium,
    raw::RawJson,
    settings::Rule,
};

/// An installed app, as its `app.json` describes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub app: AppId,
    pub name: String,
    /// A program beside `runtime_server`, or an absolute path.
    pub server: String,
    /// Whether its server may ask for [`Command::OpenDesktop`].
    #[serde(default)]
    pub opens_desktops: bool,
}

/// Everything but the channels is refused for a connection that is not an app's
/// server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    /// A window switches streams after Done. Workspaces receives a ticket on its existing connection.
    OpenDesktop {
        chat: ChatId,
    },
    /// Redeems a single-use ticket on a new connection to the same server.
    AttachDesktop {
        ticket: Secret,
    },
    /// Answered by [`Reply::Record`].
    Read {
        address: Address,
    },
    /// Answered by [`Reply::Records`], ordered by address.
    List {
        /// `None` is every scope this machine may read.
        scope: Option<Scope>,
        prefix: String,
        /// Only records behind this one.
        after: Option<Address>,
        limit: u32,
    },
    /// Makes all of the changes or none, and answers with [`Reply::Written`].
    Write {
        changes: Vec<Change>,
    },
    /// Sends each record that matches as [`Event::Record`], answers, and then
    /// reports every change.
    Follow {
        scope: Option<Scope>,
        prefix: String,
    },
    Unfollow {
        scope: Option<Scope>,
        prefix: String,
    },
    /// How to run a program for a chat of this machine, in a terminal or with
    /// pipes, answered by [`Reply::Terminal`]. What it answers applies the chat's
    /// policy as it is now.
    PrepareTerminal {
        chat: ChatId,
        /// A program and its arguments. `None` is the person's shell.
        command: Option<Vec<String>>,
    },
    /// Answered by [`Reply::ChannelOpened`]. A server can only name its own app.
    OpenChannel {
        app: AppId,
        /// `None` is this machine.
        machine: Option<MachineId>,
    },
    /// Opens a channel on which a window uses an MCP server as the person who signed in
    /// to it: [`crate::person`]. Answered by [`Reply::ChannelOpened`]. Refused for an
    /// app's server, and for a machine that cannot change settings.
    OpenPersonChannel {
        server: McpServerId,
    },
    /// Asks for something of the Mycelium that a person signed in to, answered by
    /// [`Reply::Mycelium`]. `channel` is the open one of the window where the person
    /// asked for it. Refused unless that window is on this machine.
    Mycelium {
        channel: ChannelId,
        question: mycelium::Question,
    },
    Send {
        channel: ChannelId,
        message: RawJson,
    },
    CloseChannel {
        channel: ChannelId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    DesktopTicket {
        ticket: Secret,
    },
    Record(Option<Record>),
    Records {
        records: Vec<Record>,
        has_more: bool,
    },
    Written {
        version: u64,
    },
    Terminal(Terminal),
    Mycelium(mycelium::Answer),
    ChannelOpened {
        channel: ChannelId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// The first event a server gets, and again whenever the network changes.
    Started(Started),
    /// A record the server follows is new or changed.
    Record(Record),
    /// It was deleted, or this machine may no longer read it.
    RecordGone { address: Address, version: u64 },
    /// Whether changes to the store still arrive.
    StoreInReach(bool),
    /// Somebody opened a channel to this server.
    ChannelOpened { channel: ChannelId, by: OpenedBy },
    Message {
        channel: ChannelId,
        message: RawJson,
    },
    ChannelClosed {
        channel: ChannelId,
        /// For a person to read. `None` if the other end closed it.
        reason: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    pub app: AppId,
    /// `None` while this machine is in no network. Then there is no store, and no
    /// agent has tools.
    pub network: Option<NetworkIdentity>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkIdentity {
    pub id: String,
    pub machine: MachineId,
    /// The public Ed25519 key that signs calls, as a JWK.
    pub key: RawJson,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Address {
    pub scope: Scope,
    pub key: String,
}

/// Which machines can read a record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// Every machine of the network that runs the app's server.
    Network,
    /// Only machines that may use the group. `None` is No Group.
    Group(Option<GroupId>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub address: Address,
    pub value: RawJson,
    /// Goes up with every write, and is never used again, also not after a
    /// deletion.
    pub version: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub address: Address,
    /// `None` deletes the record.
    pub value: Option<RawJson>,
    pub expects: Expects,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expects {
    Anything,
    /// There is no record yet.
    Nothing,
    /// The record still has this version.
    Version(u64),
}

/// Records of the app that Runtime reads each time it starts the chat's agent. A
/// change counts from the next turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentInputs {
    /// A JSON string, for the agent to follow in the whole chat.
    pub instructions: Option<Address>,
    /// A JSON object of environment variables and their values. The agent and its
    /// commands can read them. No client can.
    pub environment: Option<Address>,
}

/// What to run, with nothing added or left out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terminal {
    pub program: String,
    pub arguments: Vec<String>,
    /// The complete environment.
    pub environment: BTreeMap<String, String>,
    pub folder: String,
}

/// A channel of one connection. Runtime chooses it and never uses it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChannelId(pub u64);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenedBy {
    /// A window on this machine. `None` is this one, in no network.
    Window(Option<MachineId>),
    /// The same app's server on this machine.
    Server(MachineId),
    /// The app of a phone that is connected to the control plane node `through`. What it may
    /// see has to be open to both.
    Phone {
        phone: MachineId,
        through: MachineId,
    },
    /// Runtime, for the tools of agents. Each message is one of MCP.
    Mcp,
}

/// In the `_meta` of an app's tool, the tags a chat must all have to be offered it.
pub const ONLY_FOR_KEY: &str = "mycelium/only_for";

/// What a tool does, in its `_meta` under [`Kind::KEY`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Changes nothing.
    Read,
    /// Changes only the calling chat or something it made, or adds something new
    /// for its group.
    Own,
    /// Changes something that others made, and it can be undone.
    Change,
    /// Starts an agent, a schedule, a duty or a desktop.
    Start,
    /// Makes something public.
    Share,
    /// Deletes for good.
    Delete,
    /// Stops or takes over what another agent does.
    Others,
    #[serde(other)]
    Unknown,
}

impl Kind {
    pub const KEY: &str = "mycelium/kind";

    /// What a group may do with the tool until a person chooses.
    pub fn start_rule(self) -> Rule {
        match self {
            Self::Read | Self::Own => Rule::Allow,
            Self::Change | Self::Start => Rule::Ask,
            Self::Share | Self::Delete | Self::Others | Self::Unknown => Rule::Deny,
        }
    }
}

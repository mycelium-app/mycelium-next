//! The messages between a connected app and the server, one JSON value each.
//! Fields that are not known are passed over, so that both can add to them.

use std::collections::BTreeMap;

use runtime_protocol::{
    id::{ChatId, GroupId, Timestamp},
    mcp::Secret,
};
use serde::{Deserialize, Serialize};

use crate::{
    draft::imported_filed,
    memory::{By, Filed, Learned, MemoryId, Place},
    message::Imported,
};

/// The version of these messages.
pub const CONTRACT: u32 = 1;

/// From a connected app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromApp {
    /// The first message.
    Connect {
        contract: u32,
        app: String,
        address: String,
        token: Secret,
        /// Whether a person is to be asked, if the app may not use the memories.
        ask: bool,
    },
    /// The last [`ToApp::Update`] was applied. The next comes only then.
    Applied,
    Ask {
        id: u64,
        request: AppRequest,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppRequest {
    Remember(Remember),
    Import {
        memories: Vec<FromMycelium>,
    },
    /// A chat of this group used these.
    Used {
        chat: ChatId,
        group: Option<GroupId>,
        memories: Vec<MemoryId>,
    },
    /// The app gives up its permission.
    Disconnect,
}

/// What the agent of a chat wants to keep.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remember {
    /// The app chooses it, so a repeat adds nothing.
    pub id: MemoryId,
    pub at: Timestamp,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub project: Option<String>,
    pub text: String,
    pub r#for: Audience,
    /// A person allowed this one.
    pub approved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    Group,
    EveryGroup,
}

/// A memory as Mycelium had it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FromMycelium {
    pub original: MemoryId,
    pub text: String,
    pub place: Place,
    pub project: Option<String>,
    /// `None` once that chat was deleted.
    pub chat: Option<ChatId>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl From<FromMycelium> for Imported {
    /// The chat of an agent that Mycelium no longer knows gets an ID that belongs
    /// to none, and so reads as one that is gone.
    fn from(memory: FromMycelium) -> Self {
        let chat = memory.chat.unwrap_or_else(ChatId::generate);
        Self {
            id: MemoryId::generate(),
            original: memory.original,
            text: memory.text,
            filed: imported_filed(memory.place, memory.project.as_deref()),
            learned: Learned {
                at: memory.created_at,
                by: By::Agent(chat),
                said_by_person: false,
            },
            updated: Some(memory.updated_at),
        }
    }
}

/// To a connected app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToApp {
    /// A person is asked.
    Waiting,
    /// A person denied it, or the question was withdrawn on another connection.
    Denied,
    /// Nobody answered in time.
    Expired,
    NotConnected,
    NoNetwork,
    OtherContract {
        contract: u32,
    },
    /// The app asked wrongly, or too often.
    Refused {
        message: String,
    },
    Connected,
    Rules(Rules),
    /// Each is new, or takes the place of the one with its ID. Without a value the
    /// app has to drop it.
    Update {
        memories: BTreeMap<MemoryId, Option<Copied>>,
    },
    /// Comes once, when everything was sent.
    Complete,
    /// Whether what is shown is current and can be changed.
    InReach(bool),
    Answer {
        id: u64,
        answer: AppAnswer,
    },
}

/// What the agents of each group may do with the places that this machine may use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub groups: Vec<KnownGroup>,
    /// One for each group, and one for No Group.
    pub agents: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownGroup {
    pub id: GroupId,
    pub name: String,
    /// Whether this machine may use it.
    pub is_here: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// `None` is No Group.
    pub group: Option<GroupId>,
    pub read: Vec<Place>,
    /// Read only when a person allows it.
    pub ask: Vec<Place>,
    pub add: Vec<Place>,
}

/// What a connected app keeps of a memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copied {
    pub id: MemoryId,
    pub original: Option<MemoryId>,
    pub text: String,
    pub filed: Filed,
    pub learned: Learned,
    pub checked_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppAnswer {
    Saved {
        memory: Copied,
        /// A person is asked whether every group gets to know it.
        is_asked: bool,
    },
    /// Repeat it as approved once a person has allowed it.
    AskFirst,
    /// Something is wrong with the request.
    Refused {
        message: String,
    },
    /// It cannot be saved for now.
    Unavailable {
        message: String,
    },
    /// One for each memory, in their order.
    Imported(Vec<Outcome>),
    Done,
}

/// What an import did with one memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Added,
    /// It was taken over before, and nothing changed.
    Known,
    /// Its text was replaced with a newer one.
    Replaced,
    Refused {
        message: String,
    },
}

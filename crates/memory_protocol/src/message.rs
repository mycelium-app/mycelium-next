use std::collections::BTreeMap;

use runtime_protocol::id::{GroupId, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{
    access::{Access, Level},
    connected::{AppKey, ConnectedApp},
    memory::{Filed, Learned, Memory, MemoryId, Place, Question, QuestionId, Tidied, TidiedId},
};

/// From a window to the server on its channel.
#[expect(
    clippy::large_enum_variant,
    reason = "it is only made to be sent, one at a time"
)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromWindow {
    /// The first message of a window on its channel.
    Open,
    Ask {
        /// The window chooses it, and never uses it again on this channel.
        id: u64,
        request: Request,
    },
    /// The last [`ToWindow::Update`] was applied. The next comes only then.
    Applied,
}

/// From the server to a window on its channel. It starts with everything that
/// the window's machine may see, as updates to an empty [`Everything`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToWindow {
    Update(Update),
    /// The first one comes once everything was sent.
    Store(Store),
    /// Comes after the updates that the request led to.
    Answer {
        id: u64,
        reply: Reply,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Store {
    /// This machine is in no network, so there are no memories.
    NoNetwork,
    InReach,
    /// What is shown may be old, and nothing can be saved.
    OutOfReach,
}

/// What the person asks for. Each is safe to send again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The app chooses the ID, so a repeat adds nothing.
    Add {
        id: MemoryId,
        text: String,
        filed: Filed,
    },
    /// Takes over memories of another app. One that was taken over before, also if it
    /// is forgotten now, changes nothing.
    Import {
        memories: Vec<Imported>,
    },
    /// Changes only what differs between the two, and nothing if somebody else has
    /// changed that since `before`.
    Edit {
        id: MemoryId,
        before: Written,
        after: Written,
    },
    Forget {
        ids: Vec<MemoryId>,
    },
    BringBack {
        id: MemoryId,
    },
    /// Gives a subject another name. If that one exists, the two become one.
    RenameSubject {
        place: Place,
        from: String,
        to: String,
    },
    Answer {
        question: QuestionId,
        answer: Answer,
    },
    SetAccess {
        group: Option<GroupId>,
        place: Place,
        level: Level,
    },
    /// Allows an app that asks, or denies it.
    AnswerApp {
        app: AppKey,
        is_allowed: bool,
    },
    DisconnectApp {
        app: AppKey,
    },
}

impl Request {
    /// The places it names, apart from those of the memories it is about.
    pub fn places(&self) -> Vec<Place> {
        match self {
            Self::Add { filed, .. } => vec![filed.place],
            Self::Edit { after, .. } => vec![after.filed.place],
            Self::Import { memories } => {
                let places = memories.iter().map(|memory| memory.filed.place);
                places.collect()
            }
            Self::RenameSubject { place, .. } => vec![*place],
            Self::SetAccess { group, place, .. } => {
                let group = group.map(Place::Group);
                group.into_iter().chain([*place]).collect()
            }
            Self::Forget { .. }
            | Self::BringBack { .. }
            | Self::Answer { .. }
            | Self::AnswerApp { .. }
            | Self::DisconnectApp { .. } => Vec::new(),
        }
    }
}

/// What a person writes in a memory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Written {
    pub text: String,
    pub filed: Filed,
}

/// A memory as another app had it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Imported {
    /// A new one. Another machine may have taken the same memory over into a group
    /// that this one does not know.
    pub id: MemoryId,
    /// The one it had there, so that a second import adds nothing.
    pub original: MemoryId,
    pub text: String,
    pub filed: Filed,
    pub learned: Learned,
    /// When the other app last changed it, if it says so.
    #[serde(default)]
    pub updated: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// Of two that disagree, forget the other one.
    Keep(MemoryId),
    /// Of two that disagree, keep both. Of one that may no longer be true, keep it.
    KeepAll,
    /// Forget one that is no longer true.
    Forget,
    /// Let every group know it.
    Allow,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    Refused(Refused),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    /// What went wrong and how to fix it, for a person to read.
    pub message: String,
    /// It may have been saved all the same. The same request can be sent again.
    #[serde(default)]
    pub is_unsure: bool,
}

/// All memories, or those that somebody may see.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Everything {
    pub memories: BTreeMap<MemoryId, Memory>,
    pub questions: BTreeMap<QuestionId, Question>,
    pub tidied: BTreeMap<TidiedId, Tidied>,
    pub access: Access,
    #[serde(default)]
    pub apps: BTreeMap<AppKey, ConnectedApp>,
}

/// What is different now, all at once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    /// Each is new, or takes the place of the one with its ID. Without a value it
    /// is gone for good.
    pub memories: BTreeMap<MemoryId, Option<Memory>>,
    pub questions: BTreeMap<QuestionId, Option<Question>>,
    pub tidied: BTreeMap<TidiedId, Option<Tidied>>,
    pub access: Option<Access>,
    #[serde(default)]
    pub apps: BTreeMap<AppKey, Option<ConnectedApp>>,
}

impl Update {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Everything {
    pub fn apply(&mut self, update: Update) {
        replace(&mut self.memories, update.memories);
        replace(&mut self.questions, update.questions);
        replace(&mut self.tidied, update.tidied);
        replace(&mut self.apps, update.apps);
        if let Some(access) = update.access {
            self.access = access;
        }
    }
}

fn replace<K: Ord, V>(all: &mut BTreeMap<K, V>, changed: BTreeMap<K, Option<V>>) {
    for (id, value) in changed {
        match value {
            Some(value) => {
                all.insert(id, value);
            }
            None => {
                all.remove(&id);
            }
        }
    }
}

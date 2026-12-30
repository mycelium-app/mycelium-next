use std::{fmt, str::FromStr};

use runtime_protocol::id::{ChatId, GroupId, Timestamp};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// How long a forgotten memory can be brought back.
pub const KEPT_AFTER_FORGETTING_MS: u64 = 30 * 24 * 60 * 60 * 1000;

macro_rules! uuid_id {
    ($($name:ident),+) => {$(
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub fn generate() -> Self {
                Self(Uuid::now_v7())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                text.parse().map(Self)
            }
        }
    )+};
}

uuid_id!(MemoryId, QuestionId, TidiedId);

/// Whose memory it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    EveryGroup,
    Group(GroupId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Person,
    /// The agent of this chat.
    Agent(ChatId),
}

/// Where a memory is listed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Filed {
    pub place: Place,
    pub subject: String,
    pub heading: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub id: MemoryId,
    pub text: String,
    pub filed: Filed,
    pub learned: Learned,
    pub checked: Option<Checked>,
    pub used: Used,
    /// Oldest first.
    pub changes: Vec<Change>,
    pub forgotten: Option<Forgotten>,
    /// The ID it had in the app that it was imported from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported: Option<MemoryId>,
    /// When that app last changed the text. `None` if it was rewritten here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_text_from: Option<Timestamp>,
}

impl Memory {
    /// When its text was written. Whoever replaces the text says which one they
    /// read.
    pub fn text_from(&self) -> Timestamp {
        let mut changes = self.changes.iter().rev();
        let rewritten = changes
            .find(|change| matches!(change.what, Changed::Text { .. } | Changed::Joined { .. }));
        rewritten.map_or(self.learned.at, |change| change.at)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Learned {
    pub at: Timestamp,
    pub by: By,
    /// The person said it, and the agent only wrote it down.
    pub said_by_person: bool,
}

/// Somebody made sure that it is still true.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    pub at: Timestamp,
    pub by: By,
    /// What was found. `None` if it was not said.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub times: u64,
    /// The chats that last used it, newest first, each once.
    pub chats: Vec<UsedIn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsedIn {
    pub chat: ChatId,
    pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub at: Timestamp,
    pub by: By,
    pub what: Changed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Changed {
    Text {
        before: String,
    },
    /// This many memories, with this one, became this one.
    Joined {
        count: usize,
        before: String,
    },
    Filed {
        before: Filed,
    },
    /// The person decided that no other group gets to know it.
    KeptInGroup,
    BroughtBack,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forgotten {
    pub at: Timestamp,
    pub by: By,
    pub reason: Option<String>,
}

impl Forgotten {
    /// When it is deleted for good.
    pub fn until(&self) -> Timestamp {
        Timestamp(self.at.0.saturating_add(KEPT_AFTER_FORGETTING_MS))
    }
}

/// Something that only the person can decide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: QuestionId,
    pub at: Timestamp,
    /// The chat whose agent asks.
    pub by: ChatId,
    /// Whoever may not read this place does not learn of the question.
    pub place: Place,
    pub ask: Ask,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ask {
    /// Both cannot be true.
    Disagree([Side; 2]),
    NoLongerTrue {
        memory: MemoryId,
        reason: String,
    },
    /// Whether every group may know what one group knows now.
    ForEveryGroup {
        memory: MemoryId,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    pub memory: MemoryId,
    /// The part that differs, such as "4100".
    pub label: String,
    /// What speaks for it.
    pub note: Option<String>,
}

impl Ask {
    pub fn memories(&self) -> Vec<MemoryId> {
        match self {
            Self::Disagree(sides) => sides.iter().map(|side| side.memory).collect(),
            Self::NoLongerTrue { memory, .. } | Self::ForEveryGroup { memory } => vec![*memory],
        }
    }
}

/// What an agent did to keep the memories in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tidied {
    pub id: TidiedId,
    pub at: Timestamp,
    pub by: ChatId,
    pub place: Place,
    pub what: Tidying,
    /// What those memories were about, in the agent's words.
    pub about: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tidying {
    Joined { count: usize, into: MemoryId },
    Forgot { count: usize },
}

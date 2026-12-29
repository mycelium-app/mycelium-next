use std::collections::BTreeSet;

use memory_protocol::memory::MemoryId;
use runtime_protocol::id::{ChatId, Timestamp};
use serde::{Deserialize, Serialize};

use crate::id::AgentId;

pub const LONGEST_MESSAGE: usize = 4000;

/// Kept in the scope of the group it was started in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Talk {
    pub title: String,
    /// The agents that take part. A person can join any talk.
    pub members: BTreeSet<AgentId>,
    /// `None` if a person started it.
    pub started_by: Option<AgentId>,
    pub started_at: Timestamp,
    pub last_at: Timestamp,
    pub messages: u32,
    #[serde(default)]
    pub ended: Option<Ended>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub at: Timestamp,
    /// `None` if a person ended it.
    pub by: Option<AgentId>,
    /// What they agreed, if they did.
    pub agreement: Option<String>,
    /// Where Memories keeps what they agreed.
    #[serde(default)]
    pub memory: Option<MemoryId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// `None` is a person.
    pub from: Option<AgentId>,
    pub at: Timestamp,
    pub text: String,
    /// A chat that the message is about.
    #[serde(default)]
    pub link: Option<ChatId>,
}

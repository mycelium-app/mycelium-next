use runtime_protocol::id::{ChatId, RouteId, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{
    agent::{Used, Wake},
    id::AgentId,
};

/// A round that ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Round {
    pub started_at: Timestamp,
    pub ended_at: Timestamp,
    /// Where its conversation is.
    pub chat: ChatId,
    pub wakes: Vec<Wake>,
    pub outcome: Outcome,
    /// What it did, or what went wrong.
    pub summary: String,
    /// `None` if the agent program does not say.
    pub tokens: Option<u64>,
}

impl Round {
    /// It only reacted to the rounds of others, so nobody is told that it ended.
    /// Otherwise two agents that watch each other would never rest.
    pub fn only_took_note(&self) -> bool {
        let mut wakes = self.wakes.iter();
        !self.wakes.is_empty() && wakes.all(|wake| matches!(wake, Wake::Ended { .. }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    NothingToDo,
    Stopped,
    Failed,
}

/// Something that happened to an agent and shows in no other record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub agent: AgentId,
    pub at: Timestamp,
    /// `None` is a person, or the chat in `by_chat`.
    pub by: Option<AgentId>,
    #[serde(default)]
    pub by_chat: Option<ChatId>,
    pub what: What,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Paused,
    Resumed,
    Stopped,
    Archived,
    Restored,
    DutyChanged,
    RouteChanged {
        from: Option<RouteId>,
        to: Option<RouteId>,
    },
}

/// What the history still needs of an agent that was deleted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gone {
    pub name: String,
    /// Its chats, which are deleted with it.
    pub chats: Vec<ChatId>,
    pub started_by: Option<AgentId>,
    #[serde(default)]
    pub started_by_chat: Option<ChatId>,
    pub started_at: Timestamp,
    pub at: Timestamp,
    /// Its tokens still count towards the limit of the day.
    #[serde(default)]
    pub used: Used,
}

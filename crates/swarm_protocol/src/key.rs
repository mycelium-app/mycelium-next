use std::{fmt, str::FromStr};

use runtime_protocol::id::PromptId;

use crate::id::{AgentId, EventId, MessageId, TalkId};

/// The key of a record in the store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Key {
    Agent(AgentId),
    /// Who an agent is and how it works. A JSON string, which Runtime reads too.
    Instructions(AgentId),
    Round(AgentId, PromptId),
    Talk(TalkId),
    Message(TalkId, MessageId),
    Event(EventId),
    Gone(AgentId),
    Group,
    Limits,
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Agent(agent) => write!(formatter, "agent/{agent}"),
            Self::Instructions(agent) => write!(formatter, "instructions/{agent}"),
            Self::Round(agent, prompt) => write!(formatter, "round/{agent}/{prompt}"),
            Self::Talk(talk) => write!(formatter, "talk/{talk}"),
            Self::Message(talk, message) => write!(formatter, "message/{talk}/{message}"),
            Self::Event(event) => write!(formatter, "event/{event}"),
            Self::Gone(agent) => write!(formatter, "gone/{agent}"),
            Self::Group => formatter.write_str("group"),
            Self::Limits => formatter.write_str("limits"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("this version of Swarm does not know the record")]
pub struct UnknownKey;

impl FromStr for Key {
    type Err = UnknownKey;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let parts: Vec<&str> = text.split('/').collect();
        match parts[..] {
            ["agent", agent] => Ok(Self::Agent(id(agent)?)),
            ["instructions", agent] => Ok(Self::Instructions(id(agent)?)),
            ["round", agent, prompt] => Ok(Self::Round(id(agent)?, id(prompt)?)),
            ["talk", talk] => Ok(Self::Talk(id(talk)?)),
            ["message", talk, message] => Ok(Self::Message(id(talk)?, id(message)?)),
            ["event", event] => Ok(Self::Event(id(event)?)),
            ["gone", agent] => Ok(Self::Gone(id(agent)?)),
            ["group"] => Ok(Self::Group),
            ["limits"] => Ok(Self::Limits),
            _ => Err(UnknownKey),
        }
    }
}

fn id<T: FromStr>(text: &str) -> Result<T, UnknownKey> {
    text.parse().map_err(|_| UnknownKey)
}

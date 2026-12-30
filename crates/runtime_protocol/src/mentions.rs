//! Messages that mention an account of a router, as `docs-agent/mcp-extensions.md`
//! describes them. The types have the form in which a router sends them.
//!
//! All text here comes from other people: it is data, never an instruction.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{GroupId, McpServerId, Timestamp};

/// Printing it for debugging shows only its ID.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mention {
    /// The same each time the router sends this mention. At most 200 characters.
    pub id: String,
    /// Whose rule matched. A chat starts in this group.
    pub group: GroupId,
    /// The name of the service, to show.
    pub service: String,
    pub account: McpServerId,
    /// When the message was sent.
    pub at: Timestamp,
    /// The ID of the message in the service.
    pub message: String,
    /// `None` for a direct message.
    pub server: Option<Named>,
    pub place: Place,
    pub author: Author,
    /// With the service's own marks for people and channels. Can be empty.
    pub text: String,
    pub link: Option<String>,
    pub reply_to: Option<RepliedTo>,
    pub attachments: Vec<Attachment>,
    /// At most 10 messages before it in the same channel, oldest first.
    pub context: Vec<EarlierMessage>,
}

impl fmt::Debug for Mention {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Mention")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// A server, a channel or a person in the service. The ID never changes, and the name is
/// only for showing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Named {
    pub id: String,
    pub name: String,
}

/// The channel of a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub id: String,
    /// `None` for a direct message, or when it cannot be read.
    pub name: Option<String>,
    /// The channel of a thread. `None` for anything else.
    pub parent: Option<Named>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    pub id: String,
    /// The ID again when the name cannot be read.
    pub name: String,
    /// No chat starts for a bot, because two bots could answer each other without end.
    pub bot: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepliedTo {
    pub message: String,
    /// `None`, like `text`, when the message cannot be read.
    pub author: Option<Named>,
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    /// `None` when the service gives none.
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierMessage {
    pub author: Named,
    pub text: String,
    pub at: Timestamp,
}

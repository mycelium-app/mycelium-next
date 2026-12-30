//! What a search in the chats finds. It covers the chats that `list_chats` answers,
//! also archived ones.

use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::id::{ChatId, Mark, Timestamp};

/// A title or a message that has every word of the search.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub chat: ChatId,
    pub source: Source,
    /// The entry in which it began.
    pub entry: Mark,
    pub at: Timestamp,
    pub extract: Extract,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// The title an agent gave the chat.
    Title,
    Person,
    Agent,
}

/// Part of a text around its first match, on one line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extract {
    pub text: String,
    /// The words that match, as ranges of bytes in `text`, in order.
    pub matches: Vec<Range<usize>>,
}

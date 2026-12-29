//! What a window asks of the files in a chat's folder.

use runtime_protocol::id::Timestamp;
use serde::{Deserialize, Serialize};

/// Paths are relative to the chat's folder, with `/` between their parts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// What is in a folder, answered by [`Reply::Entries`]. An empty path is the
    /// chat's folder.
    List { path: String },
    /// The start of a file for showing it, answered by [`Reply::Preview`].
    Preview { path: String },
    /// A part of a file, answered by [`Reply::Part`].
    Read { path: String, from: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Entries(Vec<Entry>),
    Preview(Preview),
    Part {
        /// In base64. Empty at the end of the file.
        bytes: String,
        size: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub is_folder: bool,
    pub changed_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preview {
    Text {
        text: String,
        is_cut: bool,
    },
    /// Not text, or too large to show.
    None {
        size: u64,
    },
}

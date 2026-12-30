//! What the server of an app brings over from Mycelium, with the login that a person
//! gave this machine for an import.

use serde::{Deserialize, Serialize};

use crate::id::{GroupId, ImportedId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// Answered by [`Answer::Part`]. A channel has one reading at a time.
    Read {
        reading: Reading,
        /// How many bytes the server has already. 0 reads it from Mycelium, and the
        /// other parts belong to what was read then.
        from: u64,
    },
    /// Makes a group of Mycelium here, under the same ID, if there is none yet.
    /// Answered by [`Answer::GroupIsHere`].
    MakeGroup { group: GroupId },
}

/// Each document is a JSON object with some of the lists of Mycelium's setup export, as
/// Mycelium gives them. Each of its `machines` also has `runtime_machine`: the one
/// machine here with that name or host name, or null.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reading {
    /// `groups`, `machines`, `assistants`, `schedules` and `projects`.
    Assistants,
    /// `groups`, `machines`, `duties` and `projects`.
    Duties,
    /// The bytes of one file.
    AssistantFile { assistant: ImportedId, path: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// A person has to sign in to Mycelium, on the import page of the settings.
    SignedOut,
    /// Mycelium has to be updated, and then a person signs in again.
    MyceliumIsTooOld,
    Part(Part),
    GroupIsHere,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    /// In base64, small enough to be sent on in one message of a channel.
    pub data: String,
    /// How many bytes all parts have together.
    pub total: u64,
}

//! Bringing assistants and projects here from Mycelium. They keep their IDs.

use std::collections::BTreeSet;

use runtime_protocol::id::GroupId;
use serde::{Deserialize, Serialize};

use crate::record::{AssistantId, ProjectId};

/// What Mycelium has, for a person to choose from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub assistants: Vec<FoundAssistant>,
    pub projects: Vec<FoundProject>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundAssistant {
    pub id: AssistantId,
    pub name: String,
    pub icon: String,
    pub colour: String,
    pub files: usize,
    pub schedules: usize,
    /// Importing it again only brings the files that are missing here.
    pub is_here: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundProject {
    pub id: ProjectId,
    pub name: String,
    pub group: Option<GroupId>,
    /// The names of the machines here that should have its folder. A project without
    /// one cannot be imported.
    pub machines: Vec<String>,
    /// Importing it again only adds the machines that are missing here.
    pub is_here: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub assistants: BTreeSet<AssistantId>,
    pub projects: BTreeSet<ProjectId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    /// How many of the chosen ones are here now.
    pub imported: usize,
    /// Only the ones that a person has something to know about.
    pub notes: Vec<Noted>,
    /// What belongs to none of the chosen ones, for a person to read.
    pub left_out: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Noted {
    pub of: Of,
    pub name: String,
    /// Sentences for a person to read, without their full stops.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Of {
    Assistant { icon: String, colour: String },
    Project { group: Option<GroupId> },
}

/// Answers both requests of an import.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// A person has to sign in to Mycelium on this machine first.
    SignedOut,
    /// Mycelium has to be updated, and then a person signs in again.
    MyceliumIsTooOld,
    Found(Found),
    Imported(Outcome),
}

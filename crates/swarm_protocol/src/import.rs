//! Agents on duty in Mycelium, as they would be here.

use serde::{Deserialize, Serialize};

use crate::action::Start;

/// An agent to look at before [`Action::Import`](crate::action::Action::Import).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    pub start: Start,
    pub state: State,
    /// Its duty is not paused in Mycelium.
    pub runs_there: bool,
    /// What does not come with it.
    pub left_out: Vec<LeftOut>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    New,
    /// It stays as it is here, also in these parts that are others in Mycelium.
    Here {
        differs: Vec<Part>,
    },
    /// It was deleted here, and does not come back.
    Deleted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Name,
    Group,
    Duty,
    Instructions,
    Timer,
    Pushed,
    Folders,
    TokenLimit,
}

/// Both for a person to read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftOut {
    pub what: String,
    pub reason: String,
}

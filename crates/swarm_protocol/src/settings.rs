use std::collections::BTreeSet;

use runtime_protocol::id::GroupId;
use serde::{Deserialize, Serialize};

/// What all agents may use together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub tokens_a_day: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tokens_a_day: 100_000_000,
        }
    }
}

/// Swarm's choices for a group. Whether its agents may start others is a rule for
/// a tool, and Runtime keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupChoices {
    /// Off keeps its agents from starting rounds by themselves.
    pub on: bool,
    /// Groups whose agents its own may talk with. Each lists the other.
    #[serde(default)]
    pub talks_with: BTreeSet<Option<GroupId>>,
}

impl Default for GroupChoices {
    fn default() -> Self {
        Self {
            on: true,
            talks_with: BTreeSet::new(),
        }
    }
}

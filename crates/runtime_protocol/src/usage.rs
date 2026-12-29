//! How much of an account is used, as the machine that runs its agent sees it.

use serde::{Deserialize, Serialize};

use crate::{
    id::{AccountId, ModelId, Timestamp},
    settings::Percent,
};

/// Everything an account's provider reports, read at one moment. A window that
/// is left out no longer exists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageReading {
    pub account: AccountId,
    pub at: Timestamp,
    pub windows: Vec<UsageWindow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// The same in every reading of this account. Windows for different models
    /// may share a name.
    pub name: String,
    /// What the agent calls it, for a person to read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// `None` for a balance or a limit that does not repeat.
    pub length_ms: Option<u64>,
    /// Set if it only counts this model.
    pub model: Option<ModelId>,
    pub used: Percent,
    pub resets_at: Option<Timestamp>,
}

/// The provider turned a request away.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRefusal {
    pub account: AccountId,
    /// Set if the provider said that only this model is refused.
    pub model: Option<ModelId>,
    pub at: Timestamp,
    pub reason: RefusalReason,
    /// When it may work again, if the provider said.
    pub until: Option<Timestamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalReason {
    /// The account has no usage left.
    UsedUp,
    /// Too many requests at once. The account still has usage.
    TooFast,
}

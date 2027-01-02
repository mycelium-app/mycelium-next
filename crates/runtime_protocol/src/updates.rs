//! How the machines of a network get new versions of Runtime.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    id::{MachineId, Timestamp},
    settings::SettingId,
};

/// The name of the setting that holds [`Updates`].
const SETTING: &str = "updates";

/// The name of the question with which the ledger's leader tells an arbiter an
/// [`ArbiterOrder`]. The arbiter answers with an [`ArbiterReport`].
pub const UPDATES_FOR_ARBITER: &str = "updates_for_arbiter";

/// The setting `updates`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Updates {
    /// These update only when a person asks. Every other machine updates by itself.
    pub by_hand: BTreeSet<MachineId>,
}

impl Updates {
    pub fn setting_id() -> SettingId {
        SettingId::Named(SETTING.to_owned())
    }
}

/// How Runtime came onto a machine, which decides who replaces it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Installed {
    /// By `install.sh`. Runtime replaces itself.
    Download,
    /// By Nix. Runtime cannot replace itself.
    Nix,
}

/// What a machine says about new versions of Runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub installed: Installed,
    /// A published version newer than the machine's own.
    pub newer: Option<String>,
    pub state: UpdateState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    /// A person ordered it, and another machine updates first.
    Waiting {
        to: String,
    },
    Updating {
        to: String,
    },
    /// The download could not be fetched. That does not count against the version.
    NotDownloaded {
        version: String,
        /// When the machine tries again by itself.
        again_at: Timestamp,
    },
    /// The machine runs the version it had before. It does not try this one again
    /// by itself.
    Failed {
        version: String,
        /// What went wrong, as one clause that names the version, such as "0.9.0 did not start".
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArbiterOrder {
    /// Only asks for the report.
    Report,
    /// A person wants this version there. The arbiter updates once its turn comes, and
    /// reports until then that it waits. An arbiter before 0.14.6 does not answer this.
    Wait { to: String },
    /// Also if this version failed before. An older version than the one that the arbiter
    /// waits for changes nothing.
    Update { to: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArbiterReport {
    pub version: String,
    pub updates: UpdateStatus,
    /// The version that does not work there, also while the state says something else. An
    /// arbiter before 0.14.6 says it only in the state.
    #[serde(default)]
    pub failed: Option<String>,
    /// Whether it knows [`ArbiterOrder::Wait`]. One before 0.14.6 does not.
    #[serde(default)]
    pub remembers_orders: bool,
}

//! How a harness itself is set up.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{id::HarnessId, raw::RawJson, settings::Percent};

/// What a person sets for one harness, or for all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HarnessSettings {
    pub main: MainSettings,
    /// Refused for all harnesses together, because each has its own names.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub own: BTreeMap<String, RawJson>,
    /// Names such as `main.reply_language` or `own.theme` of settings here that a version
    /// which does not know them may leave out. Any other setting that it does not know keeps
    /// the agent from starting, so a missing mark is safe. Only a harmless setting that is
    /// newer than this field needs one, written by whoever writes the setting.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub harmless: BTreeSet<String>,
}

/// The efforts that a main setting can name, in order, lowest first.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// The settings that mean the same in every harness. `None` follows the ones
/// shared by all harnesses, and there it follows Runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MainSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction: Option<Compaction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<Percent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_when_idle: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compaction_instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longest_output_characters: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub highest_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_reasoning: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_tools: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_tool: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub longest_command_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_commands: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_search: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_fetch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagents: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub most_subagents: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub questions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_instructions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder_settings: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hooks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit_in_commits: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updates: Option<Updates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_usage_data: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delete_files_after_days: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compaction {
    /// Runtime shortens long chats itself, in the same way for every harness: between two
    /// turns, a chat goes on in a new session from a summary.
    Runtime,
    /// The harness shortens long chats in its own way.
    Harness,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Updates {
    Automatic,
    Off,
}

/// What can be set for a harness. Only Vibe is asked what its installed version offers. For
/// the others it is what the version offers that the list was read from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessSettingList {
    pub harness: HarnessId,
    /// The version of the harness that `own` was read from; `None` from an older machine.
    #[serde(default)]
    pub version: Option<String>,
    /// The fields of [`MainSettings`] that do something in this harness.
    pub main: BTreeSet<String>,
    /// What Runtime uses for a main setting nobody has set.
    pub defaults: MainSettings,
    pub own: Vec<OwnSetting>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnSetting {
    /// As the harness names it.
    pub name: String,
    pub description: String,
    /// What the setting belongs with.
    pub section: String,
    pub kind: SettingKind,
    /// Runtime decides it, by itself or from a main setting, so it cannot be set.
    pub set_by_runtime: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    Switch,
    Number,
    Text,
    Choice(Vec<String>),
    /// Anything else, written as JSON.
    Json,
}

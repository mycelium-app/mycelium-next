//! What a person can set for each agent, and what Runtime decides itself.

use std::{path::Path, process::Stdio, time::Duration};

use runtime_protocol::{
    harness::{Compaction, HarnessSettingList, HarnessSettings, MainSettings, OwnSetting},
    harness::{SettingKind, Updates},
    id::HarnessId,
    raw::RawJson,
    settings::Percent,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::{process::Command, time::timeout};

use crate::{harness::Harness, sign_in::beside, spec::Spec};

const LIST_TIME: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SettingError {
    #[error("{0} has no setting named {1}")]
    Unknown(&'static str, String),
    #[error("{1} of {0} cannot be changed, because Runtime sets it")]
    SetByRuntime(&'static str, String),
    #[error("{0} has to be {1}")]
    WrongKind(String, String),
}

/// What can be set for an agent. An agent that can print its settings is run for it,
/// without a login, and what its version does not have is left out.
pub async fn list(harness: Harness, program: Option<&Path>) -> HarnessSettingList {
    let mut own = own_settings(harness);
    if harness == Harness::Vibe
        && let Some(installed) = vibe_schema(program).await
    {
        own.retain(|setting| installed.properties.contains_key(&setting.name));
    }

    let main = main_fields(harness).iter().map(|&name| name.to_owned());
    HarnessSettingList {
        harness: HarnessId::new(harness.id()),
        main: main.collect(),
        defaults: layered(harness, &[&defaults()]),
        own,
    }
}

/// Refuses what [`Agents::start`](crate::agent::Agents::start) would refuse. No error
/// repeats a value.
pub fn check(harness: Harness, settings: &HarnessSettings) -> Result<(), SettingError> {
    let known = own_settings(harness);
    let mut own = settings.own.iter();
    own.try_for_each(|(name, value)| check_one(harness, &known, name, value))
}

fn check_one(
    harness: Harness,
    known: &[OwnSetting],
    name: &str,
    value: &RawJson,
) -> Result<(), SettingError> {
    let Some(setting) = known.iter().find(|setting| setting.name == name) else {
        return Err(SettingError::Unknown(harness.name(), name.to_owned()));
    };
    if setting.set_by_runtime {
        return Err(SettingError::SetByRuntime(harness.name(), name.to_owned()));
    }

    match refusal(&setting.kind, value) {
        Some(wanted) => Err(SettingError::WrongKind(name.to_owned(), wanted)),
        None => Ok(()),
    }
}

/// What the value should have been, if it is something else.
fn refusal(kind: &SettingKind, value: &RawJson) -> Option<String> {
    let value: Value = value.read().unwrap_or_default();
    let (is_right, wanted) = match kind {
        SettingKind::Switch => (value.is_boolean(), "true or false".to_owned()),
        SettingKind::Number => (value.is_number(), "a number".to_owned()),
        SettingKind::Text => (value.is_string(), "text".to_owned()),
        SettingKind::Choice(choices) => {
            let is_offered = choices.iter().any(|choice| value == **choice);
            (is_offered, format!("one of {}", choices.join(", ")))
        }
        SettingKind::Json => (!value.is_null(), "JSON other than null".to_owned()),
    };
    (!is_right).then_some(wanted)
}

/// The main settings that count for a chat. One that its agent cannot do is `None`.
pub(crate) fn chosen(spec: &Spec) -> MainSettings {
    let layers = [&defaults(), &spec.shared_settings, &spec.settings.main];
    let mut chosen = layered(spec.harness, &layers);
    let parts = [&spec.instructions, &chosen.extra_instructions];
    let parts: Vec<_> = parts.into_iter().flatten().map(String::as_str).collect();
    let instructions = parts.into_iter().filter(|text| !text.trim().is_empty());
    let instructions = instructions.collect::<Vec<_>>().join("\n\n");
    chosen.extra_instructions = (!instructions.is_empty()).then_some(instructions);
    chosen.effort = spec.effort.clone().or(chosen.effort);
    if !spec.web_search {
        chosen.web_search = Some(false);
    }

    chosen
}

/// The agent's own settings of a chat, under the agent's names, without what [`check`]
/// refuses.
pub(crate) fn own(spec: &Spec) -> Map<String, Value> {
    let known = own_settings(spec.harness);
    let settings = spec.settings.own.iter();
    let allowed =
        settings.filter(|(name, value)| check_one(spec.harness, &known, name, value).is_ok());
    let values = allowed.filter_map(|(name, value)| Some((name.clone(), value.read().ok()?)));
    values.collect()
}

/// A later layer wins over an earlier one. Nothing is shortened at a limit when a person
/// turned that off.
fn layered(harness: Harness, layers: &[&MainSettings]) -> MainSettings {
    let mut fields = Map::new();
    for layer in layers {
        if let Ok(Value::Object(layer)) = serde_json::to_value(layer) {
            fields.extend(layer);
        }
    }

    if fields.get("compaction") == Some(&json!(Compaction::Off)) {
        fields.remove("compact_at");
    }

    fields.retain(|name, _| main_fields(harness).contains(&name.as_str()));
    serde_json::from_value(Value::Object(fields)).unwrap_or_default()
}

fn defaults() -> MainSettings {
    MainSettings {
        compaction: Some(Compaction::Runtime),
        compact_at: Some(Percent::whole(80)),
        compact_when_idle: Some(true),
        longest_output_characters: Some(30_000),
        effort: Some("medium".to_owned()),
        highest_effort: Some("high".to_owned()),
        show_reasoning: Some(true),
        fast_mode: Some(false),
        file_tools: Some(true),
        command_tool: Some(true),
        longest_command_seconds: Some(600),
        background_commands: Some(true),
        web_search: Some(true),
        web_fetch: Some(true),
        subagents: Some(true),
        most_subagents: Some(4),
        questions: Some(true),
        folder_instructions: Some(true),
        folder_settings: Some(false),
        memory: Some(false),
        skills: Some(true),
        plugins: Some(false),
        hooks: Some(false),
        credit_in_commits: Some(true),
        updates: Some(Updates::Automatic),
        send_usage_data: Some(false),
        ..MainSettings::default()
    }
}

fn main_fields(harness: Harness) -> &'static [&'static str] {
    match harness {
        Harness::ClaudeCode => &[
            "compaction",
            "compact_at",
            "compact_when_idle",
            "compaction_instructions",
            "longest_output_characters",
            "effort",
            "highest_effort",
            "show_reasoning",
            "fast_mode",
            "reply_language",
            "file_tools",
            "command_tool",
            "longest_command_seconds",
            "background_commands",
            "web_search",
            "web_fetch",
            "subagents",
            "most_subagents",
            "questions",
            "extra_instructions",
            "folder_instructions",
            "folder_settings",
            "memory",
            "skills",
            "hooks",
            "credit_in_commits",
            "updates",
            "send_usage_data",
            "delete_files_after_days",
        ],
        Harness::Codex => &[
            "compaction",
            "compact_at",
            "compact_when_idle",
            "compaction_instructions",
            "longest_output_characters",
            "effort",
            "show_reasoning",
            "fast_mode",
            "command_tool",
            "background_commands",
            "web_search",
            "subagents",
            "most_subagents",
            "questions",
            "extra_instructions",
            "folder_instructions",
            "memory",
            "skills",
            "plugins",
            "hooks",
            "send_usage_data",
        ],
        Harness::OpenCode => &[
            "compaction",
            "compact_at",
            "compact_when_idle",
            "compaction_instructions",
            "longest_output_characters",
            "effort",
            "file_tools",
            "command_tool",
            "web_search",
            "web_fetch",
            "subagents",
            "questions",
            "extra_instructions",
            "skills",
            "updates",
        ],
        Harness::Vibe => &[
            "compaction",
            "compact_at",
            "compact_when_idle",
            "compaction_instructions",
            "longest_output_characters",
            "effort",
            "file_tools",
            "command_tool",
            "longest_command_seconds",
            "background_commands",
            "web_search",
            "web_fetch",
            "subagents",
            "most_subagents",
            "questions",
            "extra_instructions",
            "skills",
            "credit_in_commits",
            "send_usage_data",
        ],
        Harness::Mock => &[
            "extra_instructions",
            "compaction",
            "compact_at",
            "compact_when_idle",
            "compaction_instructions",
        ],
    }
}

#[derive(Default, Deserialize)]
struct Reviewed {
    settings: Vec<OwnSetting>,
}

/// The settings that were read and sorted by hand, from the version that each file
/// names. A setting that is in none of them cannot be set.
fn own_settings(harness: Harness) -> Vec<OwnSetting> {
    let list = match harness {
        Harness::ClaudeCode => include_str!("settings/claude.json"),
        Harness::Codex => include_str!("settings/codex.json"),
        Harness::OpenCode => include_str!("settings/opencode.json"),
        Harness::Vibe => include_str!("settings/vibe.json"),
        Harness::Mock => return Vec::new(),
    };
    let list: Reviewed = serde_json::from_str(list).unwrap_or_default();
    list.settings
}

#[derive(Deserialize)]
struct Schema {
    properties: Map<String, Value>,
}

async fn vibe_schema(program: Option<&Path>) -> Option<Schema> {
    let program = Harness::Vibe.find_program(program).ok()?;
    let empty_home = tempfile::tempdir().ok()?;
    let printed = Command::new(beside(&program, "vibe"))
        .args(["config", "schema"])
        .current_dir(empty_home.path())
        .env("VIBE_HOME", empty_home.path())
        .env("VIBE_ENABLE_TELEMETRY", "false")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let printed = timeout(LIST_TIME, printed).await.ok()?.ok()?;
    serde_json::from_slice(&printed.stdout).ok()
}

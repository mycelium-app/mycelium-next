//! What a person can set for each agent, and what Runtime decides itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs,
    path::Path,
    process::Stdio,
    time::Duration,
};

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
use tokio::{io::AsyncReadExt, process::Command, time::timeout};

use crate::{
    harness::Harness,
    private_folder::private_folder,
    process_group::ProcessGroup,
    setup::{CLAUDE_NO_UPDATES, OPENCODE_NO_UPDATES, turn_usage_data_off, use_places},
    sign_in::beside,
    spec::Spec,
};

const LIST_TIME: Duration = Duration::from_secs(20);
const LONGEST_VERSION: usize = 64;

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum SettingError {
    #[error("{0} has no setting named {1}")]
    Unknown(&'static str, String),
    #[error("{1} of {0} cannot be changed, because Runtime sets it")]
    SetByRuntime(&'static str, String),
    #[error("{0} has to be {1}")]
    WrongKind(String, String),
}

/// What can be set for an agent, as the version offers it that the list was read from. Only
/// Vibe can print its settings: it is run for them, without a login, and what its installed
/// version does not have is left out.
pub async fn list(harness: Harness, program: Option<&Path>) -> HarnessSettingList {
    let mut own = own_settings(harness);
    if harness == Harness::Vibe
        && let Some(installed) = vibe_schema(program).await
    {
        own.retain(|setting| installed.properties.contains_key(&setting.name));
    }

    let main = main_fields(harness).iter().map(|&name| name.to_owned());
    let version = reviewed(harness).version;
    HarnessSettingList {
        harness: HarnessId::new(harness.id()),
        version: (!version.is_empty()).then_some(version),
        main: main.collect(),
        defaults: layered(harness, &[&defaults()]),
        own,
    }
}

/// The version of the installed agent. `program` is the one that a chat would start, as in
/// [`Harness::find_program`]. `None` if it is not installed or does not say which version it
/// is, and for [`Harness::Mock`]. It is at most 64 ASCII letters, digits, `.`, `-` and `+`. The
/// agent is run for it with an empty home and login folder.
pub async fn installed_version(harness: Harness, program: Option<&Path>) -> Option<String> {
    if harness == Harness::Mock {
        return None;
    }

    let program = harness.find_program(program).ok()?;
    let folder = private_folder().tempdir().ok()?;
    let [home, login] = ["home", "login"].map(|name| folder.path().join(name));
    fs::create_dir(&home).ok()?;
    fs::create_dir(&login).ok()?;

    let mut environment: BTreeMap<OsString, OsString> = env::vars_os().collect();
    environment.insert("HOME".into(), home.clone().into());
    for (name, place) in [
        ("XDG_CONFIG_HOME", ".config"),
        ("XDG_CACHE_HOME", ".cache"),
        ("XDG_DATA_HOME", ".local/share"),
        ("XDG_STATE_HOME", ".local/state"),
    ] {
        environment.insert(name.into(), home.join(place).into());
    }

    use_places(harness, Some(&login), None, None, &mut environment);
    turn_usage_data_off(harness, &mut environment);
    for name in [CLAUDE_NO_UPDATES, OPENCODE_NO_UPDATES] {
        environment.insert(name.into(), "1".into());
    }

    let mut process = Command::new(program)
        .args(harness.version_arguments())
        .current_dir(&home)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let group = ProcessGroup::of(&process);
    let mut output = process.stdout.take()?;
    let mut printed = Vec::new();
    let ended = async {
        let status = process.wait().await;
        drop(group);
        status
    };
    let finished = async { tokio::join!(ended, output.read_to_end(&mut printed)) };
    let (status, read) = timeout(LIST_TIME, finished).await.ok()?;
    read.ok()?;
    if !status.ok()?.success() {
        return None;
    }

    let printed = String::from_utf8_lossy(&printed);
    let mut words = printed.split_whitespace();
    words.find_map(|word| {
        let number = word.strip_prefix('v').unwrap_or(word);
        let is_version = number.starts_with(|first: char| first.is_ascii_digit())
            && number.contains('.')
            && number.len() <= LONGEST_VERSION
            && number
                .chars()
                .all(|it| it.is_ascii_alphanumeric() || ".-+".contains(it));
        is_version.then(|| number.to_owned())
    })
}

/// Refuses what [`Agents::start`](crate::agent::Agents::start) would refuse. No error
/// repeats a value. What [`usable`] returns is never refused.
pub fn check(harness: Harness, settings: &HarnessSettings) -> Result<(), SettingError> {
    let known = own_settings(harness);
    let mut own = settings.own.iter();
    own.try_for_each(|(name, value)| check_one(harness, &known, name, value))
}

/// Saved settings, as far as this version can use them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usable {
    /// For [`Spec::shared_settings`].
    pub shared: MainSettings,
    /// For [`Spec::settings`].
    pub settings: HarnessSettings,
    /// A sentence for a person about each harmless setting that was left out. It names the
    /// setting and never shows its value.
    pub left_out: Vec<String>,
    /// A sentence for a person about each setting that may restrict the agent and that this
    /// version cannot use. The agent must not be started if there is one.
    pub prevents: Vec<String>,
}

/// What can be used of the saved [`HarnessSettings`] for all agents and of those for this
/// one. It never fails: what cannot be used is in [`Usable::left_out`] or
/// [`Usable::prevents`]. Of the shared ones, only the main settings count. This is about the
/// settings of agents only: policies and groups never depend on it.
pub fn usable(harness: Harness, shared: Option<&RawJson>, own: Option<&RawJson>) -> Usable {
    let mut usable = Usable::default();
    let (main, _, _) = usable.read_saved(harness, shared, "all agents");
    usable.shared = main;
    let (main, entries, marks) = usable.read_saved(harness, own, harness.name());
    usable.settings.main = main;
    match entries.map(|entries| entries.read::<BTreeMap<String, RawJson>>()) {
        Some(Ok(entries)) => {
            let known = sorted_settings(harness);
            for (name, value) in entries {
                match known.iter().find(|sorted| sorted.setting.name == name) {
                    None => {
                        let is_harmless = marks.contains(&format!("own.{name}"));
                        usable.cannot_use(&name, harness.name(), is_harmless);
                    }
                    Some(sorted) if sorted.setting.set_by_runtime => {
                        usable.left_out.push(format!(
                            "The setting {name} for {} is left out, because Mycelium Runtime \
                             sets it",
                            harness.name()
                        ));
                    }
                    Some(sorted) if refusal(&sorted.setting.kind, &value).is_some() => {
                        usable.cannot_use(&name, harness.name(), sorted.harmless);
                    }
                    Some(_) => drop(usable.settings.own.insert(name, value)),
                }
            }
        }
        Some(Err(_)) => usable.cannot_use("own", harness.name(), false),
        None => {}
    }

    usable
}

impl Usable {
    /// The main settings that can be read, the agent's own ones, still unread, and the
    /// names that are marked as harmless.
    fn read_saved(
        &mut self,
        harness: Harness,
        saved: Option<&RawJson>,
        whom: &str,
    ) -> (MainSettings, Option<RawJson>, BTreeSet<String>) {
        let Some(saved) = saved else {
            return Default::default();
        };
        let Ok(mut parts) = saved.read::<BTreeMap<String, RawJson>>() else {
            self.prevents.push(format!(
                "Update Mycelium Runtime on this machine: it cannot read the settings for {whom}"
            ));
            return Default::default();
        };

        let main = parts.remove("main");
        let own = parts.remove("own");
        let marks = parts.remove("harmless");
        let marks: BTreeSet<String> = marks
            .and_then(|marks| marks.read().ok())
            .unwrap_or_default();
        for name in parts.keys() {
            self.cannot_use(name, whom, false);
        }

        let mut fields = Map::new();
        match main.map(|main| main.read::<Map<String, Value>>()) {
            Some(Ok(main)) => {
                for (name, value) in main {
                    let alone = Map::from_iter([(name.clone(), value.clone())]);
                    if serde_json::from_value::<MainSettings>(Value::Object(alone)).is_ok() {
                        fields.insert(name, value);
                        continue;
                    }

                    let field = name.as_str();
                    let mut all = Harness::ALL.into_iter();
                    if !all.any(|any| main_fields(any).contains(&field)) {
                        let is_harmless = marks.contains(&format!("main.{name}"));
                        self.cannot_use(&name, whom, is_harmless);
                    } else if main_fields(harness).contains(&field) {
                        self.cannot_use(&name, whom, HARMLESS.contains(&field));
                    }
                }
            }
            Some(Err(_)) => self.cannot_use("main", whom, false),
            None => {}
        }

        let main = serde_json::from_value(Value::Object(fields)).unwrap_or_default();
        (main, own, marks)
    }

    fn cannot_use(&mut self, name: &str, whom: &str, is_harmless: bool) {
        if is_harmless {
            self.left_out.push(format!(
                "The setting {name} for {whom} is left out, because this version of Mycelium \
                 Runtime does not know it or its value"
            ));
        } else {
            self.prevents.push(format!(
                "Update Mycelium Runtime on this machine: it does not know the setting {name} \
                 for {whom} or its value, and the setting may restrict the agent"
            ));
        }
    }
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

/// The main settings that an agent can start without. A setting restricts if it limits or
/// turns off something that an agent may do, run, read, send, keep or spend, or holds a
/// person's instructions. In doubt it restricts.
const HARMLESS: [&str; 8] = [
    "compaction",
    "compact_at",
    "compact_when_idle",
    "longest_output_characters",
    "effort",
    "show_reasoning",
    "reply_language",
    "questions",
];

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
            "folder_settings",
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
    version: String,
    settings: Vec<Sorted>,
}

#[derive(Deserialize)]
struct Sorted {
    #[serde(flatten)]
    setting: OwnSetting,
    #[serde(default)]
    harmless: bool,
}

fn own_settings(harness: Harness) -> Vec<OwnSetting> {
    let sorted = sorted_settings(harness).into_iter();
    sorted.map(|sorted| sorted.setting).collect()
}

/// The settings that were read and sorted by hand, from the version that each file
/// names. A setting that is in none of them cannot be set.
fn sorted_settings(harness: Harness) -> Vec<Sorted> {
    reviewed(harness).settings
}

fn reviewed(harness: Harness) -> Reviewed {
    let list = match harness {
        Harness::ClaudeCode => include_str!("settings/claude.json"),
        Harness::Codex => include_str!("settings/codex.json"),
        Harness::OpenCode => include_str!("settings/opencode.json"),
        Harness::Vibe => include_str!("settings/vibe.json"),
        Harness::Mock => return Reviewed::default(),
    };
    serde_json::from_str(list).unwrap_or_default()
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

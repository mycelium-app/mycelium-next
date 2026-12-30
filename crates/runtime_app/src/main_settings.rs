//! The settings that mean the same in every harness, in the order they are shown.

use runtime_protocol::harness::EFFORTS;
use serde_json::Value;

pub struct MainSetting {
    /// The field of [`MainSettings`](runtime_protocol::harness::MainSettings).
    pub name: &'static str,
    pub label: &'static str,
    pub control: Control,
}

pub enum Control {
    Switch,
    /// Longer text, in a dialog of its own.
    Instructions,
    Choice(Choice),
}

pub struct Choice {
    pub values: fn() -> Vec<Value>,
    /// Also for a value that is not among those offered.
    pub text: fn(&Value) -> String,
}

const fn on_or_off(name: &'static str, label: &'static str) -> MainSetting {
    MainSetting {
        name,
        label,
        control: Control::Switch,
    }
}

const fn instructions(name: &'static str, label: &'static str) -> MainSetting {
    MainSetting {
        name,
        label,
        control: Control::Instructions,
    }
}

const fn choice(
    name: &'static str,
    label: &'static str,
    values: fn() -> Vec<Value>,
    text: fn(&Value) -> String,
) -> MainSetting {
    MainSetting {
        name,
        label,
        control: Control::Choice(Choice { values, text }),
    }
}

pub const SECTIONS: [(&str, &[MainSetting]); 6] = [
    (
        "Context",
        &[
            choice(
                "compaction",
                "Compaction",
                || words(&["runtime", "harness", "off"]),
                |value| match value.as_str() {
                    Some("harness") => "The harness's own".to_owned(),
                    _ => word(value),
                },
            ),
            choice(
                "compact_at",
                "Compact when context reaches",
                || numbers(&[5000, 6000, 7000, 8000, 9000]),
                |value| percent(number(value)),
            ),
            on_or_off("compact_when_idle", "Compact chats left idle"),
            instructions("compaction_instructions", "Compaction instructions"),
            choice(
                "longest_output_characters",
                "Longest command output kept",
                || numbers(&[10_000, 30_000, 50_000, 100_000]),
                |value| format!("{} characters", with_commas(number(value))),
            ),
        ],
    ),
    (
        "Model",
        &[
            choice("effort", "Reasoning effort", efforts, word),
            choice(
                "highest_effort",
                "Highest reasoning effort allowed",
                highest_efforts,
                highest_effort,
            ),
            on_or_off("show_reasoning", "Show reasoning"),
            on_or_off("fast_mode", "Fast mode"),
            choice("reply_language", "Reply language", languages, language),
        ],
    ),
    (
        "Tools",
        &[
            on_or_off("file_tools", "Its own file tools"),
            on_or_off("command_tool", "Its own command tool"),
            choice(
                "longest_command_seconds",
                "Longest a command may run",
                || numbers(&[120, 300, 600, 1800, 3600]),
                |value| duration(number(value)),
            ),
            on_or_off("background_commands", "Background commands"),
            on_or_off("web_search", "Web search"),
            on_or_off("web_fetch", "Web fetch"),
            on_or_off("subagents", "Subagents"),
            choice(
                "most_subagents",
                "Most subagents at once",
                || numbers(&[1, 2, 4, 8, 16]),
                |value| number(value).to_string(),
            ),
            on_or_off("questions", "Asking you questions"),
        ],
    ),
    (
        "Instructions and extensions",
        &[
            instructions("extra_instructions", "Extra instructions"),
            on_or_off(
                "folder_instructions",
                "Read instruction files in the folder",
            ),
            on_or_off("folder_settings", "Use harness settings in the folder"),
            on_or_off("memory", "Its own memory"),
            on_or_off("skills", "Skills"),
            on_or_off("plugins", "Plugins"),
            on_or_off("hooks", "Hooks"),
        ],
    ),
    (
        "Commits",
        &[on_or_off(
            "credit_in_commits",
            "Credit the agent in commits",
        )],
    ),
    (
        "Updates and data",
        &[
            choice("updates", "Updates", || words(&["automatic", "off"]), word),
            on_or_off("send_usage_data", "Send usage data to its maker"),
            choice(
                "delete_files_after_days",
                "Delete its own chat files after",
                || numbers(&[1, 7, 30, 90]),
                |value| counted(number(value), "day"),
            ),
        ],
    ),
];

fn efforts() -> Vec<Value> {
    words(&EFFORTS)
}

fn highest_effort(value: &Value) -> String {
    match value {
        Value::Null => "No maximum".to_owned(),
        _ => word(value),
    }
}

fn highest_efforts() -> Vec<Value> {
    [Value::Null].into_iter().chain(efforts()).collect()
}

/// Unset, the agent follows the person.
fn language(value: &Value) -> String {
    match value {
        Value::Null => "Same as yours".to_owned(),
        _ => word(value),
    }
}

fn languages() -> Vec<Value> {
    let languages = words(&[
        "English",
        "Chinese",
        "Dutch",
        "French",
        "German",
        "Italian",
        "Japanese",
        "Korean",
        "Polish",
        "Portuguese",
        "Spanish",
    ]);
    [Value::Null].into_iter().chain(languages).collect()
}

fn words(words: &[&str]) -> Vec<Value> {
    words.iter().map(|word| (*word).into()).collect()
}

fn numbers(numbers: &[u32]) -> Vec<Value> {
    numbers.iter().map(|number| (*number).into()).collect()
}

fn number(value: &Value) -> u32 {
    let number = value.as_u64().unwrap_or_default();
    u32::try_from(number).unwrap_or(u32::MAX)
}

fn word(value: &Value) -> String {
    let word = value.as_str().unwrap_or_default();
    if word == "xhigh" {
        return "Extra high".to_owned();
    }

    let mut letters = word.chars();
    let first = letters.next().map(|letter| letter.to_uppercase());
    first.into_iter().flatten().chain(letters).collect()
}

/// From hundredths of a percent.
pub fn percent(hundredths: u32) -> String {
    match hundredths % 100 {
        0 => format!("{}%", hundredths / 100),
        part => format!("{}.{part:02}%", hundredths / 100),
    }
}

fn counted(count: u32, unit: &str) -> String {
    let many = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{many}")
}

fn duration(seconds: u32) -> String {
    match seconds {
        _ if seconds > 0 && seconds.is_multiple_of(3600) => counted(seconds / 3600, "hour"),
        _ if seconds > 0 && seconds.is_multiple_of(60) => counted(seconds / 60, "minute"),
        _ => counted(seconds, "second"),
    }
}

fn with_commas(number: u32) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (place, digit) in digits.chars().enumerate() {
        if place > 0 && (digits.len() - place).is_multiple_of(3) {
            text.push(',');
        }

        text.push(digit);
    }

    text
}

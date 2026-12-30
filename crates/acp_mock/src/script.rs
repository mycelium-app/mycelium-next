use serde::Deserialize;

/// What the agent does, one list of steps for each prompt of a session.
///
/// A resumed session carries on with the turn after its last accepted prompt.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Script {
    pub turns: Vec<Vec<Step>>,
    /// Refuse to resume any session, as an agent does that lost its files.
    pub forgets_sessions: bool,
    /// What the agent says at the end of each turn that it used.
    pub tokens: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    /// Stream text word by word, waiting `pause_ms` after each.
    Say {
        text: String,
        #[serde(default)]
        pause_ms: u64,
    },
    /// Ask for permission, wait for the answer, and say which option was chosen.
    Ask { title: String },
    /// Ask the person for a text, wait for it, and say what it was.
    Question { message: String },
    /// Report a tool call. Without `finishes`, its result never comes.
    UseTool {
        title: String,
        #[serde(default)]
        finishes: bool,
    },
    /// Say nothing more until the turn is cancelled. With `ignore_cancel`, never stop.
    Hang {
        #[serde(default)]
        ignore_cancel: bool,
    },
    /// End the turn because the account has no usage left.
    UsageLimit,
    /// End the process.
    Crash { code: i32 },
}

use std::collections::BTreeMap;

use agent_client_protocol::v2::schema::{
    SessionConfigKind, SessionConfigOption, SetSessionConfigOptionResponse,
};
use runtime_protocol::{
    id::{PromptId, SessionId},
    log::{AcpMessage, AcpSide, Entry, Event, MoveReason, TurnOutcome},
    raw::RawJson,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    conversation::{OPEN, OPTION},
    redact::without_secrets,
    spec::ChangedOption,
    wire::Envelope,
};

const LONGEST: usize = 40_000;
const LONGEST_REASON: usize = 200;
const AGENT: &str = "You";
const TOOL: &str = "You used a tool";
const IMAGE: &str = "[An image]";
pub(crate) const LEFT_OUT_IMAGE: &str = "[An image that you cannot see]";
const INTRODUCTION: &str = "This chat continues from an earlier session that is not available \
any more. This is a summary of it, for you to carry on from. Older parts may be left out.";
pub(crate) const SUMMARY_REQUEST: &str = "Another agent takes over this chat now. It sees \
nothing of what was said or done so far, only what you write here. Write a summary it can carry \
on from: what the person asked for, in their own words where the wording matters; what was \
decided and why; what is done, and which files changed; what was tried and did not work; what \
is in progress, and the next step. Preserve target names, field order, exact values and \
corrections. Distinguish instructions from observations. Do not infer paths, requirements or \
results from your surroundings. Commands that still run in the background stop now: say how \
to start them again. Leave out passwords and keys. Do not use any tools and do \
not carry on with the work. Answer with the summary only.";

/// What came of a request for a summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// What it was asked for.
    pub reason: MoveReason,
    pub text: Result<String, NoSummary>,
}

/// Why the agent wrote no summary, for a person to read after "because".
#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoSummary {
    #[error("the summary request timed out or was stopped")]
    Stopped,
    #[error("the agent ended before it had written a summary")]
    AgentEnded,
    #[error("the agent answered without a summary")]
    NothingWritten,
    #[error("the agent stopped in the middle of its summary: {0}")]
    CutShort(String),
    #[error("the account has no usage left for a summary")]
    OutOfUsage,
    /// The session can take no other prompt either.
    #[error("the chat is too long for its model")]
    ContextFull,
    #[error("the agent reported an error: {0}")]
    Failed(String),
}

impl NoSummary {
    pub(crate) fn after(outcome: TurnOutcome) -> Self {
        match outcome {
            TurnOutcome::Finished => Self::NothingWritten,
            TurnOutcome::Stopped => Self::Stopped,
            TurnOutcome::CutShort { reason } => Self::CutShort(in_brief(&reason)),
            TurnOutcome::OutOfUsage { .. } => Self::OutOfUsage,
            TurnOutcome::Failed { message } if means_context_full(&message) => Self::ContextFull,
            TurnOutcome::Failed { message } => Self::Failed(in_brief(&message)),
        }
    }
}

/// What an agent said about a failure, on one line and without what could be a secret.
fn in_brief(said: &str) -> String {
    let line = without_secrets(said.trim())
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    let line: String = line
        .chars()
        .filter(|it| !it.is_control())
        .take(LONGEST_REASON)
        .collect();
    line.trim_end_matches(['.', ' ']).to_owned()
}

/// No agent has a code for this error, so its words have to do.
pub(crate) fn means_context_full(error: &str) -> bool {
    const PHRASES: [&str; 6] = [
        "prompt is too long",
        "input is too long",
        "context window",
        "context length",
        "context_length",
        "maximum context",
    ];
    let error = error.to_lowercase();
    PHRASES.iter().any(|phrase| error.contains(phrase))
}

/// The first thing that a session which begins with this summary is told.
pub fn introduced(summary: &str) -> String {
    format!("{INTRODUCTION}\n\n{summary}")
}

/// What an agent that takes over a chat needs to know about it: a shortened
/// transcript of the log.
pub fn summary(entries: &[Entry]) -> String {
    Transcript::of(entries).write()
}

/// What the agent wrote in answer to [`SUMMARY_REQUEST`], for the agent that takes over.
pub(crate) fn written_summary(said: Vec<AcpMessage>) -> Option<String> {
    let mut transcript = Transcript::default();
    for message in said {
        transcript.add(message.into());
    }

    let parts = transcript.parts.into_iter();
    let texts = parts.filter(|part| part.speaker == AGENT && !part.text.trim().is_empty());
    let texts: Vec<_> = texts.map(|part| part.text).collect();
    let text: String = texts.join("\n\n").chars().take(LONGEST).collect();
    (!text.is_empty()).then_some(text)
}

/// The options that a person changed with [`Agent::set_option`], with the values
/// they had when the agent was last ready: the agent may have changed them since.
/// The one a person changed last comes last.
///
/// [`Agent::set_option`]: crate::agent::Agent::set_option
pub fn changed_options(entries: &[Entry]) -> Vec<ChangedOption> {
    let mut ready_session = None;
    let mut asked = None;
    let mut changed: Vec<ChangedOption> = Vec::new();
    for entry in entries {
        let message = match entry.read() {
            Ok(Some(Event::AcpMessage(message))) => message,
            Ok(Some(Event::SessionReady(ready))) => {
                ready_session = Some(ready.session);
                continue;
            }
            Ok(Some(Event::AgentExited(_))) => {
                ready_session = None;
                continue;
            }
            _ => continue,
        };
        let Ok(envelope) = message.message.read::<Envelope>() else {
            continue;
        };
        let id = envelope.id.as_ref().and_then(|id| id.read::<String>().ok());
        let is_from_agent = message.from == AcpSide::Agent;
        match id.as_deref() {
            Some(OPTION) if !is_from_agent => asked = envelope.params::<OptionChange>(),
            Some(OPTION) => {
                let answer = envelope.result::<SetSessionConfigOptionResponse>();
                if let (Some(new), Some(answer)) = (asked.take(), answer) {
                    changed.retain(|old| old.option != new.config_id);
                    changed.push(ChangedOption {
                        option: new.config_id,
                        value: new.value,
                    });
                    take_reported(&mut changed, &answer.config_options);
                }
            }
            Some(OPEN) => ready_session = None,
            None if is_from_agent && ready_session.is_some() => {
                let update = envelope.params::<OptionUpdate>();
                if let Some(update) =
                    update.filter(|it| ready_session.as_ref() == Some(&it.session_id))
                {
                    take_reported(&mut changed, &update.update.config_options);
                }
            }
            _ => {}
        }
    }

    changed
}

fn take_reported(changed: &mut [ChangedOption], reported: &[SessionConfigOption]) {
    for option in reported {
        let current = match &option.kind {
            SessionConfigKind::Select(select) => RawJson::of(&select.current_value),
            SessionConfigKind::Boolean(switch) => RawJson::of(&switch.current_value),
            _ => continue,
        };
        let old = changed
            .iter_mut()
            .find(|old| *old.option == *option.config_id.0);
        if let (Some(old), Ok(current)) = (old, current) {
            old.value = current;
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionChange {
    config_id: String,
    value: RawJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionUpdate {
    session_id: SessionId,
    update: ReportedOptions,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportedOptions {
    config_options: Vec<SessionConfigOption>,
}

/// The titles of the tool calls that these entries report.
pub(crate) fn tool_titles(entries: &[Entry]) -> Vec<String> {
    let tools = Transcript::of(entries).parts.into_iter();
    tools
        .filter(|part| part.speaker == TOOL)
        .map(|part| part.text)
        .collect()
}

#[derive(Default)]
struct Transcript {
    queued: BTreeMap<PromptId, String>,
    parts: Vec<Part>,
}

struct Part {
    id: String,
    speaker: &'static str,
    text: String,
}

#[derive(Deserialize)]
struct Notification {
    params: Option<Params>,
}

#[derive(Deserialize)]
struct Params {
    update: Option<Update>,
}

#[derive(Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
enum Update {
    #[serde(rename_all = "camelCase")]
    AgentMessageChunk { message_id: String, content: Block },
    #[serde(rename_all = "camelCase")]
    AgentMessage {
        message_id: String,
        content: Option<Vec<Block>>,
    },
    #[serde(rename = "tool_call_update", rename_all = "camelCase")]
    ToolCall {
        tool_call_id: String,
        title: Option<String>,
    },
    #[serde(other)]
    Else,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

impl Block {
    fn is_image(&self) -> bool {
        self.kind.as_deref() == Some("image")
    }
}

/// Whether an ACP content block is an image.
pub(crate) fn is_image(block: &RawJson) -> bool {
    block.read::<Block>().is_ok_and(|block| block.is_image())
}

pub(crate) fn is_left_out_image(block: &RawJson) -> bool {
    let block = block.read::<Block>();
    block.is_ok_and(|block| block.text.as_deref() == Some(LEFT_OUT_IMAGE))
}

impl Transcript {
    fn of(entries: &[Entry]) -> Self {
        let mut transcript = Self::default();
        for entry in entries {
            if let Ok(Some(event)) = entry.read() {
                transcript.add(event);
            }
        }

        transcript
    }

    fn add(&mut self, event: Event) {
        match event {
            Event::PromptQueued(queued) => {
                self.queued.insert(queued.prompt, text_of(&queued.content));
            }
            Event::PromptAccepted(accepted) => {
                if let Some(text) = self.queued.remove(&accepted.prompt) {
                    self.set(accepted.prompt.to_string(), "Person", text);
                }
            }
            Event::AcpMessage(message) if message.from == AcpSide::Agent => {
                let notification = message.message.read::<Notification>().ok();
                let update = notification
                    .and_then(|it| it.params)
                    .and_then(|it| it.update);
                if let Some(update) = update {
                    self.add_update(update);
                }
            }
            _ => {}
        }
    }

    fn add_update(&mut self, update: Update) {
        match update {
            Update::AgentMessageChunk {
                message_id,
                content,
            } => {
                let text = content.text.unwrap_or_default();
                match self
                    .parts
                    .iter_mut()
                    .rev()
                    .find(|part| part.id == message_id)
                {
                    Some(part) => part.text.push_str(&text),
                    None => self.set(message_id, AGENT, text),
                }
            }
            Update::AgentMessage {
                message_id,
                content: Some(content),
            } => {
                let text = content.into_iter().filter_map(|block| block.text).collect();
                self.set(message_id, AGENT, text);
            }
            Update::ToolCall {
                tool_call_id,
                title: Some(title),
            } => self.set(tool_call_id, TOOL, title),
            _ => {}
        }
    }

    fn set(&mut self, id: String, speaker: &'static str, text: String) {
        match self.parts.iter_mut().rev().find(|part| part.id == id) {
            Some(part) => part.text = text,
            None => self.parts.push(Part { id, speaker, text }),
        }
    }

    /// The newest parts that fit, in order.
    fn write(&self) -> String {
        let mut left = LONGEST;
        let mut kept = Vec::new();
        for part in self.parts.iter().rev().filter(|part| !part.text.is_empty()) {
            let line = format!("{}: {}", part.speaker, part.text);
            let length = line.chars().count();
            if length > left {
                let end: String = line.chars().skip(length - left).collect();
                kept.push(format!("… {end}"));
                break;
            }

            left -= length;
            kept.push(line);
        }

        kept.reverse();
        kept.join("\n\n")
    }
}

fn text_of(content: &RawJson) -> String {
    let blocks: Vec<Block> = content.read().unwrap_or_default();
    let texts = blocks.into_iter().filter_map(|block| {
        let is_image = block.is_image();
        block.text.or(is_image.then(|| IMAGE.to_owned()))
    });
    texts.collect::<Vec<_>>().join("\n")
}

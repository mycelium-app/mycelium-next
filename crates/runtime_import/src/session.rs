use std::{collections::BTreeSet, mem};

use runtime_protocol::{
    id::{GroupId, HarnessId, SessionId, Tag, Timestamp},
    log::TurnOutcome,
};
use serde_json::Value;
use uuid::Uuid;

use crate::{
    error::Error,
    read::{ImportedChat, Writer},
};

/// Never changes, or a chat that was imported before would be imported again.
const SESSIONS: Uuid = Uuid::from_u128(0x6d1c_5f0e_9a3b_4c27_8e41_2b70_d5a9_13f6);

/// A session that an agent keeps on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub harness: HarnessId,
    pub id: SessionId,
    /// Where the chat goes. An agent knows no groups.
    pub group: Option<GroupId>,
    pub folder: String,
    pub title: String,
    /// The agents do not say when each message was sent, so all entries get this time.
    pub updated_at: Timestamp,
}

/// Reads a session from all of its updates in ACP version 2, in order. The same input
/// always gives the same entries.
pub fn read_session(
    session: &Session,
    updates: Vec<Value>,
    tags: BTreeSet<Tag>,
) -> Result<ImportedChat, Error> {
    let name = format!("{}/{}", session.harness.as_str(), session.id.as_str());
    let chat = Uuid::new_v5(&SESSIONS, name.as_bytes());
    let mut writer = Writer::new(chat, session.updated_at);
    writer.begin(session.group, &session.folder, tags)?;
    let mut prompt = Prompt::default();
    for (place, update) in (1..).zip(updates) {
        let kind = update["sessionUpdate"].as_str().unwrap_or("acp_update");
        match kind {
            "user_message" | "user_message_chunk" => {
                if !prompt.has(&update) {
                    prompt.write(&mut writer)?;
                    prompt = Prompt::new(place, &update);
                }

                prompt.add(update);
            }
            "agent_message"
            | "agent_message_chunk"
            | "agent_thought"
            | "agent_thought_chunk"
            | "tool_call_update"
            | "tool_call_content_chunk"
            | "plan_update" => {
                prompt.write(&mut writer)?;
                writer.write_update(&update)?;
            }
            "available_commands_update"
            | "config_option_update"
            | "current_mode_update"
            | "cursor_update"
            | "replay_complete"
            | "session_info_update"
            | "state_update"
            | "usage_update" => {}
            kind => writer.leave_out(kind, 1),
        }
    }

    prompt.write(&mut writer)?;
    if writer.is_in_turn() {
        writer.end_turn(TurnOutcome::Finished)?;
    }

    writer.sum_up(&session.title)?;
    writer.finish(session.group)
}

/// What a person said at once, which comes in several updates.
#[derive(Default)]
struct Prompt {
    place: u64,
    message: Value,
    content: Vec<Value>,
}

impl Prompt {
    fn new(place: u64, update: &Value) -> Self {
        Self {
            place,
            message: update["messageId"].clone(),
            content: Vec::new(),
        }
    }

    /// An agent that gives its messages no ID sends the parts of one in a row.
    fn has(&self, update: &Value) -> bool {
        self.place > 0 && self.message == update["messageId"]
    }

    /// A whole message replaces its parts.
    fn add(&mut self, mut update: Value) {
        match update["content"].take() {
            Value::Array(content) => self.content = content,
            Value::Null => {}
            part => self.content.push(part),
        }
    }

    /// Begins a turn, unless there is nothing to write.
    fn write(&mut self, writer: &mut Writer) -> Result<(), Error> {
        let prompt = mem::take(self);
        if prompt.content.is_empty() {
            return Ok(());
        }

        if writer.is_in_turn() {
            writer.end_turn(TurnOutcome::Finished)?;
        }

        writer.write_prompt(prompt.place, &prompt.content)
    }
}

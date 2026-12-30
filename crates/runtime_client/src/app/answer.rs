//! What an agent answered, from the messages in its chat's log.

use std::collections::HashMap;

use agent_client_protocol::{
    schema::MaybeUndefined,
    v2::schema::{ContentBlock, SessionUpdate, UpdateSessionNotification},
};
use runtime_protocol::log::{AcpMessage, AcpSide};
use serde::Deserialize;
use serde_json::value::RawValue;

/// The last message of an agent. Give it the messages of a chat in order.
#[derive(Clone, Debug, Default)]
pub struct LastAnswer {
    messages: HashMap<String, String>,
    last: Option<String>,
}

impl LastAnswer {
    /// Leaves out what is not a message of the agent to the person.
    pub fn hear(&mut self, message: &AcpMessage) {
        if message.from != AcpSide::Agent {
            return;
        }

        match update_in(message) {
            Some(SessionUpdate::AgentMessageChunk(chunk)) => {
                let id = chunk.message_id.to_string();
                let text = self.messages.entry(id.clone()).or_default();
                text.push_str(text_of(&chunk.content));
                self.last = Some(id);
            }
            Some(SessionUpdate::AgentMessage(message)) => {
                let MaybeUndefined::Value(blocks) = message.content else {
                    return;
                };

                let id = message.message_id.to_string();
                let text = blocks.iter().map(text_of).collect();
                self.messages.insert(id.clone(), text);
                self.last = Some(id);
            }
            _ => {}
        }
    }

    /// Empty if there is none yet.
    pub fn text(&self) -> &str {
        let last = self.last.as_ref();
        last.and_then(|id| self.messages.get(id))
            .map_or("", String::as_str)
    }

    /// Forgets all messages but the last. Without it, every message of the chat is kept.
    pub fn end_turn(&mut self) {
        let last = self.last.as_ref();
        self.messages.retain(|id, _| Some(id) == last);
    }
}

#[derive(Deserialize)]
struct Envelope<'a> {
    method: Option<&'a str>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
}

fn update_in(message: &AcpMessage) -> Option<SessionUpdate> {
    let envelope: Envelope<'_> = serde_json::from_str(message.message.as_str()).ok()?;
    let params = envelope
        .params
        .filter(|_| envelope.method == Some("session/update"))?;
    let notification: UpdateSessionNotification = serde_json::from_str(params.get()).ok()?;
    Some(notification.update)
}

fn text_of(block: &ContentBlock) -> &str {
    match block {
        ContentBlock::Text(block) => &block.text,
        _ => "",
    }
}

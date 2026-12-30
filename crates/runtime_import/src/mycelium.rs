use std::collections::BTreeSet;

use jiff::Timestamp;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

/// A chat as Mycelium's API describes it, which leaves out `group_id` if the chat has no
/// group. A row of its database never has the group, so it must not be read as one.
#[derive(Clone, Debug, Deserialize)]
pub struct Conversation {
    pub(crate) id: Uuid,
    pub(crate) group_id: Option<Uuid>,
    pub(crate) cwd: String,
    pub(crate) title: String,
    pub(crate) status: String,
    #[serde(default)]
    pub(crate) agent_active: bool,
    pub(crate) created_at: Timestamp,
    pub(crate) archived_at: Option<Timestamp>,
    /// How many messages still wait to be sent to the agent. An older Mycelium does not say.
    pub(crate) queued_messages: Option<usize>,
}

impl Conversation {
    pub(crate) fn is_working(&self) -> bool {
        self.agent_active || matches!(self.status.as_str(), "working" | "input")
    }
}

/// One event of a chat, as Mycelium's API lists them.
#[derive(Clone, Debug, Deserialize)]
pub struct Event {
    pub(crate) conversation_id: Uuid,
    pub(crate) seq: u64,
    pub(crate) kind: String,
    pub(crate) payload: Value,
    pub(crate) created_at: Option<Timestamp>,
}

#[derive(Deserialize)]
pub(crate) struct UserMessage {
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

#[derive(Deserialize)]
pub(crate) struct Attachment {
    pub sha256: String,
    pub name: String,
    pub media_type: String,
    pub size: u64,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.media_type.starts_with("image/")
    }
}

#[derive(Deserialize)]
pub(crate) struct AcpUpdate {
    pub update: Value,
}

#[derive(Deserialize)]
pub(crate) struct TurnEnd {
    pub stop_reason: String,
}

#[derive(Deserialize)]
pub(crate) struct Failure {
    pub message: String,
}

/// The SHA-256 of each image that a person sent in these events, by which Mycelium
/// serves it.
pub fn images(events: &[Event]) -> BTreeSet<String> {
    events
        .iter()
        .filter(|event| event.kind == "user_message")
        .filter_map(|event| UserMessage::deserialize(&event.payload).ok())
        .flat_map(|message| message.attachments)
        .filter(Attachment::is_image)
        .map(|image| image.sha256)
        .collect()
}

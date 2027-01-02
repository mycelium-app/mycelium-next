use std::fmt;

use runtime_protocol::{log::AcpSide, raw::RawJson};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Map, Value, value::RawValue};

const LONGEST_TITLE_FROM_A_PROMPT: usize = 80;

/// The only things a chat's state needs from an ACP message.
#[derive(Debug, PartialEq)]
pub enum AcpFact {
    Asked {
        request: Value,
    },
    StoppedAsking {
        request: Value,
    },
    ClientAnswered {
        request: Value,
    },
    Titled {
        title: Option<String>,
    },
    ToolCall {
        tool_call: String,
        status: ToolCallStatus,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum ToolCallStatus {
    Unfinished,
    Finished,
    #[default]
    NotSaid,
}

#[derive(Deserialize)]
struct Message<'a> {
    id: Option<Value>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelRequest {
    request_id: Value,
}

#[derive(Deserialize)]
struct SessionUpdate<'a> {
    #[serde(borrow)]
    update: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateKind {
    session_update: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ToolCallUpdate {
    tool_call_id: String,
    status: Option<String>,
}

pub fn fact(from: AcpSide, message: &RawJson) -> Option<AcpFact> {
    let message: Message = serde_json::from_str(message.as_str()).ok()?;
    match (from, message.method.as_deref(), message.id) {
        (AcpSide::Agent, Some("session/request_permission"), Some(_)) => None,
        (AcpSide::Agent | AcpSide::Runtime, Some(_), Some(request)) => {
            Some(AcpFact::Asked { request })
        }
        (AcpSide::Agent | AcpSide::Runtime, Some("$/cancel_request"), None) => {
            let cancelled: CancelRequest = serde_json::from_str(message.params?.get()).ok()?;
            Some(AcpFact::StoppedAsking {
                request: cancelled.request_id,
            })
        }
        (AcpSide::Agent, Some("session/update"), None) => update_fact(message.params?),
        (AcpSide::Client, None, Some(request)) => Some(AcpFact::ClientAnswered { request }),
        _ => None,
    }
}

fn update_fact(params: &RawValue) -> Option<AcpFact> {
    let update = serde_json::from_str::<SessionUpdate>(params.get())
        .ok()?
        .update
        .get();
    let kind: UpdateKind = serde_json::from_str(update).ok()?;
    match kind.session_update.as_str() {
        "tool_call" | "tool_call_update" => tool_call_fact(update),
        "session_info_update" => title_fact(update),
        _ => None,
    }
}

fn title_fact(update: &str) -> Option<AcpFact> {
    let update: Map<String, Value> = serde_json::from_str(update).ok()?;
    let title = match update.get("title")? {
        Value::String(title) if !title.trim().is_empty() => Some(title.trim().to_owned()),
        _ => None,
    };
    Some(AcpFact::Titled { title })
}

fn tool_call_fact(update: &str) -> Option<AcpFact> {
    let update: ToolCallUpdate = serde_json::from_str(update).ok()?;
    let status = update.status.as_deref();
    let status = status.map_or(ToolCallStatus::NotSaid, status_of);
    Some(AcpFact::ToolCall {
        tool_call: update.tool_call_id,
        status,
    })
}

/// What an ACP message adds to, which earlier messages began.
#[derive(Debug, PartialEq)]
pub enum Mention {
    Asked {
        request: Value,
    },
    Settled {
        request: Value,
    },
    /// Text of the agent, or what takes the place of all of it.
    Text {
        message: TextId,
        replaces: bool,
    },
    /// A tool call gets these fields, each in place of what it had.
    Tool {
        tool_call: String,
        fields: Vec<String>,
        status: ToolCallStatus,
    },
    ToolContent {
        tool_call: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextId {
    pub is_thought: bool,
    pub message: String,
}

#[derive(Deserialize)]
struct LoggedMessage {
    from: AcpSide,
    message: MentioningMessage,
}

#[derive(Deserialize)]
struct MentioningMessage {
    id: Option<Value>,
    method: Option<String>,
    params: Option<MentioningParams>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MentioningParams {
    request_id: Option<Value>,
    update: Option<MentioningUpdate>,
}

#[derive(Default)]
struct MentioningUpdate {
    kind: String,
    message: Option<String>,
    tool_call: Option<String>,
    status: ToolCallStatus,
    fields: Vec<String>,
}

/// `data` is that of an `acp_message` entry. It is read once, because this is asked of every
/// message of an agent.
pub fn mention(data: &str) -> Option<Mention> {
    let LoggedMessage { from, message } = serde_json::from_str(data).ok()?;
    match (from, message.method.as_deref(), message.id) {
        (AcpSide::Agent, Some("session/update"), None) => update_mention(message.params?.update?),
        (AcpSide::Agent, Some("session/request_permission"), Some(_)) => None,
        (AcpSide::Agent | AcpSide::Runtime, Some(_), Some(request)) => {
            Some(Mention::Asked { request })
        }
        (AcpSide::Agent | AcpSide::Runtime, Some("$/cancel_request"), None) => {
            let request = message.params?.request_id?;
            Some(Mention::Settled { request })
        }
        (AcpSide::Client, None, Some(request)) => Some(Mention::Settled { request }),
        _ => None,
    }
}

fn update_mention(update: MentioningUpdate) -> Option<Mention> {
    let is_thought = update.kind.starts_with("agent_thought");
    match update.kind.as_str() {
        "agent_message_chunk" | "agent_thought_chunk" => Some(Mention::Text {
            message: TextId {
                is_thought,
                message: update.message?,
            },
            replaces: false,
        }),
        "agent_message" | "agent_thought" if update.fields.iter().any(|it| it == "content") => {
            Some(Mention::Text {
                message: TextId {
                    is_thought,
                    message: update.message?,
                },
                replaces: true,
            })
        }
        "tool_call_content_chunk" => Some(Mention::ToolContent {
            tool_call: update.tool_call?,
        }),
        "tool_call" | "tool_call_update" => Some(Mention::Tool {
            tool_call: update.tool_call?,
            fields: update.fields,
            status: update.status,
        }),
        _ => None,
    }
}

impl<'de> Deserialize<'de> for MentioningUpdate {
    fn deserialize<D: Deserializer<'de>>(update: D) -> Result<Self, D::Error> {
        struct Fields;

        impl<'de> Visitor<'de> for Fields {
            type Value = MentioningUpdate;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an update of a session")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut update = MentioningUpdate::default();
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "sessionUpdate" => update.kind = map.next_value()?,
                        "messageId" => update.message = map.next_value()?,
                        "toolCallId" => update.tool_call = map.next_value()?,
                        "status" => {
                            let status: Option<String> = map.next_value()?;
                            let status = status.as_deref();
                            update.status = status.map_or(ToolCallStatus::Unfinished, status_of);
                            update.fields.push(field);
                        }
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                            update.fields.push(field);
                        }
                    }
                }

                Ok(update)
            }
        }

        update.deserialize_map(Fields)
    }
}

fn status_of(status: &str) -> ToolCallStatus {
    match status {
        "completed" | "failed" | "cancelled" => ToolCallStatus::Finished,
        _ => ToolCallStatus::Unfinished,
    }
}

/// The start of the prompt's text on one line, or `None` if it has no text.
pub fn title_from_prompt(content: &RawJson) -> Option<String> {
    let blocks: Vec<Value> = content.read().ok()?;
    let text = blocks.iter().find_map(|block| {
        let text = block["text"].as_str().filter(|_| block["type"] == "text")?;
        (!text.trim().is_empty()).then_some(text)
    })?;
    let mut title = String::new();
    for word in text.split_whitespace() {
        let length = title.chars().count() + word.chars().count();
        if !title.is_empty() && length >= LONGEST_TITLE_FROM_A_PROMPT {
            break;
        }

        if !title.is_empty() {
            title.push(' ');
        }

        title.push_str(word);
    }

    Some(title.chars().take(LONGEST_TITLE_FROM_A_PROMPT).collect())
}

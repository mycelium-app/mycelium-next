use runtime_protocol::{log::AcpSide, raw::RawJson};
use serde::Deserialize;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ToolCallStatus {
    Unfinished,
    Finished,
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
    let status = match update.status.as_deref() {
        Some("completed" | "failed" | "cancelled") => ToolCallStatus::Finished,
        Some(_) => ToolCallStatus::Unfinished,
        None => ToolCallStatus::NotSaid,
    };
    Some(AcpFact::ToolCall {
        tool_call: update.tool_call_id,
        status,
    })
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

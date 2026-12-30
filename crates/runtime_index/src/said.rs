use runtime_protocol::raw::RawJson;
use serde::{Deserialize, Deserializer};

/// What an agent's message adds to the index.
#[derive(Debug, PartialEq)]
pub enum Said {
    More { message: String, text: String },
    Whole { message: String, text: String },
    Titled(Option<String>),
}

#[derive(Deserialize)]
struct Notification {
    params: Params,
}

#[derive(Deserialize)]
struct Params {
    update: Update,
}

#[derive(Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
enum Update {
    #[serde(rename_all = "camelCase")]
    AgentMessageChunk { message_id: String, content: Block },
    #[serde(rename_all = "camelCase")]
    AgentMessage {
        message_id: String,
        #[serde(default, deserialize_with = "given")]
        content: Option<Option<Vec<Block>>>,
    },
    #[serde(rename = "session_info_update")]
    SessionInfo {
        #[serde(default, deserialize_with = "given")]
        title: Option<Option<String>>,
    },
    #[serde(other)]
    Else,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
}

impl Block {
    fn into_text(self) -> Option<String> {
        self.text.filter(|_| self.kind == "text")
    }
}

/// Tells `null`, which clears a field, from a field that is left out.
fn given<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::deserialize(deserializer).map(Some)
}

/// `None` for everything that is not indexed.
pub fn said(message: &RawJson) -> Option<Said> {
    let Notification { params } = message.read().ok()?;
    match params.update {
        Update::AgentMessageChunk {
            message_id: message,
            content,
        } => Some(Said::More {
            message,
            text: content.into_text()?,
        }),
        Update::AgentMessage {
            message_id: message,
            content,
        } => Some(Said::Whole {
            message,
            text: text_of(content?.unwrap_or_default()),
        }),
        Update::SessionInfo { title } => {
            Some(Said::Titled(title?.filter(|it| !it.trim().is_empty())))
        }
        Update::Else => None,
    }
}

/// The text of a prompt, without its images and files.
pub fn text_of_prompt(content: &RawJson) -> String {
    content.read().map(text_of).unwrap_or_default()
}

fn text_of(blocks: Vec<Block>) -> String {
    let texts: Vec<_> = blocks.into_iter().filter_map(Block::into_text).collect();
    texts.join("\n")
}

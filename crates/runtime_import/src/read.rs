use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_harness::{stored::StoredUpdates, summary::summary};
use runtime_protocol::{
    id::{ChatId, GroupId, Position, PromptId, Tag, Term, Timestamp},
    import::{FILES, PICTURES, QUEUED_MESSAGES, TOOL_OUTPUTS, UNKNOWN_QUEUE},
    log::{
        AcpMessage, AcpSide, ArchiveChanged, ChatCreated, ChatFolder, Entry, Event, PromptAccepted,
        PromptQueued, SummaryWritten, TurnEnded, TurnOutcome,
    },
    raw::RawJson,
    settings::LimitChoices,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    error::Error,
    mycelium::{self, AcpUpdate, Attachment, Conversation, Failure, TurnEnd, UserMessage},
};

/// Mycelium cuts the output of these tools to one line, and does not say when it did.
const SHORTENED_TOOLS: [&str; 3] = ["read", "search", "fetch"];

/// A chat with the ID and the group it has here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedChat {
    pub chat: ChatId,
    /// `None` only if the chat had no group in Mycelium. A group that does not exist
    /// here is a reason to refuse the chat, not to leave the group out.
    pub group: Option<GroupId>,
    /// The complete log, all in the first term.
    pub entries: Vec<Entry>,
    /// How many of each kind are not in the log, or not whole.
    pub left_out: BTreeMap<String, usize>,
}

/// Reads a chat from all of its events, in order. The same input always gives the same
/// entries.
///
/// `images` holds the files that [`crate::images`] names. Where one is missing, the
/// message keeps a link with the name of the image.
pub fn read(
    conversation: &Conversation,
    events: &[mycelium::Event],
    images: &BTreeMap<String, Vec<u8>>,
    tags: BTreeSet<Tag>,
) -> Result<ImportedChat, Error> {
    if conversation.is_working() {
        return Err(Error::StillWorking);
    }

    check_complete(conversation.id, events)?;
    let group = conversation.group_id.map(id).transpose()?;
    let at = timestamp(conversation.created_at);
    let mut writer = Writer::new(conversation.id, at);
    writer.begin(group, &conversation.cwd, tags)?;
    let mut reader = Reader {
        writer,
        images,
        updates: StoredUpdates::default(),
        shortened: BTreeMap::new(),
    };
    for event in events {
        reader.add(event)?;
    }

    let shortened = reader.shortened.values().filter(|it| **it).count();
    let mut writer = reader.writer;
    writer.leave_out(TOOL_OUTPUTS, shortened);
    match conversation.queued_messages {
        Some(count) => writer.leave_out(QUEUED_MESSAGES, count),
        None => writer.leave_out(UNKNOWN_QUEUE, 1),
    }

    if writer.is_in_turn {
        writer.end_turn(TurnOutcome::Stopped)?;
    }

    writer.sum_up(&conversation.title)?;
    if let Some(archived_at) = conversation.archived_at {
        writer.at = writer.at.max(timestamp(archived_at));
        writer.write(ArchiveChanged { archived: true })?;
    }

    writer.finish(group)
}

fn check_complete(conversation: Uuid, events: &[mycelium::Event]) -> Result<(), Error> {
    for (expected, event) in (1..).zip(events) {
        if event.conversation_id != conversation {
            return Err(Error::OtherChat {
                expected: conversation,
                found: event.conversation_id,
            });
        }

        if event.seq != expected {
            return Err(Error::MissingEvent {
                expected,
                found: event.seq,
            });
        }
    }

    Ok(())
}

struct Reader<'a> {
    writer: Writer,
    images: &'a BTreeMap<String, Vec<u8>>,
    updates: StoredUpdates,
    /// The calls of tools whose output Mycelium shortens, and whether they had any.
    shortened: BTreeMap<String, bool>,
}

impl Reader<'_> {
    fn add(&mut self, event: &mycelium::Event) -> Result<(), Error> {
        if let Some(at) = event.created_at {
            self.writer.at = timestamp(at);
        }

        match event.kind.as_str() {
            "user_message" => self.add_prompt(event.seq, &payload(event)?),
            "acp_update" => {
                let AcpUpdate { update } = payload(event)?;
                self.add_update(event.seq, update)
            }
            "turn_end" => {
                let TurnEnd { stop_reason } = payload(event)?;
                self.add_turn_end(stop_reason)
            }
            "error" => {
                let Failure { message } = payload(event)?;
                self.end_turn(TurnOutcome::Failed { message })
            }
            kind => {
                self.writer.leave_out(kind, 1);
                Ok(())
            }
        }
    }

    fn add_prompt(&mut self, seq: u64, message: &UserMessage) -> Result<(), Error> {
        let is_missing = |it: &&Attachment| it.is_image() && !self.images.contains_key(&it.sha256);
        let missing = message.attachments.iter().filter(is_missing).count();
        self.writer.leave_out(PICTURES, missing);
        let files = message.attachments.iter().filter(|it| !it.is_image());
        self.writer.leave_out(FILES, files.count());

        let attached = message.attachments.iter().map(|it| self.attached(it));
        let text =
            (!message.text.is_empty()).then(|| json!({"type": "text", "text": message.text}));
        let content: Vec<Value> = attached.chain(text).collect();
        self.updates = StoredUpdates::default();
        self.writer.write_prompt(seq, &content)
    }

    fn attached(&self, file: &Attachment) -> Value {
        let image = self.images.get(&file.sha256).filter(|_| file.is_image());
        match image {
            Some(bytes) => json!({
                "type": "image",
                "mimeType": file.media_type,
                "data": STANDARD.encode(bytes),
            }),
            None => json!({
                "type": "resource_link",
                "name": file.name,
                "uri": format!("/api/v1/attachments/{}", file.sha256),
                "mimeType": file.media_type,
                "size": file.size,
            }),
        }
    }

    fn add_update(&mut self, seq: u64, update: Value) -> Result<(), Error> {
        let kind = update["sessionUpdate"].as_str().unwrap_or("acp_update");
        let is_kept = matches!(
            kind,
            "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        );
        if !is_kept {
            self.writer.leave_out(kind, 1);
            return Ok(());
        }

        let kind = kind.to_owned();
        self.note_shortened(&update);
        match self.updates.translate(seq, update) {
            Some(update) => self.writer.write_update(&update),
            None => {
                self.writer.leave_out(&kind, 1);
                Ok(())
            }
        }
    }

    fn note_shortened(&mut self, update: &Value) {
        let Some(call) = update["toolCallId"].as_str() else {
            return;
        };
        let is_shortened_tool = update["kind"]
            .as_str()
            .is_some_and(|kind| SHORTENED_TOOLS.contains(&kind));
        if update["sessionUpdate"] == "tool_call" && is_shortened_tool {
            self.shortened.insert(call.to_owned(), false);
        }

        let mut blocks = update["content"].as_array().into_iter().flatten();
        let has_text = blocks.any(|block| {
            let text = block.pointer("/content/text").and_then(Value::as_str);
            text.is_some_and(|text| !text.is_empty())
        });
        if has_text && let Some(had_text) = self.shortened.get_mut(call) {
            *had_text = true;
        }
    }

    fn add_turn_end(&mut self, stop_reason: String) -> Result<(), Error> {
        let outcome = match stop_reason.as_str() {
            "end_turn" => TurnOutcome::Finished,
            "cancelled" => TurnOutcome::Stopped,
            "error" if !self.writer.is_in_turn => return Ok(()),
            _ => TurnOutcome::CutShort {
                reason: stop_reason,
            },
        };
        self.end_turn(outcome)
    }

    fn end_turn(&mut self, outcome: TurnOutcome) -> Result<(), Error> {
        self.updates = StoredUpdates::default();
        self.writer.end_turn(outcome)
    }
}

/// Writes the log of a chat, all in its first term.
pub(crate) struct Writer {
    chat: Uuid,
    at: Timestamp,
    entries: Vec<Entry>,
    is_in_turn: bool,
    left_out: BTreeMap<String, usize>,
}

impl Writer {
    pub fn new(chat: Uuid, at: Timestamp) -> Self {
        Self {
            chat,
            at,
            entries: Vec::new(),
            is_in_turn: false,
            left_out: BTreeMap::new(),
        }
    }

    pub fn begin(
        &mut self,
        group: Option<GroupId>,
        cwd: &str,
        tags: BTreeSet<Tag>,
    ) -> Result<(), Error> {
        self.write(ChatCreated {
            group,
            folder: folder(cwd),
            tags,
            route: None,
            agent: None,
            limits: LimitChoices::default(),
        })
    }

    fn write(&mut self, event: impl Into<Event>) -> Result<(), Error> {
        let event = event.into();
        self.entries.push(Entry {
            position: Position(self.entries.len() as u64 + 1),
            term: Term::FIRST,
            at: self.at,
            kind: event.kind().to_owned(),
            data: event.data()?,
        });
        Ok(())
    }

    /// `place` is different for each prompt of the chat.
    pub fn write_prompt(&mut self, place: u64, content: &[Value]) -> Result<(), Error> {
        let prompt: PromptId = id(Uuid::from_u128(self.chat.as_u128() ^ u128::from(place)))?;
        self.is_in_turn = true;
        self.write(PromptQueued {
            prompt,
            content: RawJson::of(&content)?,
        })?;
        self.write(PromptAccepted {
            prompt,
            message_id: prompt.to_string(),
        })
    }

    pub fn write_update(&mut self, update: &Value) -> Result<(), Error> {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": self.chat, "update": update },
        });
        self.write(AcpMessage {
            from: AcpSide::Agent,
            message: RawJson::of(&message)?,
        })
    }

    pub fn is_in_turn(&self) -> bool {
        self.is_in_turn
    }

    pub fn end_turn(&mut self, outcome: TurnOutcome) -> Result<(), Error> {
        self.is_in_turn = false;
        self.write(TurnEnded {
            outcome,
            tokens: None,
        })
    }

    /// Writes the title, and what the next agent has to know.
    pub fn sum_up(&mut self, title: &str) -> Result<(), Error> {
        self.write_update(&json!({
            "sessionUpdate": "session_info_update",
            "title": title,
        }))?;
        let text = summary(&self.entries);
        if text.is_empty() {
            return Ok(());
        }

        self.write(SummaryWritten { text, reason: None })
    }

    pub fn leave_out(&mut self, kind: &str, count: usize) {
        if count > 0 {
            *self.left_out.entry(kind.to_owned()).or_default() += count;
        }
    }

    pub fn finish(self, group: Option<GroupId>) -> Result<ImportedChat, Error> {
        Ok(ImportedChat {
            chat: id(self.chat)?,
            group,
            entries: self.entries,
            left_out: self.left_out,
        })
    }
}

fn payload<T: DeserializeOwned>(event: &mycelium::Event) -> Result<T, Error> {
    T::deserialize(&event.payload).map_err(|cause| Error::UnreadableEvent {
        event: event.seq,
        cause,
    })
}

pub(crate) fn id<T: DeserializeOwned>(uuid: Uuid) -> serde_json::Result<T> {
    serde_json::from_value(json!(uuid))
}

fn folder(cwd: &str) -> ChatFolder {
    if Path::new(cwd).is_absolute() {
        ChatFolder::Chosen(cwd.to_owned())
    } else {
        ChatFolder::Throwaway
    }
}

fn timestamp(at: jiff::Timestamp) -> Timestamp {
    Timestamp(u64::try_from(at.as_millisecond()).unwrap_or_default())
}

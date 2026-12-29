use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_harness::{stored::StoredUpdates, summary::summary};
use runtime_protocol::{
    id::{ChatId, GroupId, Position, PromptId, Tag, Term, Timestamp},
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

/// A chat with the ID and the group it had in Mycelium.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedChat {
    pub chat: ChatId,
    /// `None` only if the chat had no group in Mycelium. A group that does not exist
    /// here is a reason to refuse the chat, not to leave the group out.
    pub group: Option<GroupId>,
    /// The complete log, all in the first term.
    pub entries: Vec<Entry>,
    /// How many events of each kind have no place in the log.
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
    let mut writer = Writer {
        conversation: conversation.id,
        images,
        at: timestamp(conversation.created_at),
        entries: Vec::new(),
        updates: StoredUpdates::default(),
        is_in_turn: false,
        left_out: BTreeMap::new(),
    };
    writer.write(ChatCreated {
        group,
        folder: folder(&conversation.cwd),
        tags,
        route: None,
        agent: None,
        limits: LimitChoices::default(),
    })?;
    for event in events {
        writer.add(event)?;
    }

    writer.finish(conversation)?;
    Ok(ImportedChat {
        chat: id(conversation.id)?,
        group,
        entries: writer.entries,
        left_out: writer.left_out,
    })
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

struct Writer<'a> {
    conversation: Uuid,
    images: &'a BTreeMap<String, Vec<u8>>,
    at: Timestamp,
    entries: Vec<Entry>,
    updates: StoredUpdates,
    is_in_turn: bool,
    left_out: BTreeMap<String, usize>,
}

impl Writer<'_> {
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

    fn add(&mut self, event: &mycelium::Event) -> Result<(), Error> {
        if let Some(at) = event.created_at {
            self.at = timestamp(at);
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
                self.leave_out(kind);
                Ok(())
            }
        }
    }

    fn add_prompt(&mut self, seq: u64, message: &UserMessage) -> Result<(), Error> {
        let prompt: PromptId = id(Uuid::from_u128(
            self.conversation.as_u128() ^ u128::from(seq),
        ))?;
        let attached = message.attachments.iter().map(|it| self.attached(it));
        let text =
            (!message.text.is_empty()).then(|| json!({"type": "text", "text": message.text}));
        let content: Vec<Value> = attached.chain(text).collect();
        self.updates = StoredUpdates::default();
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
            self.leave_out(kind);
            return Ok(());
        }

        let kind = kind.to_owned();
        match self.updates.translate(seq, update) {
            Some(update) => self.write_update(&update),
            None => {
                self.leave_out(&kind);
                Ok(())
            }
        }
    }

    fn write_update(&mut self, update: &Value) -> Result<(), Error> {
        let message = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": self.conversation, "update": update },
        });
        self.write(AcpMessage {
            from: AcpSide::Agent,
            message: RawJson::of(&message)?,
        })
    }

    fn add_turn_end(&mut self, stop_reason: String) -> Result<(), Error> {
        let outcome = match stop_reason.as_str() {
            "end_turn" => TurnOutcome::Finished,
            "cancelled" => TurnOutcome::Stopped,
            "error" if !self.is_in_turn => return Ok(()),
            _ => TurnOutcome::CutShort {
                reason: stop_reason,
            },
        };
        self.end_turn(outcome)
    }

    fn end_turn(&mut self, outcome: TurnOutcome) -> Result<(), Error> {
        self.updates = StoredUpdates::default();
        self.is_in_turn = false;
        self.write(TurnEnded {
            outcome,
            tokens: None,
        })
    }

    fn finish(&mut self, conversation: &Conversation) -> Result<(), Error> {
        if self.is_in_turn {
            self.end_turn(TurnOutcome::Stopped)?;
        }

        self.write_update(&json!({
            "sessionUpdate": "session_info_update",
            "title": conversation.title,
        }))?;
        let text = summary(&self.entries);
        if !text.is_empty() {
            self.write(SummaryWritten { text, reason: None })?;
        }

        if let Some(archived_at) = conversation.archived_at {
            self.at = self.at.max(timestamp(archived_at));
            self.write(ArchiveChanged { archived: true })?;
        }

        Ok(())
    }

    fn leave_out(&mut self, kind: &str) {
        *self.left_out.entry(kind.to_owned()).or_default() += 1;
    }
}

fn payload<T: DeserializeOwned>(event: &mycelium::Event) -> Result<T, Error> {
    T::deserialize(&event.payload).map_err(|cause| Error::UnreadableEvent {
        event: event.seq,
        cause,
    })
}

fn id<T: DeserializeOwned>(uuid: Uuid) -> serde_json::Result<T> {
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

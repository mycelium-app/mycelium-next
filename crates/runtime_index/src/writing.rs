use std::collections::BTreeMap;

use runtime_protocol::{
    id::PromptId,
    log::{AcpSide, Entry, Event, WithdrawnBy},
    search::Source,
};
use rusqlite::{OptionalExtension, Transaction, params};

use crate::{
    error::Result,
    extract,
    index::name_of_source,
    said::{Said, said, text_of_prompt},
};

/// Adds entries of one chat to the index. Call [`Writing::finish`] at the end.
pub struct Writing<'a> {
    transaction: &'a Transaction<'a>,
    chat: i64,
    /// Messages that can still grow, by the ID the agent gave them. Each is
    /// written once, however many pieces it came in.
    changed: BTreeMap<String, Message>,
}

struct Message {
    id: i64,
    text: String,
}

impl<'a> Writing<'a> {
    pub fn new(transaction: &'a Transaction<'a>, chat: i64) -> Self {
        Self {
            transaction,
            chat,
            changed: BTreeMap::new(),
        }
    }

    pub fn add(&mut self, entry: &Entry) -> Result<()> {
        let Ok(Some(event)) = entry.read() else {
            return Ok(());
        };
        match event {
            Event::PromptQueued(queued) => {
                self.keep_prompt(queued.prompt)?;
                let text = text_of_prompt(&queued.content);
                if !text.trim().is_empty() {
                    let id = self.insert(entry, Source::Person)?;
                    self.transaction
                        .prepare_cached("UPDATE texts SET waiting_prompt = ?2 WHERE id = ?1")?
                        .execute(params![id, queued.prompt.to_string()])?;
                    self.write_text(id, &text)?;
                }

                Ok(())
            }
            Event::PromptWithdrawn(withdrawn) if withdrawn.by == WithdrawnBy::Person => {
                self.remove("waiting_prompt", &withdrawn.prompt.to_string())
            }
            Event::PromptWithdrawn(withdrawn) => self.keep_prompt(withdrawn.prompt),
            Event::PromptAccepted(accepted) => self.keep_prompt(accepted.prompt),
            Event::AgentStarting(_) | Event::AgentExited(_) | Event::ChatMoved(_) => {
                self.close_messages()
            }
            Event::AcpMessage(message) if message.from == AcpSide::Agent => {
                match said(&message.message) {
                    Some(Said::More { message, text }) => {
                        if let Some(message) = self.message(entry, message, &text)? {
                            message.text.push_str(&text);
                        }

                        Ok(())
                    }
                    Some(Said::Whole { message, text }) => {
                        if let Some(message) = self.message(entry, message, &text)? {
                            message.text = text;
                        }

                        Ok(())
                    }
                    Some(Said::Titled(title)) => {
                        self.remove("source", name_of_source(Source::Title))?;
                        if let Some(title) = title {
                            let id = self.insert(entry, Source::Title)?;
                            self.write_text(id, &title)?;
                        }

                        Ok(())
                    }
                    None => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    pub fn finish(&mut self) -> Result<()> {
        for message in std::mem::take(&mut self.changed).into_values() {
            self.write_text(message.id, &message.text)?;
        }

        Ok(())
    }

    /// An agent that starts later can use the same IDs for other messages.
    fn close_messages(&mut self) -> Result<()> {
        self.finish()?;
        self.transaction
            .prepare_cached(
                "UPDATE texts SET open_message = NULL
                 WHERE chat = ?1 AND open_message IS NOT NULL",
            )?
            .execute([self.chat])?;
        Ok(())
    }

    /// The message that `text` belongs to. `None` if it is new and still empty.
    fn message(&mut self, entry: &Entry, name: String, text: &str) -> Result<Option<&mut Message>> {
        if !self.changed.contains_key(&name) {
            let written = self
                .transaction
                .prepare_cached(
                    "SELECT texts.id, words.text
                     FROM texts JOIN words ON words.rowid = texts.id
                     WHERE texts.chat = ?1 AND texts.open_message = ?2",
                )?
                .query_row(params![self.chat, name], |row| {
                    Ok(Message {
                        id: row.get(0)?,
                        text: row.get(1)?,
                    })
                })
                .optional()?;
            let message = match written {
                Some(message) => message,
                None if text.is_empty() => return Ok(None),
                None => {
                    let id = self.insert(entry, Source::Agent)?;
                    self.transaction
                        .prepare_cached("UPDATE texts SET open_message = ?2 WHERE id = ?1")?
                        .execute(params![id, name])?;
                    Message {
                        id,
                        text: String::new(),
                    }
                }
            };
            self.changed.insert(name.clone(), message);
        }

        Ok(self.changed.get_mut(&name))
    }

    fn insert(&self, entry: &Entry, source: Source) -> Result<i64> {
        self.transaction
            .prepare_cached(
                "INSERT INTO texts (chat, source, position, term, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?
            .execute(params![
                self.chat,
                name_of_source(source),
                entry.position.0.cast_signed(),
                entry.term.0.cast_signed(),
                entry.at.0.cast_signed(),
            ])?;
        Ok(self.transaction.last_insert_rowid())
    }

    fn write_text(&self, id: i64, text: &str) -> Result<()> {
        self.transaction
            .prepare_cached("INSERT OR REPLACE INTO words (rowid, text) VALUES (?1, ?2)")?
            .execute(params![id, extract::without_marks(text)])?;
        Ok(())
    }

    fn keep_prompt(&self, prompt: PromptId) -> Result<()> {
        self.transaction
            .prepare_cached(
                "UPDATE texts SET waiting_prompt = NULL WHERE chat = ?1 AND waiting_prompt = ?2",
            )?
            .execute(params![self.chat, prompt.to_string()])?;
        Ok(())
    }

    /// Removes the text of this chat that has `value` in `column`.
    fn remove(&self, column: &'static str, value: &str) -> Result<()> {
        let id: Option<i64> = self
            .transaction
            .prepare_cached(&format!(
                "SELECT id FROM texts WHERE chat = ?1 AND {column} = ?2"
            ))?
            .query_row(params![self.chat, value], |row| row.get(0))
            .optional()?;
        if let Some(id) = id {
            for removal in [
                "DELETE FROM words WHERE rowid = ?1",
                "DELETE FROM texts WHERE id = ?1",
            ] {
                self.transaction.prepare_cached(removal)?.execute([id])?;
            }
        }

        Ok(())
    }
}

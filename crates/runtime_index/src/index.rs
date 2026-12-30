use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Mutex, PoisonError},
};

use runtime_protocol::{
    id::{ChatId, GroupId, Mark, Position, Term, Timestamp},
    log::Entry,
    search::{Found, Source},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

use crate::{
    error::{Error, Result},
    extract::{self, MATCH_BEGINS, MATCH_ENDS},
    file,
    writing::Writing,
};

/// So that one long chat does not hide the others.
const MOST_IN_ONE_CHAT: i64 = 3;

/// Which chats a search looks at. `None` in the set is No Group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Among {
    EveryGroup,
    Groups(BTreeSet<Option<GroupId>>),
}

/// The text of every chat that was added.
///
/// All of a call happens or none of it, and it is on the disk before the call
/// returns. Calls may come from several threads, and take turns.
pub struct Index {
    path: PathBuf,
    /// `None` after damage. The next call replaces the file.
    connection: Mutex<Option<Connection>>,
}

struct Known {
    key: i64,
    read_to: Mark,
}

impl Index {
    /// Opens the index at `path`, or creates it so that only this user can read
    /// it. A file that is damaged or of another version is deleted, and the
    /// index is empty then. Fails with [`Error::InUse`] while another `Index`
    /// has it open.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let connection = file::open(&path)?;
        Ok(Self {
            path,
            connection: Mutex::new(Some(connection)),
        })
    }

    /// Adds a page of a chat's log, and returns where the next one starts:
    /// after that entry, or at the start of the chat if it is `None`. Nothing
    /// is left to read once that is `from`.
    ///
    /// The page was asked for after `from`, and `entries` are what follows
    /// `after`, without gaps. If the two differ, another owner replaced
    /// entries that were added, so the chat is removed and has to be added
    /// again. A page from anywhere but [`Index::read_to`] changes nothing.
    pub fn add(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
        from: Option<Mark>,
        after: Option<Mark>,
        entries: &[Entry],
    ) -> Result<Option<Mark>> {
        self.with_connection(|connection| {
            let transaction = connection.transaction()?;
            let known = find(&transaction, chat)?;
            let read_to = known.as_ref().map(|known| known.read_to);
            if from != read_to {
                return Ok(read_to);
            }

            if let Some(outdated) = known.filter(|_| after != from) {
                delete(&transaction, outdated.key)?;
                transaction.commit()?;
                return Ok(None);
            }

            let Some(newest) = entries.last().map(Entry::mark) else {
                return Ok(read_to);
            };
            let key = save(&transaction, chat, group, newest)?;
            let mut writing = Writing::new(&transaction, key);
            for entry in entries {
                writing.add(entry)?;
            }

            writing.finish()?;
            transaction.commit()?;
            Ok(Some(newest))
        })
    }

    /// The last entry that was added of a chat.
    pub fn read_to(&self, chat: ChatId) -> Result<Option<Mark>> {
        self.with_connection(|connection| Ok(find(connection, chat)?.map(|known| known.read_to)))
    }

    /// Every chat in the index, with the last entry that was added.
    pub fn chats(&self) -> Result<BTreeMap<ChatId, Mark>> {
        self.with_connection(|connection| {
            let mut statement =
                connection.prepare_cached("SELECT position, term, chat FROM chats")?;
            let mut rows = statement.query([])?;
            let mut chats = BTreeMap::new();
            while let Some(row) = rows.next()? {
                chats.insert(chat_in(row, 2)?, mark_in(row, 0)?);
            }

            Ok(chats)
        })
    }

    /// The newest titles and messages that have every word of `text`, at most
    /// `limit` of them and three of each chat. A word also finds longer words
    /// that begin with it. Accents and capitals make no difference.
    pub fn search(&self, text: &str, among: &Among, limit: usize) -> Result<Vec<Found>> {
        let Some(query) = extract::query(text) else {
            return Ok(Vec::new());
        };
        let groups = match among {
            Among::EveryGroup => None,
            Among::Groups(groups) => {
                let names: Vec<_> = groups.iter().map(|group| name_of(*group)).collect();
                Some(serde_json::Value::from(names).to_string())
            }
        };
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);

        self.with_connection(|connection| {
            let snapshot = connection.transaction()?;
            let ids: Vec<i64> = snapshot
                .prepare_cached(
                    "SELECT id FROM (
                         SELECT texts.id, texts.at, row_number() OVER (
                             PARTITION BY texts.chat
                             ORDER BY texts.source = 'title' DESC, texts.at DESC, texts.id DESC
                         ) AS place
                         FROM words
                         CROSS JOIN texts ON texts.id = words.rowid
                         CROSS JOIN chats ON chats.id = texts.chat
                         WHERE words MATCH ?1 AND (
                             ?2 IS NULL
                             OR chats.chat_group IN (SELECT value FROM json_each(?2))
                         )
                     )
                     WHERE place <= ?3
                     ORDER BY at DESC, id DESC
                     LIMIT ?4",
                )?
                .query_map(params![query, groups, MOST_IN_ONE_CHAT, limit], |row| {
                    row.get(0)
                })?
                .collect::<rusqlite::Result<_>>()?;
            read_found(&snapshot, &query, ids)
        })
    }

    /// Removes a chat, whose text is then also gone from the file. Does nothing
    /// if it is not in the index. Delete the chat's log first and add nothing
    /// of it afterwards, or its text comes back.
    pub fn forget(&self, chat: ChatId) -> Result<()> {
        self.with_connection(|connection| {
            let transaction = connection.transaction()?;
            if let Some(known) = find(&transaction, chat)? {
                delete(&transaction, known.key)?;
            }

            transaction.commit()?;
            Ok(())
        })
    }

    fn with_connection<T>(&self, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let mut place = self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut connection = match place.take() {
            Some(connection) => connection,
            None => {
                file::delete(&self.path)?;
                file::open(&self.path)?
            }
        };
        let result = work(&mut connection);
        if !matches!(result, Err(Error::Damaged)) {
            *place = Some(connection);
        }

        result
    }
}

fn find(connection: &Connection, chat: ChatId) -> Result<Option<Known>> {
    let known = connection
        .prepare_cached("SELECT position, term, id FROM chats WHERE chat = ?1")?
        .query_row([chat.to_string()], |row| {
            Ok(Known {
                read_to: mark_in(row, 0)?,
                key: row.get(2)?,
            })
        })
        .optional()?;
    Ok(known)
}

fn save(
    transaction: &Transaction,
    chat: ChatId,
    group: Option<GroupId>,
    read_to: Mark,
) -> Result<i64> {
    let key = transaction
        .prepare_cached(
            "INSERT INTO chats (chat, chat_group, position, term) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (chat) DO UPDATE SET
                 chat_group = excluded.chat_group,
                 position = excluded.position,
                 term = excluded.term
             RETURNING id",
        )?
        .query_row(
            params![
                chat.to_string(),
                name_of(group),
                read_to.position.0.cast_signed(),
                read_to.term.0.cast_signed(),
            ],
            |row| row.get(0),
        )?;
    Ok(key)
}

fn delete(transaction: &Transaction, key: i64) -> Result<()> {
    for removal in [
        "DELETE FROM words WHERE rowid IN (SELECT id FROM texts WHERE chat = ?1)",
        "DELETE FROM chats WHERE id = ?1",
    ] {
        transaction.prepare_cached(removal)?.execute([key])?;
    }

    Ok(())
}

/// Reads all of them at once, because finding the words is the slow part.
fn read_found(connection: &Connection, query: &str, ids: Vec<i64>) -> Result<Vec<Found>> {
    let mut statement = connection.prepare_cached(
        "SELECT texts.position, texts.term, chats.chat, texts.source, texts.at,
                highlight(words, 0, ?3, ?4)
         FROM words
         CROSS JOIN texts ON texts.id = words.rowid
         CROSS JOIN chats ON chats.id = texts.chat
         WHERE words MATCH ?1 AND +words.rowid IN (SELECT value FROM json_each(?2))
         ORDER BY texts.at DESC, texts.id DESC",
    )?;
    let ids = serde_json::Value::from(ids).to_string();
    let marks = [MATCH_BEGINS, MATCH_ENDS].map(String::from);
    let mut rows = statement.query(params![query, ids, marks[0], marks[1]])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let source: String = row.get(3)?;
        let at: i64 = row.get(4)?;
        let marked: String = row.get(5)?;
        found.push(Found {
            chat: chat_in(row, 2)?,
            source: source_named(&source)?,
            entry: mark_in(row, 0)?,
            at: Timestamp(at.cast_unsigned()),
            extract: extract::around_first_match(&marked),
        });
    }

    Ok(found)
}

fn chat_in(row: &Row, column: usize) -> Result<ChatId> {
    let chat: String = row.get(column)?;
    chat.parse().map_err(|_| Error::Damaged)
}

/// The position is in `column`, and the term in the one after it.
fn mark_in(row: &Row, column: usize) -> rusqlite::Result<Mark> {
    let position: i64 = row.get(column)?;
    let term: i64 = row.get(column + 1)?;
    Ok(Mark {
        position: Position(position.cast_unsigned()),
        term: Term(term.cast_unsigned()),
    })
}

pub fn name_of_source(source: Source) -> &'static str {
    match source {
        Source::Title => "title",
        Source::Person => "person",
        Source::Agent => "agent",
    }
}

fn source_named(name: &str) -> Result<Source> {
    let mut sources = [Source::Title, Source::Person, Source::Agent].into_iter();
    sources
        .find(|source| name_of_source(*source) == name)
        .ok_or(Error::Damaged)
}

/// How the index stores a group. No Group is the empty name.
fn name_of(group: Option<GroupId>) -> String {
    group.map(|group| group.to_string()).unwrap_or_default()
}

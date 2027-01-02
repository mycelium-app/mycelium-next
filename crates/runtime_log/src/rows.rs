use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    id::{ChatId, Mark, Position, PromptId, Term, Timestamp},
    log::{Entry, Event},
    raw::RawJson,
};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};

use crate::{
    error::{Error, Result},
    line::{Line, Segment, TermEntries},
    sessions::{ChunkId, SessionOutline},
    state::{ChatState, STATE_VERSION},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChatKey(i64);

pub fn insert_chat(connection: &Connection, chat: ChatId, state: &ChatState) -> Result<ChatKey> {
    connection
        .prepare_cached("INSERT INTO chats (chat, state_version, state) VALUES (?1, ?2, ?3)")?
        .execute(params![
            chat.to_string(),
            STATE_VERSION,
            serde_json::to_string(state)?
        ])?;
    Ok(ChatKey(connection.last_insert_rowid()))
}

pub fn find_chat(connection: &Connection, chat: ChatId) -> Result<Option<ChatKey>> {
    let key = connection
        .prepare_cached("SELECT key FROM chats WHERE chat = ?1")?
        .query_row([chat.to_string()], |row| row.get(0))
        .optional()?;
    Ok(key.map(ChatKey))
}

pub fn require_chat(connection: &Connection, chat: ChatId) -> Result<ChatKey> {
    find_chat(connection, chat)?.ok_or(Error::ChatNotFound(chat))
}

pub fn delete_chat(connection: &Connection, key: ChatKey) -> Result<()> {
    connection.execute("DELETE FROM chats WHERE key = ?1", [key.0])?;
    Ok(())
}

pub fn read_state(connection: &Connection, key: ChatKey) -> Result<ChatState> {
    let state: String = connection
        .prepare_cached("SELECT state FROM chats WHERE key = ?1")?
        .query_row([key.0], |row| row.get(0))?;
    Ok(serde_json::from_str(&state)?)
}

pub fn read_states(connection: &Connection) -> Result<Vec<(ChatId, ChatState)>> {
    let mut statement = connection.prepare_cached("SELECT chat, state FROM chats")?;
    let mut rows = statement.query([])?;
    let mut states = Vec::new();
    while let Some(row) = rows.next()? {
        let chat: String = row.get(0)?;
        let chat = chat
            .parse()
            .map_err(|_| Error::Damaged(format!("{chat} is not a chat ID")))?;
        let state: String = row.get(1)?;
        states.push((chat, serde_json::from_str(&state)?));
    }

    Ok(states)
}

pub fn write_state(connection: &Connection, key: ChatKey, state: &ChatState) -> Result<()> {
    connection
        .prepare_cached("UPDATE chats SET state_version = ?2, state = ?3 WHERE key = ?1")?
        .execute(params![key.0, STATE_VERSION, serde_json::to_string(state)?])?;
    Ok(())
}

pub fn write_bookmark(connection: &Connection, key: ChatKey, bookmark: &RawJson) -> Result<()> {
    connection
        .prepare_cached("UPDATE chats SET bookmark = ?2 WHERE key = ?1")?
        .execute(params![key.0, bookmark.as_str()])?;
    Ok(())
}

pub fn read_bookmark(connection: &Connection, key: ChatKey) -> Result<Option<RawJson>> {
    let bookmark: Option<String> = connection
        .prepare_cached("SELECT bookmark FROM chats WHERE key = ?1")?
        .query_row([key.0], |row| row.get(0))?;
    Ok(bookmark.map(RawJson::parse).transpose()?)
}

pub fn chats_with_outdated_state(connection: &Connection) -> Result<Vec<ChatKey>> {
    let mut statement = connection.prepare("SELECT key FROM chats WHERE state_version <> ?1")?;
    let keys = statement
        .query_map([STATE_VERSION], |row| row.get(0).map(ChatKey))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(keys)
}

pub fn insert_term(
    connection: &Connection,
    key: ChatKey,
    term: Term,
    after: Option<Mark>,
) -> Result<()> {
    let after_position = after.map(|mark| to_sql(mark.position.0)).transpose()?;
    let after_term = after.map(|mark| to_sql(mark.term.0)).transpose()?;
    connection
        .prepare_cached(
            "INSERT INTO terms (chat_key, term, after_position, after_term)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![key.0, to_sql(term.0)?, after_position, after_term])?;
    Ok(())
}

pub fn read_terms(connection: &Connection, key: ChatKey) -> Result<BTreeMap<Term, TermEntries>> {
    let mut statement = connection.prepare_cached(
        "SELECT term, after_position, after_term,
                (SELECT MAX(position) FROM entries
                 WHERE entries.chat_key = terms.chat_key AND entries.term = terms.term)
         FROM terms WHERE chat_key = ?1",
    )?;
    let terms = statement
        .query_map([key.0], |row| {
            let after_position = row.get::<_, Option<i64>>(1)?;
            let after_term = row.get::<_, Option<i64>>(2)?;
            let after = after_position
                .zip(after_term)
                .map(|(position, term)| -> rusqlite::Result<Mark> {
                    Ok(Mark {
                        position: Position(from_sql(1, position)?),
                        term: Term(from_sql(2, term)?),
                    })
                })
                .transpose()?;
            Ok((
                Term(from_sql(0, row.get(0)?)?),
                TermEntries {
                    after,
                    last: Position(from_sql(3, row.get(3)?)?),
                },
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(terms)
}

pub fn insert_entry(connection: &Connection, key: ChatKey, entry: &Entry) -> Result<()> {
    let prompt = prompt_of(entry).map(|prompt| prompt.to_string());
    connection
        .prepare_cached(
            "INSERT INTO entries (chat_key, term, position, at, kind, data, prompt)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            key.0,
            to_sql(entry.term.0)?,
            to_sql(entry.position.0)?,
            to_sql(entry.at.0)?,
            entry.kind,
            entry.data.as_str(),
            prompt,
        ])?;
    Ok(())
}

/// Entries that an older version could not read may be about a prompt.
pub fn find_prompts_again(connection: &Connection, key: ChatKey) -> Result<()> {
    let mut statement = connection.prepare_cached(
        "SELECT position, term, at, kind, data FROM entries
         WHERE chat_key = ?1 AND prompt IS NULL",
    )?;
    let mut rows = statement.query([key.0])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let entry = entry_from_row(row)?;
        found.extend(prompt_of(&entry).map(|prompt| (entry.mark(), prompt)));
    }

    for (mark, prompt) in found {
        connection
            .prepare_cached(
                "UPDATE entries SET prompt = ?4
                 WHERE chat_key = ?1 AND term = ?2 AND position = ?3",
            )?
            .execute(params![
                key.0,
                to_sql(mark.term.0)?,
                to_sql(mark.position.0)?,
                prompt.to_string()
            ])?;
    }

    Ok(())
}

fn prompt_of(entry: &Entry) -> Option<PromptId> {
    match entry.read().ok()?? {
        Event::PromptQueued(queued) => Some(queued.prompt),
        Event::PromptWithdrawn(withdrawn) => Some(withdrawn.prompt),
        Event::PromptAccepted(accepted) => Some(accepted.prompt),
        _ => None,
    }
}

pub fn read_entry(connection: &Connection, key: ChatKey, mark: Mark) -> Result<Option<Entry>> {
    let entry = connection
        .prepare_cached(
            "SELECT position, term, at, kind, data FROM entries
             WHERE chat_key = ?1 AND term = ?2 AND position = ?3",
        )?
        .query_row(
            params![key.0, to_sql(mark.term.0)?, to_sql(mark.position.0)?],
            entry_from_row,
        )
        .optional()?;
    Ok(entry)
}

/// Every entry of the line about this prompt, in order.
pub fn read_prompt_entries(
    connection: &Connection,
    key: ChatKey,
    line: &Line,
    prompt: PromptId,
) -> Result<Vec<Entry>> {
    let mut statement = connection.prepare_cached(
        "SELECT position, term, at, kind, data FROM entries
         WHERE chat_key = ?1 AND prompt = ?2 ORDER BY position",
    )?;
    let mut entries: Vec<Entry> = statement
        .query_map(params![key.0, prompt.to_string()], entry_from_row)?
        .collect::<rusqlite::Result<_>>()?;
    entries.retain(|entry| line.holds(entry.mark()));
    Ok(entries)
}

/// Passes each entry of the segments to `visit`, until it returns false.
pub fn visit_entries(
    connection: &Connection,
    key: ChatKey,
    segments: impl Iterator<Item = Segment>,
    mut visit: impl FnMut(Entry) -> bool,
) -> Result<()> {
    visit_rows(
        connection,
        key,
        segments,
        "SELECT position, term, at, kind, data FROM entries
         WHERE chat_key = ?1 AND term = ?2 AND position BETWEEN ?3 AND ?4
         ORDER BY position",
        |row| Ok(visit(entry_from_row(row)?)),
    )
}

/// Passes the position of each entry of the segments and the size of its data to `visit`,
/// newest first, until it returns false. Reads no data.
pub fn visit_sizes_backwards(
    connection: &Connection,
    key: ChatKey,
    segments: impl Iterator<Item = Segment>,
    mut visit: impl FnMut(Position, u64) -> bool,
) -> Result<()> {
    let mut segments: Vec<Segment> = segments.collect();
    segments.reverse();
    visit_rows(
        connection,
        key,
        segments.into_iter(),
        "SELECT position, octet_length(data) FROM entries
         WHERE chat_key = ?1 AND term = ?2 AND position BETWEEN ?3 AND ?4
         ORDER BY position DESC",
        |row| Ok(visit(position_from_row(row)?, from_sql(1, row.get(1)?)?)),
    )
}

/// Passes the kind of each entry of the segments that is no ACP message to `visit`, and the
/// prompt that it is about. Reads no data.
pub fn visit_kinds(
    connection: &Connection,
    key: ChatKey,
    segments: impl Iterator<Item = Segment>,
    mut visit: impl FnMut(Position, &str, Option<&str>),
) -> Result<()> {
    visit_rows(
        connection,
        key,
        segments,
        "SELECT position, kind, prompt FROM entries
         WHERE chat_key = ?1 AND term = ?2 AND position BETWEEN ?3 AND ?4
           AND kind <> 'acp_message'
         ORDER BY position",
        |row| {
            let kind = row.get_ref(1)?.as_str()?;
            visit(
                position_from_row(row)?,
                kind,
                row.get_ref(2)?.as_str_or_null()?,
            );
            Ok(true)
        },
    )
}

/// Passes the data of each ACP message of the segments to `visit`.
pub fn visit_messages(
    connection: &Connection,
    key: ChatKey,
    segments: impl Iterator<Item = Segment>,
    mut visit: impl FnMut(Position, &str),
) -> Result<()> {
    visit_rows(
        connection,
        key,
        segments,
        "SELECT position, data FROM entries
         WHERE chat_key = ?1 AND term = ?2 AND position BETWEEN ?3 AND ?4
           AND kind = 'acp_message'
         ORDER BY position",
        |row| {
            visit(position_from_row(row)?, row.get_ref(1)?.as_str()?);
            Ok(true)
        },
    )
}

/// `query` gets the chat, the term and the first and last position of each segment.
fn visit_rows(
    connection: &Connection,
    key: ChatKey,
    segments: impl Iterator<Item = Segment>,
    query: &str,
    mut visit: impl FnMut(&Row<'_>) -> rusqlite::Result<bool>,
) -> Result<()> {
    let mut statement = connection.prepare_cached(query)?;
    for segment in segments {
        let mut rows = statement.query(params![
            key.0,
            to_sql(segment.term.0)?,
            to_sql(segment.first.0)?,
            to_sql(segment.last.0)?
        ])?;
        while let Some(row) = rows.next()? {
            if !visit(row)? {
                return Ok(());
            }
        }
    }

    Ok(())
}

pub struct SessionCopyRow(i64);

pub struct StoredSessionCopy {
    pub row: SessionCopyRow,
    pub outline: SessionOutline,
    pub is_complete: bool,
}

pub fn insert_session_copy(
    connection: &Connection,
    key: ChatKey,
    outline: &SessionOutline,
    is_complete: bool,
) -> Result<()> {
    connection.execute(
        "INSERT INTO session_copies (chat_key, outline, is_complete) VALUES (?1, ?2, ?3)",
        params![key.0, serde_json::to_string(outline)?, is_complete],
    )?;
    Ok(())
}

pub fn read_session_copies(
    connection: &Connection,
    key: ChatKey,
) -> Result<Vec<StoredSessionCopy>> {
    let mut statement = connection.prepare_cached(
        "SELECT key, outline, is_complete FROM session_copies WHERE chat_key = ?1",
    )?;
    let mut rows = statement.query([key.0])?;
    let mut copies = Vec::new();
    while let Some(row) = rows.next()? {
        let outline: String = row.get(1)?;
        copies.push(StoredSessionCopy {
            row: SessionCopyRow(row.get(0)?),
            outline: serde_json::from_str(&outline)?,
            is_complete: row.get(2)?,
        });
    }

    Ok(copies)
}

pub fn has_arriving_session_copy(connection: &Connection, key: ChatKey) -> Result<bool> {
    let has_one = connection
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM session_copies WHERE chat_key = ?1 AND NOT is_complete)",
        )?
        .query_row([key.0], |row| row.get(0))?;
    Ok(has_one)
}

pub fn delete_session_copy(connection: &Connection, row: SessionCopyRow) -> Result<()> {
    connection.execute("DELETE FROM session_copies WHERE key = ?1", [row.0])?;
    Ok(())
}

pub fn insert_session_chunk(
    connection: &Connection,
    key: ChatKey,
    chunk: &ChunkId,
    content: &[u8],
) -> Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO session_chunks (chat_key, chunk, content) VALUES (?1, ?2, ?3)
             ON CONFLICT DO NOTHING",
        )?
        .execute(params![key.0, chunk.as_str(), content])?;
    Ok(())
}

pub fn read_session_chunk(
    connection: &Connection,
    key: ChatKey,
    chunk: &ChunkId,
) -> Result<Vec<u8>> {
    let content = connection
        .prepare_cached("SELECT content FROM session_chunks WHERE chat_key = ?1 AND chunk = ?2")?
        .query_row(params![key.0, chunk.as_str()], |row| row.get(0))?;
    Ok(content)
}

pub fn read_session_chunk_ids(connection: &Connection, key: ChatKey) -> Result<BTreeSet<ChunkId>> {
    let mut statement =
        connection.prepare_cached("SELECT chunk FROM session_chunks WHERE chat_key = ?1")?;
    let chunks = statement
        .query_map([key.0], |row| row.get(0).map(ChunkId::new))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(chunks)
}

pub fn delete_session_chunk(connection: &Connection, key: ChatKey, chunk: &ChunkId) -> Result<()> {
    connection
        .prepare_cached("DELETE FROM session_chunks WHERE chat_key = ?1 AND chunk = ?2")?
        .execute(params![key.0, chunk.as_str()])?;
    Ok(())
}

fn entry_from_row(row: &Row<'_>) -> rusqlite::Result<Entry> {
    let data = RawJson::parse(row.get(4)?)
        .map_err(|error| rusqlite::Error::FromSqlConversionFailure(4, Type::Text, error.into()))?;
    Ok(Entry {
        position: Position(from_sql(0, row.get(0)?)?),
        term: Term(from_sql(1, row.get(1)?)?),
        at: Timestamp(from_sql(2, row.get(2)?)?),
        kind: row.get(3)?,
        data,
    })
}

fn position_from_row(row: &Row<'_>) -> rusqlite::Result<Position> {
    Ok(Position(from_sql(0, row.get(0)?)?))
}

fn to_sql(number: u64) -> Result<i64> {
    i64::try_from(number).map_err(|_| Error::NumberTooLarge(number))
}

fn from_sql(column: usize, number: i64) -> rusqlite::Result<u64> {
    u64::try_from(number).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, number))
}

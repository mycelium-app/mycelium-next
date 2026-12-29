use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use runtime_protocol::id::{ChatId, HarnessId, Mark, Position, SessionId, Term};
use rusqlite::Connection;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use crate::{
    copies::{check_sender, newest_known},
    error::{Error, Result},
    line::{Line, TermEntries},
    log::{Log, begin_write, lock},
    rows::{self, ChatKey, StoredSessionCopy},
};

const CHUNK_BYTES: usize = 64 * 1024;
const LARGEST_BATCH_BYTES: usize = 8 * 1024 * 1024;

/// A harness's own files for one session, all from the same moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionCopy {
    pub session: SessionId,
    pub harness: HarnessId,
    /// The last entry of the chat that the files include.
    pub covers: Mark,
    pub files: Vec<SessionFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    /// Only the harness knows what it means.
    pub name: String,
    pub content: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionSaved {
    New,
    /// There already is a copy that covers this entry or a later one. Nothing changed.
    AlreadyCovered,
}

/// The fingerprint of a piece of a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChunkId(String);

impl ChunkId {
    fn of(content: &[u8]) -> Self {
        Self(blake3::hash(content).to_hex().to_string())
    }

    pub(crate) fn new(text: String) -> Self {
        Self(text)
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

/// A [`SessionCopy`] with the content of its files named, not included.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOutline {
    pub session: SessionId,
    pub harness: HarnessId,
    pub covers: Mark,
    pub files: Vec<FileOutline>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOutline {
    pub name: String,
    pub chunks: Vec<ChunkId>,
}

/// What a machine has of a chat's session files.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldSession {
    /// The last entry that each complete copy covers.
    pub covers: Vec<Mark>,
    /// Every piece that is here, also of a copy that is not complete yet.
    pub chunks: BTreeSet<ChunkId>,
}

/// Session files for a machine that lacks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBatch {
    /// The newest term the sender knows of.
    pub term: Term,
    pub outline: SessionOutline,
    pub chunks: Vec<Chunk>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chunk(Vec<u8>);

impl Serialize for Chunk {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&BASE64.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Chunk {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        BASE64.decode(text).map(Self).map_err(D::Error::custom)
    }
}

impl Log {
    /// Saves a harness's session files. Older copies that this one replaces go.
    ///
    /// Take the files after the harness finished writing up to `covers`: a
    /// second copy that covers the same entry is not saved.
    pub fn save_session(&self, chat: ChatId, copy: &SessionCopy) -> Result<SessionSaved> {
        let outline = outline_of(copy);
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let key = rows::require_chat(&transaction, chat)?;
        let terms = rows::read_terms(&transaction, key)?;
        if !has_entry(&terms, copy.covers) {
            return Err(Error::EntryNotFound(copy.covers));
        }

        if is_covered(&transaction, key, &terms, copy.covers)? {
            return Ok(SessionSaved::AlreadyCovered);
        }

        for (file, outline) in copy.files.iter().zip(&outline.files) {
            for (content, chunk) in file.content.chunks(CHUNK_BYTES).zip(&outline.chunks) {
                rows::insert_session_chunk(&transaction, key, chunk, content)?;
            }
        }

        replace_covered_copies(&transaction, key, &terms, &outline)?;
        transaction.commit()?;
        writer.clear_deleted_text();
        Ok(SessionSaved::New)
    }

    /// The copy that goes furthest into the chat. A copy that includes entries
    /// of a branch is never returned. The caller decides whether it goes far
    /// enough to resume from.
    pub fn newest_session(&self, chat: ChatId) -> Result<Option<SessionCopy>> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let Some(outline) = newest_on_main_line(reader, key)? else {
                return Ok(None);
            };
            let mut files = Vec::new();
            for file in outline.files {
                let mut content = Vec::new();
                for chunk in &file.chunks {
                    content.extend(rows::read_session_chunk(reader, key, chunk)?);
                }

                files.push(SessionFile {
                    name: file.name,
                    content,
                });
            }

            Ok(Some(SessionCopy {
                session: outline.session,
                harness: outline.harness,
                covers: outline.covers,
                files,
            }))
        })
    }

    /// What this machine has of a chat's session files, to tell a machine that
    /// may have newer ones.
    pub fn held_session(&self, chat: ChatId) -> Result<HeldSession> {
        self.with_reader(|reader| match rows::find_chat(reader, chat)? {
            Some(key) => held_session(reader, key),
            None => Ok(HeldSession::default()),
        })
    }

    /// The next part of the newest session files for a machine that has
    /// `held`, or `None` if it has them. Send the entries first, then this
    /// again from each answer until nothing is missing or an answer is the same
    /// as the one before: the receiver then has no use for more.
    pub fn missing_session(
        &self,
        chat: ChatId,
        term: Term,
        held: &HeldSession,
    ) -> Result<Option<SessionBatch>> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let Some(outline) = newest_on_main_line(reader, key)? else {
                return Ok(None);
            };
            let terms = rows::read_terms(reader, key)?;
            let has_it = held.covers.iter().any(|theirs| {
                terms.keys().all(|ours| theirs.term > *ours)
                    || replaces(*theirs, outline.covers, &terms)
            });
            if has_it {
                return Ok(None);
            }

            let mut chunks = Vec::new();
            let mut bytes = 0;
            for chunk in chunks_of(&outline).difference(&held.chunks) {
                if bytes >= LARGEST_BATCH_BYTES {
                    break;
                }

                let content = rows::read_session_chunk(reader, key, chunk)?;
                bytes += content.len();
                chunks.push(Chunk(content));
            }

            Ok(Some(SessionBatch {
                term: newest_known(&terms, term),
                outline,
                chunks,
            }))
        })
    }

    /// Saves what another machine sent, and answers what this one has now. The
    /// copy counts once all its pieces and the entries it covers are here.
    ///
    /// A batch may arrive late, twice or not at all. `current` is the chat's
    /// term in the ledger, as for [`Log::receive`]. Take the files from one
    /// machine at a time: a copy that is on its way gives way to another one
    /// that covers the same entry or a later one. Nothing is kept for a chat
    /// that is not here.
    pub fn receive_session(
        &self,
        chat: ChatId,
        current: Term,
        batch: &SessionBatch,
    ) -> Result<HeldSession> {
        let wanted = chunks_of(&batch.outline);
        let mut arrived = Vec::new();
        for Chunk(content) in &batch.chunks {
            let chunk = ChunkId::of(content);
            if !wanted.contains(&chunk) {
                return Err(Error::BadBatch("a piece belongs to no session file"));
            }

            arrived.push((chunk, content));
        }

        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let Some(key) = rows::find_chat(&transaction, chat)? else {
            return Ok(HeldSession::default());
        };
        let terms = rows::read_terms(&transaction, key)?;
        check_sender(batch.term, newest_known(&terms, current))?;
        let covers = batch.outline.covers;
        if !is_covered(&transaction, key, &terms, covers)? {
            for (chunk, content) in &arrived {
                rows::insert_session_chunk(&transaction, key, chunk, content)?;
            }

            expect_copy(&transaction, key, &batch.outline)?;
            accept_arrived_session(&transaction, key, &terms)?;
        }

        let held = held_session(&transaction, key)?;
        transaction.commit()?;
        writer.clear_deleted_text();
        Ok(held)
    }
}

/// Makes each copy that is on its way count, if all of it and the entries it
/// covers are here.
pub(crate) fn accept_arrived_session(
    connection: &Connection,
    key: ChatKey,
    terms: &BTreeMap<Term, TermEntries>,
) -> Result<()> {
    if !rows::has_arriving_session_copy(connection, key)? {
        return Ok(());
    }

    let here = rows::read_session_chunk_ids(connection, key)?;
    let mut arriving = rows::read_session_copies(connection, key)?;
    arriving.retain(|copy| !copy.is_complete && has_entry(terms, copy.outline.covers));
    arriving.sort_by_key(|copy| Reverse(age(copy.outline.covers)));
    for StoredSessionCopy { row, outline, .. } in arriving {
        if is_covered(connection, key, terms, outline.covers)? {
            rows::delete_session_copy(connection, row)?;
        } else if chunks_of(&outline).is_subset(&here) {
            replace_covered_copies(connection, key, terms, &outline)?;
        }
    }

    delete_unused_chunks(connection, key)
}

/// Remembers a copy that is on its way. It replaces others on their way,
/// except newer ones: this batch may just be late.
fn expect_copy(connection: &Connection, key: ChatKey, outline: &SessionOutline) -> Result<()> {
    for copy in rows::read_session_copies(connection, key)? {
        if !copy.is_complete && age(copy.outline.covers) <= age(outline.covers) {
            rows::delete_session_copy(connection, copy.row)?;
        }
    }

    rows::insert_session_copy(connection, key, outline, false)?;
    delete_unused_chunks(connection, key)
}

/// Later marks are greater, also between owners.
fn age(mark: Mark) -> (Term, Position) {
    (mark.term, mark.position)
}

fn outline_of(copy: &SessionCopy) -> SessionOutline {
    let files = copy.files.iter().map(|file| FileOutline {
        name: file.name.clone(),
        chunks: file.content.chunks(CHUNK_BYTES).map(ChunkId::of).collect(),
    });
    SessionOutline {
        session: copy.session.clone(),
        harness: copy.harness.clone(),
        covers: copy.covers,
        files: files.collect(),
    }
}

fn has_entry(terms: &BTreeMap<Term, TermEntries>, mark: Mark) -> bool {
    terms
        .get(&mark.term)
        .is_some_and(|entries| entries.contains(mark.position))
}

/// Whether everything up to `earlier` is also part of what leads to `later`.
fn includes(later: Mark, earlier: Mark, terms: &BTreeMap<Term, TermEntries>) -> bool {
    Line::ending_at(Some(later), terms).holds(earlier)
}

/// Whether a copy up to `newer` makes one up to `older` useless. A copy that
/// ends on a branch does not replace one that the chat itself can resume from.
fn replaces(newer: Mark, older: Mark, terms: &BTreeMap<Term, TermEntries>) -> bool {
    let main = Line::main(terms);
    includes(newer, older, terms) && (main.holds(newer) || !main.holds(older))
}

fn is_covered(
    connection: &Connection,
    key: ChatKey,
    terms: &BTreeMap<Term, TermEntries>,
    covers: Mark,
) -> Result<bool> {
    let copies = rows::read_session_copies(connection, key)?;
    Ok(copies
        .iter()
        .any(|copy| copy.is_complete && replaces(copy.outline.covers, covers, terms)))
}

fn replace_covered_copies(
    connection: &Connection,
    key: ChatKey,
    terms: &BTreeMap<Term, TermEntries>,
    outline: &SessionOutline,
) -> Result<()> {
    for copy in rows::read_session_copies(connection, key)? {
        if replaces(outline.covers, copy.outline.covers, terms) {
            rows::delete_session_copy(connection, copy.row)?;
        }
    }

    rows::insert_session_copy(connection, key, outline, true)?;
    delete_unused_chunks(connection, key)
}

fn delete_unused_chunks(connection: &Connection, key: ChatKey) -> Result<()> {
    let copies = rows::read_session_copies(connection, key)?;
    let used = copies
        .iter()
        .flat_map(|copy| chunks_of(&copy.outline))
        .collect();
    for chunk in rows::read_session_chunk_ids(connection, key)?.difference(&used) {
        rows::delete_session_chunk(connection, key, chunk)?;
    }

    Ok(())
}

fn newest_on_main_line(connection: &Connection, key: ChatKey) -> Result<Option<SessionOutline>> {
    let line = Line::main(&rows::read_terms(connection, key)?);
    let copies = rows::read_session_copies(connection, key)?;
    Ok(copies
        .into_iter()
        .filter(|copy| copy.is_complete)
        .map(|copy| copy.outline)
        .filter(|outline| line.holds(outline.covers))
        .max_by_key(|outline| outline.covers.position))
}

fn held_session(connection: &Connection, key: ChatKey) -> Result<HeldSession> {
    let copies = rows::read_session_copies(connection, key)?;
    Ok(HeldSession {
        covers: copies
            .iter()
            .filter(|copy| copy.is_complete)
            .map(|copy| copy.outline.covers)
            .collect(),
        chunks: rows::read_session_chunk_ids(connection, key)?,
    })
}

fn chunks_of(outline: &SessionOutline) -> BTreeSet<ChunkId> {
    outline
        .files
        .iter()
        .flat_map(|file| file.chunks.iter().cloned())
        .collect()
}

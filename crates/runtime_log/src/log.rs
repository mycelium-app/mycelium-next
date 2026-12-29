use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, Mark, Position, PromptId, Tag, Term, Timestamp},
    log::{ChatCreated, Entry, Event, PromptQueued, PromptWithdrawn, WithdrawnBy},
    raw::RawJson,
};
use rusqlite::{
    Connection, Transaction, TransactionBehavior,
    backup::{Backup, StepResult},
};
use serde_json::Value;

use crate::{
    error::{Error, Result},
    follow::{Follower, Followers},
    line::{Line, TermEntries},
    rows::{self, ChatKey},
    schema,
    state::ChatState,
};

const LARGEST_PAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created {
    New(Entry),
    /// The same chat exists. Nothing changed.
    AlreadyThere,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Queued {
    New(Entry),
    /// The same prompt was queued before, whatever became of it. Nothing changed.
    AlreadyThere,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Withdrawn {
    New(Entry),
    /// The prompt was withdrawn before. Nothing changed.
    AlreadyDone,
}

/// Part of a chat, in order and without gaps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    /// The entry before the first one of the page. If it is not the entry the
    /// reader asked to continue after, what the reader has beyond it is no
    /// longer part of the chat.
    pub after: Option<Mark>,
    /// Empty only when nothing follows `after`. A page can hold fewer entries
    /// than asked for and still not be the last.
    pub entries: Vec<Entry>,
    /// The chat's newest entry.
    pub newest: Mark,
}

impl Page {
    /// Where to continue: the last entry of the page.
    pub fn end(&self) -> Option<Mark> {
        self.entries.last().map(Entry::mark).or(self.after)
    }
}

/// Every chat log on this machine.
///
/// A change is on the disk before the call that made it returns, and all of a
/// call happens or none of it. Calls may come from several threads.
pub struct Log {
    path: PathBuf,
    pub(crate) writer: Mutex<Writer>,
    idle_readers: Mutex<Vec<Connection>>,
    _in_use: File,
}

pub(crate) struct Writer {
    pub connection: Connection,
    pub followers: Followers,
    pub deleted_text_remains: bool,
}

impl Writer {
    pub fn after_write(&mut self, chat: ChatId, before: Option<Mark>, newest: Option<Mark>) {
        if let Some(newest) = newest
            && before != Some(newest)
        {
            self.followers.publish(chat, newest);
        }

        self.clear_deleted_text();
    }

    pub fn clear_deleted_text(&mut self) {
        if self.deleted_text_remains {
            self.deleted_text_remains = !schema::clear_write_ahead_log(&self.connection);
        }
    }
}

impl Log {
    /// Opens the log at `path`, or creates it so that only this user can read it.
    /// Fails with [`Error::InUse`] while another `Log` has it open.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let in_use = schema::lock_for_one_user(&path)?;
        drop(schema::open_private_file(&path)?);
        let mut connection = schema::connect(&path)?;
        schema::migrate(&mut connection)?;
        replace_outdated_states(&mut connection)?;
        let is_clear = schema::clear_write_ahead_log(&connection);
        Ok(Self {
            path,
            writer: Mutex::new(Writer {
                connection,
                followers: Followers::default(),
                deleted_text_remains: !is_clear,
            }),
            idle_readers: Mutex::new(Vec::new()),
            _in_use: in_use,
        })
    }

    /// Starts a chat's log. Repeating it with the same `created` is safe.
    pub fn create_chat(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        created: &ChatCreated,
    ) -> Result<Created> {
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        if let Some(key) = rows::find_chat(&transaction, chat)? {
            let line = Line::main(&rows::read_terms(&transaction, key)?);
            let first = entry_at(&transaction, key, &line, Position::FIRST)?;
            let existing = first.map(|first| first.read()).transpose()?.flatten();
            return if existing == Some(Event::ChatCreated(created.clone())) {
                Ok(Created::AlreadyThere)
            } else {
                Err(Error::ChatIdInUse(chat))
            };
        }

        let first = Mark {
            position: Position::FIRST,
            term,
        };
        let entry = new_entry(first, at, &Event::ChatCreated(created.clone()))?;
        let key = rows::insert_chat(&transaction, chat, &ChatState::begin(&entry)?)?;
        rows::insert_term(&transaction, key, term, None)?;
        rows::insert_entry(&transaction, key, &entry)?;
        transaction.commit()?;
        writer.clear_deleted_text();
        Ok(Created::New(entry))
    }

    /// Adds `events` to the end of the chat, all or none, and returns the
    /// entries they became.
    ///
    /// Refuses a term older than the chat's, and an event that cannot come
    /// next, such as accepting a prompt that is not queued.
    ///
    /// `bookmark` says how far the source of the events was read. It replaces
    /// the last one in the same step as the entries are saved, so after a crash
    /// the caller can continue without losing or repeating any. `events` may
    /// be empty.
    pub fn append(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        events: &[Event],
        bookmark: Option<&RawJson>,
    ) -> Result<Vec<Entry>> {
        self.write(chat, term, at, |tail| tail.push_all(events, bookmark))
    }

    /// Like [`Log::append`], for the first entry of a new owner that resumes
    /// the chat as it was at `after`. Fails with [`Error::ChatWentOn`] if more
    /// arrived since: read the state again, or the agent would miss entries
    /// that the log says it knew.
    ///
    /// If this machine owned the chat before, first save everything its agent
    /// wrote then, with [`Log::append_late`]. The bookmark does not say which
    /// term it is from, so what is left would end up in the new one.
    pub fn take_over(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        after: Mark,
        event: &Event,
    ) -> Result<Entry> {
        self.write(chat, term, at, |tail| {
            let newest = tail.state.newest;
            if newest != after {
                return Err(Error::ChatWentOn(newest));
            }

            tail.push(event)
        })
    }

    /// Like [`Log::append`], for what an agent of this machine still wrote in
    /// `term` when [`Log::append`] says that term is over. It is kept as a
    /// branch and does not change the chat. Fails with [`Error::OlderTerm`] if
    /// that term has no entries here.
    ///
    /// Only for the machine that owned `term`, and before it takes the chat
    /// over again: `bookmark` replaces the chat's only one.
    ///
    /// Reads the whole branch, so save everything that is left in one call.
    pub fn append_late(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        events: &[Event],
        bookmark: Option<&RawJson>,
    ) -> Result<Vec<Entry>> {
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let key = rows::require_chat(&transaction, chat)?;
        let terms = rows::read_terms(&transaction, key)?;
        let current = rows::read_state(&transaction, key)?.newest.term;
        let written = terms.get(&term).filter(|_| term < current);
        let Some(written) = written else {
            return Err(Error::OlderTerm {
                given: term,
                current,
            });
        };
        let end = Mark {
            position: written.last,
            term,
        };
        let line = Line::ending_at(Some(end), &terms);
        let mut tail = Tail {
            transaction: &transaction,
            key,
            term,
            at,
            state: fold(&transaction, key, &line)?,
        };
        let entries = tail.push_all(events, bookmark)?;
        transaction.commit()?;
        writer.clear_deleted_text();
        Ok(entries)
    }

    /// Adds a prompt to the queue. Repeating it with the same content is safe,
    /// also after the agent accepted it or it was withdrawn.
    pub fn queue_prompt(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        prompt: &PromptQueued,
    ) -> Result<Queued> {
        self.write(chat, term, at, |tail| {
            for entry in tail.entries_about(prompt.prompt)? {
                if let Some(Event::PromptQueued(earlier)) = entry.read()? {
                    return if same_json(&earlier.content, &prompt.content)? {
                        Ok(Queued::AlreadyThere)
                    } else {
                        Err(Error::PromptIdInUse(prompt.prompt))
                    };
                }
            }

            tail.push(&prompt.clone().into()).map(Queued::New)
        })
    }

    /// Takes a prompt out of the queue, or gives up one whose turn was cut off.
    /// Repeating it is safe. Fails if the agent has the prompt or finished it.
    pub fn withdraw_prompt(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        prompt: PromptId,
    ) -> Result<Withdrawn> {
        self.write(chat, term, at, |tail| {
            let latest = tail.entries_about(prompt)?.pop();
            match latest.map(|entry| entry.read()).transpose()?.flatten() {
                Some(Event::PromptWithdrawn(_)) => return Ok(Withdrawn::AlreadyDone),
                Some(Event::PromptAccepted(_)) if !tail.state.was_interrupted(prompt) => {
                    return Err(Error::PromptAlreadyAccepted(prompt));
                }
                _ => {}
            }

            tail.push(
                &PromptWithdrawn {
                    prompt,
                    by: WithdrawnBy::Person,
                }
                .into(),
            )
            .map(Withdrawn::New)
        })
    }

    /// Deletes this machine's copy of a chat, and says whether there was one.
    /// The log does not remember deleted chats, so refusing to create one
    /// again is up to the ledger.
    ///
    /// Its text is also gone from the files, unless something is reading them
    /// at that moment. Then it goes with a later write.
    pub fn delete_chat(&self, chat: ChatId) -> Result<bool> {
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let Some(key) = rows::find_chat(&transaction, chat)? else {
            drop(transaction);
            writer.clear_deleted_text();
            return Ok(false);
        };
        rows::delete_chat(&transaction, key)?;
        transaction.commit()?;
        writer.followers.deleted(chat);
        writer.deleted_text_remains = !schema::clear_write_ahead_log(&writer.connection);
        Ok(true)
    }

    /// Reads at most `limit` entries, and fewer when they are large. Reading
    /// the newest entries does not read the ones before them.
    pub fn read(&self, chat: ChatId, from: FollowFrom, limit: usize) -> Result<Page> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            read_page(reader, key, &terms, &Line::main(&terms), from, limit)
        })
    }

    /// One entry of the chat, such as the one that holds a queued prompt.
    pub fn entry(&self, chat: ChatId, position: Position) -> Result<Option<Entry>> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let line = Line::main(&rows::read_terms(reader, key)?);
            entry_at(reader, key, &line, position)
        })
    }

    pub fn state(&self, chat: ChatId) -> Result<ChatState> {
        self.with_reader(|reader| rows::read_state(reader, rows::require_chat(reader, chat)?))
    }

    /// The last bookmark given to [`Log::append`]. It belongs to this machine
    /// and is never copied to another.
    pub fn bookmark(&self, chat: ChatId) -> Result<Option<RawJson>> {
        self.with_reader(|reader| rows::read_bookmark(reader, rows::require_chat(reader, chat)?))
    }

    /// The same as [`Log::state`], worked out from every entry instead of
    /// kept up to date. The two always agree.
    pub fn state_from_entries(&self, chat: ChatId) -> Result<ChatState> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            fold(reader, key, &Line::main(&rows::read_terms(reader, key)?))
        })
    }

    /// Chats that have all of `tags`, most recently active first.
    pub fn chats(&self, tags: &BTreeSet<Tag>) -> Result<Vec<(ChatId, ChatState)>> {
        let mut chats = self.with_reader(rows::read_states)?;
        chats.retain(|(_, state)| state.tags.is_superset(tags));
        chats.sort_by_key(|(chat, state)| std::cmp::Reverse((state.last_turn, *chat)));
        Ok(chats)
    }

    /// Follows a chat. Read what is there, then wait with
    /// [`Follower::changed`], giving it the end of the last page.
    pub fn follow(&self, chat: ChatId) -> Result<Follower> {
        let mut writer = lock(&self.writer);
        let key = rows::require_chat(&writer.connection, chat)?;
        let newest = rows::read_state(&writer.connection, key)?.newest;
        Ok(writer.followers.follow(chat, newest))
    }

    fn write<T>(
        &self,
        chat: ChatId,
        term: Term,
        at: Timestamp,
        change: impl FnOnce(&mut Tail) -> Result<T>,
    ) -> Result<T> {
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let key = rows::require_chat(&transaction, chat)?;
        let state = rows::read_state(&transaction, key)?;
        let before = state.newest;
        if term < before.term {
            return Err(Error::OlderTerm {
                given: term,
                current: before.term,
            });
        }

        let mut tail = Tail {
            transaction: &transaction,
            key,
            term,
            at,
            state,
        };
        let result = change(&mut tail)?;
        let state = tail.state;
        if state.newest != before {
            rows::write_state(&transaction, key, &state)?;
        }

        transaction.commit()?;
        writer.after_write(chat, Some(before), Some(state.newest));
        Ok(result)
    }

    /// Writes every chat as it is now to a new file that [`Log::open`] can open.
    /// Chats can be written meanwhile.
    pub fn copy_to(&self, path: &Path) -> Result<()> {
        drop(schema::open_private_file(path)?);
        let mut copy = Connection::open(path)?;
        self.with_reader(|reader| {
            let copying = Backup::new(reader, &mut copy)?;
            match copying.step(-1)? {
                StepResult::Done => Ok(()),
                step => Err(Error::Damaged(format!("the copy ended early: {step:?}"))),
            }
        })
    }

    pub(crate) fn with_reader<T>(&self, read: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let idle = lock(&self.idle_readers).pop();
        let mut reader = match idle {
            Some(reader) => reader,
            None => schema::connect(&self.path)?,
        };
        let snapshot = reader.transaction()?;
        let result = read(&snapshot);
        snapshot.finish()?;
        lock(&self.idle_readers).push(reader);
        result
    }
}

/// The end of one chat's log, while entries are added to it.
struct Tail<'a> {
    transaction: &'a Transaction<'a>,
    key: ChatKey,
    term: Term,
    at: Timestamp,
    state: ChatState,
}

impl Tail<'_> {
    fn push_all(&mut self, events: &[Event], bookmark: Option<&RawJson>) -> Result<Vec<Entry>> {
        if let Some(bookmark) = bookmark {
            rows::write_bookmark(self.transaction, self.key, bookmark)?;
        }

        events.iter().map(|event| self.push(event)).collect()
    }

    fn push(&mut self, event: &Event) -> Result<Entry> {
        self.state.check(event)?;
        if let Event::PromptQueued(queued) = event
            && !self.entries_about(queued.prompt)?.is_empty()
        {
            return Err(Error::PromptAlreadyQueued(queued.prompt));
        }

        let newest = self.state.newest;
        if self.term > newest.term {
            rows::insert_term(self.transaction, self.key, self.term, Some(newest))?;
        }

        let mark = Mark {
            position: newest.position.next(),
            term: self.term,
        };
        let entry = new_entry(mark, self.at, event)?;
        rows::insert_entry(self.transaction, self.key, &entry)?;
        self.state.apply(&entry);
        Ok(entry)
    }

    fn entries_about(&self, prompt: PromptId) -> Result<Vec<Entry>> {
        let terms = rows::read_terms(self.transaction, self.key)?;
        let line = Line::ending_at(Some(self.state.newest), &terms);
        rows::read_prompt_entries(self.transaction, self.key, &line, prompt)
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn begin_write(connection: &mut Connection) -> Result<Transaction<'_>> {
    Ok(connection.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

fn new_entry(mark: Mark, at: Timestamp, event: &Event) -> Result<Entry> {
    Ok(Entry {
        position: mark.position,
        term: mark.term,
        at,
        kind: event.kind().to_owned(),
        data: event.data()?,
    })
}

pub(crate) fn read_page(
    connection: &Connection,
    key: ChatKey,
    terms: &BTreeMap<Term, TermEntries>,
    line: &Line,
    from: FollowFrom,
    limit: usize,
) -> Result<Page> {
    let newest = line.tip().ok_or_else(empty_chat)?;
    let after = match from {
        FollowFrom::Start => None,
        FollowFrom::After(mark) if line.holds(mark) => Some(mark),
        FollowFrom::After(mark) => line.shared_with(mark, terms),
        FollowFrom::Newest(count) => {
            line.mark_at(Position(newest.position.0.saturating_sub(count.into())))
        }
    };
    let mut entries = Vec::new();
    let mut bytes = 0;
    if limit > 0 {
        let segments = line.after(after.map(|mark| mark.position));
        rows::visit_entries(connection, key, segments, |entry| {
            bytes += entry.data.as_str().len();
            entries.push(entry);
            entries.len() < limit && bytes < LARGEST_PAGE_BYTES
        })?;
    }

    Ok(Page {
        after,
        entries,
        newest,
    })
}

fn entry_at(
    connection: &Connection,
    key: ChatKey,
    line: &Line,
    position: Position,
) -> Result<Option<Entry>> {
    match line.mark_at(position) {
        Some(mark) => rows::read_entry(connection, key, mark),
        None => Ok(None),
    }
}

pub(crate) fn fold(connection: &Connection, key: ChatKey, line: &Line) -> Result<ChatState> {
    let first = entry_at(connection, key, line, Position::FIRST)?.ok_or_else(empty_chat)?;
    let mut state = ChatState::begin(&first)?;
    rows::visit_entries(
        connection,
        key,
        line.after(Some(Position::FIRST)),
        |entry| {
            state.apply(&entry);
            true
        },
    )?;
    Ok(state)
}

fn replace_outdated_states(connection: &mut Connection) -> Result<()> {
    let transaction = begin_write(connection)?;
    for key in rows::chats_with_outdated_state(&transaction)? {
        rows::find_prompts_again(&transaction, key)?;
        let line = Line::main(&rows::read_terms(&transaction, key)?);
        rows::write_state(&transaction, key, &fold(&transaction, key, &line)?)?;
    }

    transaction.commit()?;
    Ok(())
}

fn same_json(one: &RawJson, other: &RawJson) -> Result<bool> {
    Ok(one == other || one.read::<Value>()? == other.read::<Value>()?)
}

fn empty_chat() -> Error {
    Error::Damaged("a chat has no entries".to_owned())
}

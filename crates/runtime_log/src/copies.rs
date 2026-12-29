use std::{cmp::Ordering, collections::BTreeMap};

use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, Mark, Position, Term},
    log::Entry,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::{
    error::{Error, Result},
    line::{Line, Segment, TermEntries, first_after},
    log::{Log, Page, begin_write, fold, lock, read_page},
    rows::{self, ChatKey},
    sessions::accept_arrived_session,
    state::ChatState,
};

const LARGEST_BATCH_BYTES: usize = 8 * 1024 * 1024;
const BYTES_BESIDE_AN_ENTRYS_DATA: usize = 128;

/// Which entries of a chat a machine has: for each term, where it starts and
/// how far this copy goes. A machine without the chat holds nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "BTreeMap<Term, TermEntries>")]
pub struct Held(BTreeMap<Term, TermEntries>);

impl TryFrom<BTreeMap<Term, TermEntries>> for Held {
    type Error = Error;

    fn try_from(terms: BTreeMap<Term, TermEntries>) -> Result<Self> {
        let makes_sense = terms.iter().all(|(term, entries)| {
            entries.contains(entries.last) && entries.after.is_none_or(|after| after.term < *term)
        });
        if makes_sense {
            Ok(Self(terms))
        } else {
            Err(Error::BadBatch("a term continues from a later entry"))
        }
    }
}

impl Held {
    /// Whether the copy has this entry, and so everything before it.
    pub fn covers(&self, mark: Mark) -> bool {
        self.0
            .get(&mark.term)
            .is_some_and(|entries| entries.contains(mark.position))
    }

    /// The end of the chat as this copy has it.
    pub fn newest(&self) -> Option<Mark> {
        Line::main(&self.0).tip()
    }
}

/// Entries for a machine that lacks them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Batch {
    /// The newest term the sender knows of.
    pub term: Term,
    pub runs: Vec<Run>,
}

/// Entries of one term, without gaps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub term: Term,
    /// The entry the whole term continues from.
    pub after: Option<Mark>,
    pub entries: Vec<Entry>,
}

/// What an earlier owner wrote that is not part of the chat, because a later
/// owner continued from before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Branch {
    /// The last entry it shares with the chat.
    pub after: Option<Mark>,
    /// Its last entry, which also names the branch.
    pub newest: Mark,
}

impl Log {
    /// What this machine has of a chat, to tell a machine that may have more.
    pub fn held(&self, chat: ChatId) -> Result<Held> {
        self.with_reader(|reader| match rows::find_chat(reader, chat)? {
            Some(key) => rows::read_terms(reader, key).map(Held),
            None => Ok(Held::default()),
        })
    }

    /// The next entries to send to a machine that has `held`, or `None` if it
    /// lacks nothing. The chat itself goes first, then its branches.
    ///
    /// `term` is the newest one this machine knows from the ledger. Send
    /// again from the receiver's answer until nothing is missing.
    pub fn missing(&self, chat: ChatId, term: Term, held: &Held) -> Result<Option<Batch>> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            let segments = missing_segments(&terms, held)?;
            let mut runs: Vec<Run> = Vec::new();
            let mut bytes = 0;
            rows::visit_entries(reader, key, segments.into_iter(), |entry| {
                bytes += entry.data.as_str().len() + BYTES_BESIDE_AN_ENTRYS_DATA;
                add_to_runs(&mut runs, &terms, entry);
                bytes < LARGEST_BATCH_BYTES
            })?;
            Ok((!runs.is_empty()).then_some(Batch {
                term: newest_known(&terms, term),
                runs,
            }))
        })
    }

    /// Saves what another machine sent, and answers what this one has now.
    ///
    /// Entries that do not follow what is here are left out, so a batch may
    /// arrive late, twice or not at all.
    ///
    /// `current` is the chat's term in the ledger. Refuses a sender that has
    /// not heard of it, and one that names a later term: bring the ledger up to
    /// date and receive again.
    ///
    /// This creates a chat that is not here, also one that was deleted. Ask the
    /// ledger first, and let nothing delete the chat between that and this call.
    pub fn receive(&self, chat: ChatId, current: Term, batch: &Batch) -> Result<Held> {
        let mut writer = lock(&self.writer);
        let transaction = begin_write(&mut writer.connection)?;
        let mut key = rows::find_chat(&transaction, chat)?;
        let mut terms = match key {
            Some(key) => rows::read_terms(&transaction, key)?,
            None => BTreeMap::new(),
        };
        check_sender(batch.term, newest_known(&terms, current))?;
        let before = Line::main(&terms);
        for run in &batch.runs {
            check_run(run, batch.term)?;
            if !can_attach(run, &terms)? {
                continue;
            }

            let key = match key {
                Some(key) => key,
                None => {
                    let state = ChatState::begin(&run.entries[0]).map_err(|_| {
                        Error::BadBatch("this version cannot read how the chat begins")
                    })?;
                    *key.insert(rows::insert_chat(&transaction, chat, &state)?)
                }
            };
            save_run(&transaction, key, run, &mut terms)?;
        }

        let after = Line::main(&terms);
        if let Some(key) = key
            && before.tip() != after.tip()
        {
            let state = state_of_grown_line(&transaction, key, &before, &after)?;
            rows::write_state(&transaction, key, &state)?;
        }

        if let Some(key) = key {
            accept_arrived_session(&transaction, key, &terms)?;
        }

        transaction.commit()?;
        writer.after_write(chat, before.tip(), after.tip());
        Ok(Held(terms))
    }

    /// Everything saved for this chat that is not part of it, oldest first.
    pub fn branches(&self, chat: ChatId) -> Result<Vec<Branch>> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            let main = Line::main(&terms);
            let ends = terms.iter().map(|(term, entries)| Mark {
                position: entries.last,
                term: *term,
            });
            Ok(ends
                .filter(|end| !main.holds(*end))
                .filter(|end| !terms.values().any(|other| other.after == Some(*end)))
                .map(|newest| Branch {
                    after: main.shared_with(newest, &terms),
                    newest,
                })
                .collect())
        })
    }

    /// Reads the chat as it was for the owner that wrote `branch`, like
    /// [`Log::read`]. Start after [`Branch::after`] for only the extra entries.
    pub fn read_branch(
        &self,
        chat: ChatId,
        branch: Mark,
        from: FollowFrom,
        limit: usize,
    ) -> Result<Page> {
        self.with_reader(|reader| {
            let key = rows::require_chat(reader, chat)?;
            let terms = rows::read_terms(reader, key)?;
            if !Held(terms.clone()).covers(branch) {
                return Err(Error::EntryNotFound(branch));
            }

            let line = Line::ending_at(Some(branch), &terms);
            read_page(reader, key, &terms, &line, from, limit)
        })
    }
}

pub(crate) fn newest_known(terms: &BTreeMap<Term, TermEntries>, in_ledger: Term) -> Term {
    terms
        .last_key_value()
        .map_or(in_ledger, |(term, _)| in_ledger.max(*term))
}

pub(crate) fn check_sender(given: Term, current: Term) -> Result<()> {
    match given.cmp(&current) {
        Ordering::Less => Err(Error::OlderTerm { given, current }),
        Ordering::Equal => Ok(()),
        Ordering::Greater => Err(Error::NewerTerm { given, current }),
    }
}

fn missing_segments(terms: &BTreeMap<Term, TermEntries>, held: &Held) -> Result<Vec<Segment>> {
    let main = Line::main(terms);
    let on_main: Vec<Segment> = main.after(None).collect();
    let mut segments = on_main.clone();
    for (term, entries) in terms {
        let first = on_main
            .iter()
            .find(|segment| segment.term == *term)
            .map_or(first_after(entries.after), |segment| segment.last.next());
        segments.push(Segment {
            term: *term,
            first,
            last: entries.last,
        });
    }

    let mut missing = Vec::new();
    for segment in segments {
        let theirs = held.0.get(&segment.term);
        if let Some(theirs) = theirs
            && theirs.after != terms[&segment.term].after
        {
            return Err(Error::TwoWriters(segment.term));
        }

        let first = match theirs {
            Some(theirs) if theirs.last >= segment.last => continue,
            Some(theirs) => segment.first.max(theirs.last.next()),
            None => segment.first,
        };
        if first <= segment.last {
            missing.push(Segment { first, ..segment });
        }
    }

    Ok(missing)
}

fn add_to_runs(runs: &mut Vec<Run>, terms: &BTreeMap<Term, TermEntries>, entry: Entry) {
    if let Some(run) = runs.last_mut()
        && let Some(last) = run.entries.last()
        && last.term == entry.term
        && last.position.next() == entry.position
    {
        run.entries.push(entry);
        return;
    }

    runs.push(Run {
        term: entry.term,
        after: terms.get(&entry.term).and_then(|entries| entries.after),
        entries: vec![entry],
    });
}

fn check_run(run: &Run, newest_term: Term) -> Result<()> {
    let is_in_order = run
        .entries
        .windows(2)
        .all(|pair| pair[0].position.0.checked_add(1) == Some(pair[1].position.0));
    if run.entries.is_empty() {
        Err(Error::BadBatch("a run has no entries"))
    } else if run.entries.iter().any(|entry| entry.term != run.term) {
        Err(Error::BadBatch("a run has entries of another term"))
    } else if run.term > newest_term {
        Err(Error::BadBatch("a run is newer than the sender's term"))
    } else if run.after.is_some_and(|after| after.term >= run.term) {
        Err(Error::BadBatch("a term continues from a later one"))
    } else if !is_in_order {
        Err(Error::BadBatch("a run has a gap"))
    } else {
        Ok(())
    }
}

fn can_attach(run: &Run, terms: &BTreeMap<Term, TermEntries>) -> Result<bool> {
    let first = run.entries[0].position;
    if let Some(ours) = terms.get(&run.term) {
        return if ours.after == run.after {
            Ok((first_after(ours.after)..=ours.last.next()).contains(&first))
        } else {
            Err(Error::TwoWriters(run.term))
        };
    }

    match run.after {
        None if terms.is_empty() => Ok(first == Position::FIRST),
        None => Err(Error::TwoWriters(run.term)),
        Some(after) => {
            let has_parent = terms
                .get(&after.term)
                .is_some_and(|parent| parent.contains(after.position));
            Ok(has_parent && first == after.position.next())
        }
    }
}

fn save_run(
    connection: &Connection,
    key: ChatKey,
    run: &Run,
    terms: &mut BTreeMap<Term, TermEntries>,
) -> Result<()> {
    let already_here = terms.get(&run.term).map(|entries| entries.last);
    if already_here.is_none() {
        rows::insert_term(connection, key, run.term, run.after)?;
    }

    let mut last = already_here;
    for entry in &run.entries {
        if already_here.is_some_and(|last| entry.position <= last) {
            if rows::read_entry(connection, key, entry.mark())?.as_ref() != Some(entry) {
                return Err(Error::TwoWriters(run.term));
            }
        } else {
            rows::insert_entry(connection, key, entry)?;
            last = Some(entry.position);
        }
    }

    if let Some(last) = last {
        terms.insert(
            run.term,
            TermEntries {
                after: run.after,
                last,
            },
        );
    }

    Ok(())
}

fn state_of_grown_line(
    connection: &Connection,
    key: ChatKey,
    before: &Line,
    after: &Line,
) -> Result<ChatState> {
    let continues_from = before.tip().filter(|tip| after.holds(*tip));
    let Some(tip) = continues_from else {
        return fold(connection, key, after);
    };
    let mut state = rows::read_state(connection, key)?;
    rows::visit_entries(connection, key, after.after(Some(tip.position)), |entry| {
        state.apply(&entry);
        true
    })?;
    Ok(state)
}

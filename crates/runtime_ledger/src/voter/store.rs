use std::{
    collections::BTreeMap,
    fmt::Debug,
    fs::{File, TryLockError},
    io,
    ops::{Bound, RangeBounds},
    path::Path,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use futures_util::{Stream, StreamExt};
use openraft::{
    EntryPayload, OptionalSend,
    storage::{
        EntryResponder, IOFlushed, LogState, RaftLogReader, RaftLogStorage, RaftSnapshotBuilder,
        RaftStateMachine,
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{mpsc, watch};

use super::{
    types::{
        Entry, LogId, Row, RowId, Sealed, Snapshot, SnapshotMeta, StoredMembership, Types, Vote,
        Write,
    },
    writer::{Writer, Writes},
};

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS meta (name TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS log (position INTEGER PRIMARY KEY, entry TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS row (id BLOB PRIMARY KEY, value BLOB NOT NULL) WITHOUT ROWID;
";

const VOTE: &str = "vote";
const PURGED: &str = "purged";
const APPLIED: &str = "applied";
const MEMBERSHIP: &str = "membership";

/// The log and the newest value of every row, in one SQLite file. Reading
/// never waits for the disk to take a write.
#[derive(Clone)]
pub struct Store {
    /// Closes before the writer does.
    reading: Arc<Mutex<Connection>>,
    writer: Writer,
    /// Entries of the log that are on their way to the disk.
    unwritten: Arc<Mutex<BTreeMap<u64, Entry>>>,
    applied: Arc<watch::Sender<Option<LogId>>>,
    follower: Arc<Mutex<Option<mpsc::UnboundedSender<Applied>>>>,
}

/// A log entry that the rows now include, and what it wrote.
pub struct Applied {
    pub at: LogId,
    pub writes: Vec<Write>,
}

type Followed = (Option<LogId>, Vec<Row>, mpsc::UnboundedReceiver<Applied>);

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> io::Error {
    io::Error::other(error)
}

fn get<T: DeserializeOwned>(database: &Connection, name: &str) -> io::Result<Option<T>> {
    let text: Option<String> = database
        .query_row("SELECT value FROM meta WHERE name = ?1", [name], |row| {
            row.get(0)
        })
        .optional()
        .map_err(failed)?;
    text.map(|text| serde_json::from_str(&text).map_err(failed))
        .transpose()
}

fn put<T: Serialize>(database: &Connection, name: &str, value: &T) -> io::Result<()> {
    let text = serde_json::to_string(value).map_err(failed)?;
    database
        .execute(
            "INSERT OR REPLACE INTO meta (name, value) VALUES (?1, ?2)",
            params![name, text],
        )
        .map_err(failed)?;
    Ok(())
}

fn write_row(database: &Connection, id: &RowId, value: Option<&Sealed>) -> io::Result<()> {
    match value {
        Some(value) => database.execute(
            "INSERT OR REPLACE INTO row (id, value) VALUES (?1, ?2)",
            params![id.0, value.0],
        ),
        None => database.execute("DELETE FROM row WHERE id = ?1", [id.0]),
    }
    .map_err(failed)?;
    Ok(())
}

fn read_rows(database: &Connection) -> io::Result<Vec<Row>> {
    let mut statement = database
        .prepare_cached("SELECT id, value FROM row ORDER BY id")
        .map_err(failed)?;
    let rows = statement
        .query_map([], |row| {
            Ok(Row {
                id: RowId(row.get(0)?),
                value: Sealed(row.get(1)?),
            })
        })
        .map_err(failed)?;
    rows.collect::<Result<_, _>>().map_err(failed)
}

fn snapshot(database: &Connection, rows: Vec<Row>) -> io::Result<Snapshot> {
    Ok(Snapshot {
        meta: SnapshotMeta {
            last_log_id: get(database, APPLIED)?,
            last_membership: get(database, MEMBERSHIP)?.unwrap_or_default(),
        },
        snapshot: rows,
    })
}

fn in_transaction<T>(
    database: &mut Connection,
    work: impl FnOnce(&Connection) -> io::Result<T>,
) -> io::Result<T> {
    let transaction = database.transaction().map_err(failed)?;
    let result = work(&transaction)?;
    transaction.commit().map_err(failed)?;
    Ok(result)
}

/// Fails while anyone else has the file open.
fn open_alone(path: &Path) -> io::Result<(Connection, File)> {
    let only_user = File::create(path.with_added_extension("lock"))?;
    only_user.try_lock().map_err(|error| match error {
        TryLockError::Error(error) => error,
        TryLockError::WouldBlock => {
            io::Error::new(io::ErrorKind::ResourceBusy, "its file is already in use")
        }
    })?;
    let database = Connection::open(path).map_err(failed)?;
    for (name, value) in [
        ("journal_mode", "WAL"),
        ("synchronous", "FULL"),
        ("secure_delete", "ON"),
    ] {
        database
            .pragma_update_and_check(None, name, value, |_| Ok(()))
            .optional()
            .map_err(failed)?;
    }

    database.execute_batch(SCHEMA).map_err(failed)?;
    Ok((database, only_user))
}

fn applied_rows(database: &Connection) -> io::Result<(Option<LogId>, Vec<Row>)> {
    Ok((get(database, APPLIED)?, read_rows(database)?))
}

/// Every row of a file that nobody uses, and the last log entry they include.
pub fn rows_of(path: &Path) -> io::Result<(Option<LogId>, Vec<Row>)> {
    let (mut database, _only_user) = open_alone(path)?;
    in_transaction(&mut database, applied_rows)
}

impl Store {
    /// Has to be called in a tokio runtime, which does the writing.
    pub fn open(path: &Path) -> io::Result<Self> {
        let (database, only_user) = open_alone(path)?;
        let reading = Connection::open(path).map_err(failed)?;
        reading
            .pragma_update(None, "query_only", "ON")
            .map_err(failed)?;
        let applied = Arc::new(watch::Sender::new(get(&database, APPLIED)?));
        Ok(Self {
            reading: Arc::new(Mutex::new(reading)),
            writer: Writer::start(database, (only_user, applied.clone())),
            unwritten: Arc::default(),
            applied,
            follower: Arc::default(),
        })
    }

    pub fn writes(&self) -> watch::Receiver<Writes> {
        self.writer.writes()
    }

    #[cfg(test)]
    pub fn disk(&self) -> &super::writer::slow::Disk {
        &self.writer.disk
    }

    /// Every row, and the last log entry they include.
    pub fn rows(&self) -> io::Result<(Option<LogId>, Vec<Row>)> {
        in_transaction(&mut self.reading(), applied_rows)
    }

    /// What [`Store::rows`] gives, and then each entry as it is applied. It can
    /// repeat entries that the rows include. It ends when all rows are replaced
    /// at once, or somebody else follows.
    pub fn follow(&self) -> io::Result<Followed> {
        let mut follower = self.follower();
        let (applied, rows) = self.rows()?;
        let (sender, entries) = mpsc::unbounded_channel();
        *follower = Some(sender);
        Ok((applied, rows, entries))
    }

    /// Writes the rows, without the log, to a new file.
    pub fn copy_to(&self, path: &Path) -> io::Result<Option<LogId>> {
        let (applied, rows) = self.rows()?;
        let (mut copy, _only_user) = open_alone(path)?;
        in_transaction(&mut copy, |database| {
            for row in &rows {
                write_row(database, &row.id, Some(&row.value))?;
            }

            put(database, APPLIED, &applied)
        })?;
        Ok(applied)
    }

    /// The last log entry the rows include. Closes once nothing uses the file.
    pub fn applied(&self) -> watch::Receiver<Option<LogId>> {
        self.applied.subscribe()
    }

    fn follower(&self) -> MutexGuard<'_, Option<mpsc::UnboundedSender<Applied>>> {
        self.follower.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reading(&self) -> MutexGuard<'_, Connection> {
        self.reading.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn unwritten(&self) -> MutexGuard<'_, BTreeMap<u64, Entry>> {
        lock(&self.unwritten)
    }

    /// Removes old values from the write-ahead file. Does nothing while another
    /// program reads the ledger.
    pub async fn empty_write_ahead_file(&self) -> io::Result<()> {
        let emptied = self.writer.attempt(|database| {
            database
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .map_err(failed)
        });
        emptied.await
    }
}

fn lock(unwritten: &Mutex<BTreeMap<u64, Entry>>) -> MutexGuard<'_, BTreeMap<u64, Entry>> {
    unwritten.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RaftLogReader<Types> for Store {
    async fn try_get_log_entries<R: RangeBounds<u64> + Clone + Debug + OptionalSend>(
        &mut self,
        range: R,
    ) -> io::Result<Vec<Entry>> {
        let from = match range.start_bound() {
            Bound::Included(from) => *from,
            Bound::Excluded(before) => before + 1,
            Bound::Unbounded => 0,
        };
        let before = match range.end_bound() {
            Bound::Included(last) => last + 1,
            Bound::Excluded(before) => *before,
            Bound::Unbounded => i64::MAX as u64,
        };
        let unwritten: Vec<_> = self
            .unwritten()
            .range(from..before.max(from))
            .map(|(index, entry)| (*index, entry.clone()))
            .collect();
        let database = self.reading();
        let mut statement = database
            .prepare_cached(
                "SELECT entry FROM log WHERE position >= ?1 AND position < ?2 ORDER BY position",
            )
            .map_err(failed)?;
        let texts = statement
            .query_map([from as i64, before as i64], |row| row.get::<_, String>(0))
            .map_err(failed)?;
        let mut entries = BTreeMap::new();
        for text in texts {
            let entry: Entry = serde_json::from_str(&text.map_err(failed)?).map_err(failed)?;
            entries.insert(entry.log_id.index, entry);
        }

        entries.extend(unwritten);
        Ok(entries.into_values().collect())
    }

    async fn read_vote(&mut self) -> io::Result<Option<Vote>> {
        get(&self.reading(), VOTE)
    }
}

impl RaftLogStorage<Types> for Store {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> io::Result<LogState<Types>> {
        let database = self.reading();
        let last_purged_log_id: Option<LogId> = get(&database, PURGED)?;
        let last: Option<String> = database
            .query_row(
                "SELECT entry FROM log ORDER BY position DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(failed)?;
        let last_log_id = match last {
            Some(text) => Some(serde_json::from_str::<Entry>(&text).map_err(failed)?.log_id),
            None => last_purged_log_id,
        };
        Ok(LogState {
            last_purged_log_id,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self {
        self.clone()
    }

    async fn save_vote(&mut self, vote: &Vote) -> io::Result<()> {
        let vote = vote.clone();
        let saved = self
            .writer
            .write(move |database| put(database, VOTE, &vote));
        saved.await
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<Types>) -> io::Result<()>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        let entries: Vec<_> = entries.into_iter().collect();
        let arrived = entries.iter();
        let arrived = arrived.map(|entry| (entry.log_id.index, entry.clone()));
        self.unwritten().extend(arrived);

        let ids: Vec<_> = entries.iter().map(|entry| entry.log_id).collect();
        let unwritten = self.unwritten.clone();
        let write = move |database: &mut Connection| {
            in_transaction(database, |database| {
                for entry in &entries {
                    let text = serde_json::to_string(entry).map_err(failed)?;
                    database
                        .execute(
                            "INSERT OR REPLACE INTO log (position, entry) VALUES (?1, ?2)",
                            params![entry.log_id.index as i64, text],
                        )
                        .map_err(failed)?;
                }

                Ok(())
            })
        };
        self.writer.begin(write, move |result| {
            if result.is_ok() {
                let mut unwritten = lock(&unwritten);
                for id in ids {
                    if unwritten.get(&id.index).is_some_and(|it| it.log_id == id) {
                        unwritten.remove(&id.index);
                    }
                }
            }

            callback.io_completed(result);
        });
        Ok(())
    }

    async fn truncate_after(&mut self, last: Option<LogId>) -> io::Result<()> {
        self.unwritten()
            .retain(|index, _| last.is_some_and(|last| *index <= last.index));
        let last = last.map_or(-1, |last| last.index as i64);
        let truncated = self.writer.write(move |database| {
            database
                .execute("DELETE FROM log WHERE position > ?1", [last])
                .map_err(failed)?;
            Ok(())
        });
        truncated.await
    }

    /// Returns at once. What it removes is already in the rows on the disk, and
    /// if a stop loses it or it fails, nothing after it has been written either.
    async fn purge(&mut self, last: LogId) -> io::Result<()> {
        let purge = move |database: &mut Connection| {
            in_transaction(database, |database| {
                put(database, PURGED, &last)?;
                database
                    .execute("DELETE FROM log WHERE position <= ?1", [last.index as i64])
                    .map_err(failed)?;
                Ok(())
            })
        };
        self.writer.begin(purge, drop);
        Ok(())
    }
}

impl RaftSnapshotBuilder<Types> for Store {
    type SnapshotData = Vec<Row>;

    /// Without the rows: openraft only keeps the place, and reads the rows
    /// with `get_current_snapshot` when another voter needs them.
    async fn build_snapshot(&mut self) -> io::Result<Snapshot> {
        in_transaction(&mut self.reading(), |database| {
            snapshot(database, Vec::new())
        })
    }
}

impl RaftStateMachine<Types> for Store {
    type SnapshotData = Vec<Row>;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<(Option<LogId>, StoredMembership)> {
        let database = self.reading();
        Ok((
            get(&database, APPLIED)?,
            get(&database, MEMBERSHIP)?.unwrap_or_default(),
        ))
    }

    async fn apply<S>(&mut self, mut entries: S) -> io::Result<()>
    where
        S: Stream<Item = io::Result<EntryResponder<Types>>> + Unpin + OptionalSend,
    {
        while let Some(next) = entries.next().await {
            let (entry, responder) = next?;
            let applying = entry.clone();
            let apply = move |database: &mut Connection| {
                in_transaction(database, |database| {
                    match &applying.payload {
                        EntryPayload::Blank => {}
                        EntryPayload::Normal(change) => {
                            for write in &change.writes {
                                write_row(database, &write.id, write.value.as_ref())?;
                            }
                        }
                        EntryPayload::Membership(membership) => put(
                            database,
                            MEMBERSHIP,
                            &StoredMembership::new(Some(applying.log_id), membership.clone()),
                        )?,
                    }
                    put(database, APPLIED, &applying.log_id)
                })
            };
            self.writer.write(apply).await?;
            if let Some(follower) = &*self.follower() {
                let writes = match entry.payload {
                    EntryPayload::Normal(change) => change.writes,
                    EntryPayload::Blank | EntryPayload::Membership(_) => Vec::new(),
                };
                let at = entry.log_id;
                let _ = follower.send(Applied { at, writes });
            }

            self.applied.send_replace(Some(entry.log_id));
            if let Some(responder) = responder {
                responder.send(());
            }
        }

        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self {
        self.clone()
    }

    async fn install_snapshot(&mut self, meta: &SnapshotMeta, rows: Vec<Row>) -> io::Result<()> {
        let last = meta.last_log_id;
        let meta = meta.clone();
        let install = move |database: &mut Connection| {
            in_transaction(database, |database| {
                database.execute("DELETE FROM row", []).map_err(failed)?;
                for row in &rows {
                    write_row(database, &row.id, Some(&row.value))?;
                }

                put(database, MEMBERSHIP, &meta.last_membership)?;
                put(database, APPLIED, &meta.last_log_id)
            })
        };
        self.writer.write(install).await?;
        *self.follower() = None;
        self.applied.send_replace(last);
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<Snapshot>> {
        let snapshot = in_transaction(&mut self.reading(), |database| {
            snapshot(database, read_rows(database)?)
        })?;
        Ok(snapshot.meta.last_log_id.is_some().then_some(snapshot))
    }
}

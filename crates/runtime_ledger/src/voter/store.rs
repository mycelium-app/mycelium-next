use std::{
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
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{mpsc, watch};

use super::types::{
    Entry, LogId, Row, RowId, Sealed, Snapshot, SnapshotMeta, StoredMembership, Types, Vote, Write,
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

/// The log and the newest value of every row, in one SQLite file.
#[derive(Clone)]
pub struct Store {
    database: Arc<Mutex<Connection>>,
    _only_user: Arc<File>,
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

impl Store {
    pub fn open(path: &Path) -> io::Result<Self> {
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
        let applied = get(&database, APPLIED)?;
        Ok(Self {
            database: Arc::new(Mutex::new(database)),
            _only_user: Arc::new(only_user),
            applied: Arc::new(watch::Sender::new(applied)),
            follower: Arc::default(),
        })
    }

    /// Every row, and the last log entry they include.
    pub fn rows(&self) -> io::Result<(Option<LogId>, Vec<Row>)> {
        self.in_transaction(|database| Ok((get(database, APPLIED)?, read_rows(database)?)))
    }

    /// What [`Store::rows`] gives, and then each entry as it is applied. It can
    /// repeat entries that the rows include. It ends when all rows are replaced
    /// at once, or somebody else follows.
    pub fn follow(&self) -> io::Result<Followed> {
        self.in_transaction(|database| {
            let (applied, rows) = (get(database, APPLIED)?, read_rows(database)?);
            let (sender, entries) = mpsc::unbounded_channel();
            *self.follower() = Some(sender);
            Ok((applied, rows, entries))
        })
    }

    /// Writes the rows, without the log, to a new file.
    pub fn copy_to(&self, path: &Path) -> io::Result<Option<LogId>> {
        let (applied, rows) = self.rows()?;
        Self::open(path)?.in_transaction(|database| {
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

    fn lock(&self) -> MutexGuard<'_, Connection> {
        self.database.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn in_transaction<T>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut database = self.lock();
        let transaction = database.transaction().map_err(failed)?;
        let result = work(&transaction)?;
        transaction.commit().map_err(failed)?;
        Ok(result)
    }

    /// Removes old values from the write-ahead file. Does nothing while another
    /// program reads the ledger.
    pub fn empty_write_ahead_file(&self) -> io::Result<()> {
        self.lock()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(failed)
    }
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
        let database = self.lock();
        let mut statement = database
            .prepare_cached(
                "SELECT entry FROM log WHERE position >= ?1 AND position < ?2 ORDER BY position",
            )
            .map_err(failed)?;
        let texts = statement
            .query_map([from as i64, before as i64], |row| row.get::<_, String>(0))
            .map_err(failed)?;
        texts
            .map(|text| serde_json::from_str(&text.map_err(failed)?).map_err(failed))
            .collect()
    }

    async fn read_vote(&mut self) -> io::Result<Option<Vote>> {
        get(&self.lock(), VOTE)
    }
}

impl RaftLogStorage<Types> for Store {
    type LogReader = Self;

    async fn get_log_state(&mut self) -> io::Result<LogState<Types>> {
        let database = self.lock();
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
        put(&self.lock(), VOTE, vote)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<Types>) -> io::Result<()>
    where
        I: IntoIterator<Item = Entry> + OptionalSend,
        I::IntoIter: OptionalSend,
    {
        self.in_transaction(|database| {
            for entry in entries {
                let text = serde_json::to_string(&entry).map_err(failed)?;
                database
                    .execute(
                        "INSERT OR REPLACE INTO log (position, entry) VALUES (?1, ?2)",
                        params![entry.log_id.index as i64, text],
                    )
                    .map_err(failed)?;
            }

            Ok(())
        })?;
        callback.io_completed(Ok(()));
        Ok(())
    }

    async fn truncate_after(&mut self, last: Option<LogId>) -> io::Result<()> {
        let last = last.map_or(-1, |last| last.index as i64);
        self.lock()
            .execute("DELETE FROM log WHERE position > ?1", [last])
            .map_err(failed)?;
        Ok(())
    }

    async fn purge(&mut self, last: LogId) -> io::Result<()> {
        self.in_transaction(|database| {
            put(database, PURGED, &last)?;
            database
                .execute("DELETE FROM log WHERE position <= ?1", [last.index as i64])
                .map_err(failed)?;
            Ok(())
        })
    }
}

impl RaftSnapshotBuilder<Types> for Store {
    type SnapshotData = Vec<Row>;

    /// Without the rows: openraft only keeps the place, and reads the rows
    /// with `get_current_snapshot` when another voter needs them.
    async fn build_snapshot(&mut self) -> io::Result<Snapshot> {
        self.in_transaction(|database| snapshot(database, Vec::new()))
    }
}

impl RaftStateMachine<Types> for Store {
    type SnapshotData = Vec<Row>;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<(Option<LogId>, StoredMembership)> {
        let database = self.lock();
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
            self.in_transaction(|database| {
                match &entry.payload {
                    EntryPayload::Blank => {}
                    EntryPayload::Normal(change) => {
                        for write in &change.writes {
                            write_row(database, &write.id, write.value.as_ref())?;
                        }
                    }
                    EntryPayload::Membership(membership) => put(
                        database,
                        MEMBERSHIP,
                        &StoredMembership::new(Some(entry.log_id), membership.clone()),
                    )?,
                }
                put(database, APPLIED, &entry.log_id)
            })?;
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
        self.in_transaction(|database| {
            database.execute("DELETE FROM row", []).map_err(failed)?;
            for row in &rows {
                write_row(database, &row.id, Some(&row.value))?;
            }

            put(database, MEMBERSHIP, &meta.last_membership)?;
            put(database, APPLIED, &meta.last_log_id)
        })?;
        *self.follower() = None;
        self.applied.send_replace(meta.last_log_id);
        Ok(())
    }

    async fn get_current_snapshot(&mut self) -> io::Result<Option<Snapshot>> {
        let snapshot = self.in_transaction(|database| snapshot(database, read_rows(database)?))?;
        Ok(snapshot.meta.last_log_id.is_some().then_some(snapshot))
    }
}

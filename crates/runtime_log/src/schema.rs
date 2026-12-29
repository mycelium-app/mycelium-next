use std::{
    fs::{File, OpenOptions, TryLockError},
    path::Path,
    time::Duration,
};

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{Error, Result};

/// One step each. A step that has shipped is never edited, only followed by another.
const MIGRATIONS: &[&str] = &[
    include_str!("migrations/1_chats_and_entries.sql"),
    include_str!("migrations/2_session_copies.sql"),
];

const LONGEST_WAIT_FOR_ANOTHER_WRITER: Duration = Duration::from_secs(10);

/// Held by whoever uses the log, and released when the file is dropped or its
/// process ends in any way.
pub fn lock_for_one_user(path: &Path) -> Result<File> {
    let file = open_private_file(&path.with_added_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::InUse),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub fn open_private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok(options.open(path)?)
}

pub fn connect(path: &Path) -> Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(LONGEST_WAIT_FOR_ANOTHER_WRITER)?;
    connection.execute_batch(
        "PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA secure_delete = ON;",
    )?;
    connection.set_prepared_statement_cache_capacity(64);
    Ok(connection)
}

pub fn migrate(connection: &mut Connection) -> Result<()> {
    let mode: String = connection.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    if mode != "wal" {
        return Err(Error::Damaged(format!(
            "the database is in {mode} mode, and this disk does not support WAL"
        )));
    }

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let found: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
    if found > known {
        return Err(Error::NewerFormat { found, known });
    }

    for (version, migration) in (1..).zip(MIGRATIONS) {
        if version > found {
            transaction.execute_batch(migration)?;
            transaction.pragma_update(None, "user_version", version)?;
        }
    }

    transaction.commit()?;
    Ok(())
}

/// Removes what was deleted from the write-ahead log too, and says whether it
/// could. It cannot while a reader still needs that file.
pub fn clear_write_ahead_log(connection: &Connection) -> bool {
    let without_waiting = connection.busy_timeout(Duration::ZERO);
    let was_blocked = connection.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, bool>(0)
    });
    let waits_again = connection.busy_timeout(LONGEST_WAIT_FOR_ANOTHER_WRITER);
    without_waiting.is_ok() && waits_again.is_ok() && matches!(was_blocked, Ok(false))
}

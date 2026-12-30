use std::{
    fs::{self, OpenOptions},
    io,
    path::Path,
    time::Duration,
};

use rusqlite::{Connection, TransactionBehavior};

use crate::error::{Error, Result};

/// Goes up whenever the same entries would be indexed or stored differently. A
/// file of another version is deleted and built again.
const VERSION: i64 = 1;

/// Opens the index, or an empty one in place of a file that this version
/// cannot use.
pub fn open(path: &Path) -> Result<Connection> {
    match open_as_it_is(path) {
        Err(Error::Damaged) => {
            delete(path)?;
            open_as_it_is(path)
        }
        opened => opened,
    }
}

pub fn delete(path: &Path) -> Result<()> {
    let mut journal = path.as_os_str().to_owned();
    journal.push("-journal");
    for file in [Path::new(&journal), path] {
        match fs::remove_file(file) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }

    Ok(())
}

fn open_as_it_is(path: &Path) -> Result<Connection> {
    create_private(path)?;

    let mut connection = Connection::open(path)?;
    connection.busy_timeout(Duration::ZERO)?;
    connection.execute_batch(
        "PRAGMA locking_mode = EXCLUSIVE;
         PRAGMA journal_mode = TRUNCATE;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA secure_delete = ON;",
    )?;
    connection.set_prepared_statement_cache_capacity(32);

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Exclusive)?;
    let version: i64 = transaction.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let is_empty: bool =
        transaction.query_row("SELECT count(*) = 0 FROM sqlite_schema", [], |row| {
            row.get(0)
        })?;
    if is_empty {
        transaction.execute_batch(include_str!("schema.sql"))?;
        transaction.pragma_update(None, "user_version", VERSION)?;
    } else if version != VERSION {
        return Err(Error::Damaged);
    }

    transaction.commit()?;
    Ok(connection)
}

/// Creates the file if there is none. It never opens one that exists: on Unix,
/// closing it would end the locks that this process already has on it.
fn create_private(path: &Path) -> Result<()> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error.into()),
        _ => Ok(()),
    }
}

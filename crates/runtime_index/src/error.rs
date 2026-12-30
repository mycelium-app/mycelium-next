use rusqlite::ErrorCode;

pub type Result<T> = std::result::Result<T, Error>;

/// A call that returns an error has changed nothing, except for
/// [`Error::Damaged`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("another process or Index already uses this index")]
    InUse,
    /// Add every chat again, from its start.
    #[error("the index was damaged, and was emptied")]
    Damaged,
    #[error("could not use the index's database: {0}")]
    Storage(rusqlite::Error),
    #[error("could not create or delete the index's file: {0}")]
    File(#[from] std::io::Error),
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::Error::{
            FromSqlConversionFailure, IntegralValueOutOfRange, InvalidColumnType, Utf8Error,
        };

        let is_unreadable = matches!(
            error,
            FromSqlConversionFailure(..)
                | IntegralValueOutOfRange(..)
                | InvalidColumnType(..)
                | Utf8Error(..)
        );
        if is_unreadable {
            return Self::Damaged;
        }

        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Damaged,
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::InUse,
            _ => Self::Storage(error),
        }
    }
}

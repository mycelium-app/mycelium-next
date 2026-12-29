//! Backs up a folder to a restic repository, and restores from one.

mod error;
mod repository;
mod restic;
pub mod schedule;
mod snapshots;
mod storage;

pub use error::Error;
pub use repository::{KeyId, Repository};
pub use snapshots::{Origin, Saved, newest_of_each};
pub use storage::check_address;

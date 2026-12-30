//! Finds text in the chats that this machine holds.
//!
//! The index is a file of its own and holds nothing that the logs do not, so
//! it can be deleted at any time. Every call blocks on the disk, so call it
//! from a thread that may wait.

mod error;
mod extract;
mod file;
mod index;
mod said;
mod writing;

pub use error::{Error, Result};
pub use index::{Among, Index};

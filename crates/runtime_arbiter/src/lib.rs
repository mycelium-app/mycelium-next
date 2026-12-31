//! The third vote of a network, for a small server. It stores the ledger and
//! cannot read it.

mod folder;
mod join;
mod serve;
mod updates;

pub use folder::{Folder, FolderError, Joined};
pub use join::{JoinFailed, confirm, find};
pub use serve::serve;

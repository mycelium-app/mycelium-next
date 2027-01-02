//! Each chat's append-only log, on this machine's disk.
//!
//! Every call blocks on the disk, so call it from a thread that may wait. The
//! exception is [`Follower::changed`], which is async and touches no disk.

mod acp;
mod copies;
mod error;
mod follow;
mod line;
mod log;
mod part;
mod rows;
mod schema;
mod sessions;
mod state;

pub use copies::{Batch, Branch, Held, Run};
pub use error::{Error, Result};
pub use follow::{Change, Follower};
pub use line::TermEntries;
pub use log::{Created, Log, Page, Queued, Withdrawn};
pub use part::NewestPart;
pub use sessions::{
    Chunk, ChunkId, FileOutline, HeldSession, SessionBatch, SessionCopy, SessionFile,
    SessionOutline, SessionSaved,
};
pub use state::{
    ChatState, CurrentSession, Interrupted, OpenRequest, OpenToolCall, QueuedPrompt, StartedAgent,
    Turn,
};

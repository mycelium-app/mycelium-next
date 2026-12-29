//! Starts one process that outlives whoever started it, records its input and
//! output, and lets a client leave and come back without missing a line.
//!
//! [`Keeper`] is the client. The program itself is `runtime_keeper`.

mod client;
mod connection;
mod frame;
mod guard;
mod hold;
mod journal;
mod launch;
mod moment;
mod process;
pub mod program;
mod protocol;
mod tree;

pub use client::{
    AttachError, Attachment, Disconnected, Entry, Event, Keeper, Receiver, SendError, Sender,
    StartError,
};
pub use frame::MAX_LINE_BYTES;
pub use launch::{Launch, StartFailure};
pub use moment::{Deadline, Moment};
pub use protocol::{Cause, Ended, EntryKind, Exit};

use serde::{Deserialize, Serialize};

use crate::moment::Deadline;

pub(crate) const VERSION: u16 = 1;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum ToClient {
    Keeper {
        version: u16,
    },
    Attached {
        last: u64,
        last_input: u64,
    },
    Trimmed {
        oldest_after: u64,
    },
    Ahead {
        last: u64,
    },
    /// The body is the line, or the end of standard error for `Ended`.
    Entry {
        number: u64,
        kind: EntryKind,
    },
    /// The body is the end of standard error so far.
    Stderr,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum ToKeeper {
    Attach {
        after: u64,
    },
    /// The body is the line.
    Send {
        number: u64,
    },
    Saved {
        through: u64,
    },
    Deadline(Option<Deadline>),
    Stop {
        grace_milliseconds: u64,
    },
    Stderr,
}

/// What a journal entry records.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    /// A process started. Entries of an earlier process may come before it.
    Started,
    /// A line from standard output, without its newline.
    Output {
        /// False when the process ended before it wrote the newline.
        complete: bool,
    },
    /// A line accepted for standard input, without its newline. The process may
    /// still end before it reads the line.
    Input {
        /// The number the client gave it.
        number: u64,
    },
    Paused,
    Resumed,
    /// The process and everything it started is gone. The entry's bytes are
    /// the end of its standard error.
    Ended(Ended),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    /// Missing only when the keeper was killed and could not see it.
    pub exit: Option<Exit>,
    pub cause: Cause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exit {
    Code(i32),
    Signal(i32),
}

/// Why a process ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cause {
    /// It ended by itself, or something other than the keeper ended it. Also
    /// when it closed its standard input, was sent a line it could not get, and
    /// had to be killed because it did not end soon after.
    Itself,
    /// A client asked for it.
    Stop,
    /// It was not told to carry on in time.
    Deadline,
    /// The journal could not be written, for example because the disk is full.
    /// Output after the last entry is lost.
    Journal { error: String },
    /// It wrote a line longer than [`MAX_LINE_BYTES`](crate::MAX_LINE_BYTES).
    LineTooLong,
    /// The keeper was told to stop.
    KeeperStopped,
    /// The keeper was killed, or the machine went down.
    KeeperLost,
}

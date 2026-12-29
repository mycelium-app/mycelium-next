use std::{ffi::OsString, path::PathBuf, time::Duration};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::moment::Deadline;

/// What to start, and where to keep it.
#[derive(Clone, Debug)]
pub struct Launch {
    /// The keeper's own folder. It holds one process at a time. Starting again
    /// in the same folder continues its journal and its numbers.
    pub folder: PathBuf,
    /// An absolute path, or a name found through `PATH` in `environment`.
    pub program: OsString,
    pub arguments: Vec<OsString>,
    /// Where the process runs. An absolute path.
    pub working_folder: PathBuf,
    /// The whole environment of the process. Nothing else is inherited.
    pub environment: Vec<(OsString, OsString)>,
    /// Without one, the process is never paused. If it has already passed, the
    /// process does not start.
    pub deadline: Option<Deadline>,
    /// How long to wait for the previous keeper of this folder to finish before
    /// giving up with [`StartFailure::AlreadyRunning`].
    pub wait_for_previous: Duration,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Job {
    pub folder: OsString,
    pub wait_for_previous: Duration,
    pub process: Option<ProcessToStart>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ProcessToStart {
    pub program: OsString,
    pub arguments: Vec<OsString>,
    pub working_folder: OsString,
    pub environment: Vec<(OsString, OsString)>,
    pub deadline: Option<Deadline>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Report {
    Ready { group: Option<i32> },
    Failed(StartFailure),
}

/// Why a keeper did not start.
#[derive(Clone, Debug, Error, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartFailure {
    #[error("another keeper is running in this folder")]
    AlreadyRunning,
    #[error("nothing was ever started in this folder")]
    NothingKept,
    #[error("the keeper cannot use its folder: {error}")]
    Folder { error: String },
    #[error("the keeper cannot use its journal: {error}")]
    Journal { error: String },
    #[error("the process did not start: {error}")]
    Process { error: String },
    #[error("the keeper stopped while starting")]
    Keeper,
}

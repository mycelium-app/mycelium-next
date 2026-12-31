use std::{
    fs::{self, File, TryLockError},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::{Path, PathBuf},
    thread::sleep,
    time::Duration,
};

use runtime_protocol::{updates::UpdateState, version::numbers};
use serde::{Deserialize, Serialize};

use crate::{Error, Result, beside};

const PORTABLE: &str = "share/mycelium-runtime/portable";
const VERSIONS: &str = "versions";
const CURRENT: &str = "current";
const LOCK: &str = "update.lock";
const LAST: &str = "update.json";
const STARTED: &str = "started";

/// [`Place::state`] holds the lock for a moment to look at it.
const TRIES_TO_LOCK: u32 = 50;
const TRY_TO_LOCK_AGAIN_AFTER: Duration = Duration::from_millis(2);

/// The folders of an installation, and one program of one version in it.
#[derive(Clone, Debug)]
pub struct Place {
    pub root: PathBuf,
    pub version: String,
    pub program: String,
}

/// The last update on this machine.
#[derive(Serialize, Deserialize)]
pub struct Last {
    version: String,
    outcome: Outcome,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    /// Only while the lock is held. Otherwise the update was cut off.
    Running,
    Succeeded,
    /// Why, as one clause that names the version.
    Failed(String),
}

impl Place {
    /// `None` if the program is not in an installation that replaces itself.
    pub fn of(program: &Path) -> Option<Self> {
        let program = program.canonicalize().ok()?;
        let folder = program.parent()?.parent()?;
        let versions = folder.parent()?;
        let version = folder.file_name()?.to_str()?;
        let is_portable = folder.join(PORTABLE).exists();
        if !is_portable || versions.file_name()? != VERSIONS || numbers(version).is_none() {
            return None;
        }

        Some(Self {
            root: versions.parent()?.to_owned(),
            version: version.to_owned(),
            program: program.file_name()?.to_str()?.to_owned(),
        })
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join(VERSIONS)
    }

    pub fn folder_of(&self, version: &str) -> PathBuf {
        self.versions().join(version)
    }

    pub fn program_of(&self, version: &str) -> PathBuf {
        self.folder_of(version).join("bin").join(&self.program)
    }

    /// Keeps every other update out until the file is closed, here and in every
    /// process that was given it.
    pub fn lock(&self) -> Result<File> {
        let path = self.root.join(LOCK);
        let mut options = File::options();
        let file = options
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let mut tries = 0;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::Error(error)) => return Err(error.into()),
                Err(TryLockError::WouldBlock) if tries == TRIES_TO_LOCK => {
                    return Err(Error::Busy);
                }
                Err(TryLockError::WouldBlock) => {
                    tries += 1;
                    sleep(TRY_TO_LOCK_AGAIN_AFTER);
                }
            }
        }
    }

    pub fn state(&self) -> UpdateState {
        let is_locked = File::open(self.root.join(LOCK))
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)));
        let Some(Last { version, outcome }) = self.last() else {
            return UpdateState::Idle;
        };
        match outcome {
            Outcome::Running if is_locked => UpdateState::Updating { to: version },
            Outcome::Failed(reason) if version != self.version => {
                UpdateState::Failed { version, reason }
            }
            _ => UpdateState::Idle,
        }
    }

    pub fn last(&self) -> Option<Last> {
        let last = fs::read(self.root.join(LAST)).ok()?;
        serde_json::from_slice(&last).ok()
    }

    /// Only the holder of the lock calls this and the next ones.
    pub fn save_running(&self, version: &str) -> Result<()> {
        self.save_last(version, Outcome::Running)
    }

    pub fn save_failure(&self, version: &str, error: &Error) -> Result<()> {
        let reason = match error {
            Error::DoesNotRun { .. } | Error::DidNotStart { .. } => error.to_string(),
            _ => format!("{version} could not be installed: {error}"),
        };
        self.save_last(version, Outcome::Failed(reason))
    }

    pub fn save_success(&self, version: &str) -> Result<()> {
        self.save_last(version, Outcome::Succeeded)
    }

    /// Puts back what [`Self::last`] said before.
    pub fn restore_last(&self, last: Option<Last>) -> Result<()> {
        match last {
            Some(Last { version, outcome }) => self.save_last(&version, outcome),
            None => Ok(remove_file(&self.root.join(LAST))?),
        }
    }

    fn save_last(&self, version: &str, outcome: Outcome) -> Result<()> {
        let last = Last {
            version: version.to_owned(),
            outcome,
        };
        write(&self.root.join(LAST), &serde_json::to_vec_pretty(&last)?)?;
        Ok(())
    }

    pub fn current(&self) -> Option<String> {
        let version = fs::read_link(self.root.join(CURRENT)).ok()?;
        Some(version.file_name()?.to_str()?.to_owned())
    }

    pub fn set_current(&self, version: &str) -> Result<()> {
        let link = self.root.join(CURRENT);
        let new = beside(&link, "new");
        remove_file(&new)?;
        symlink(Path::new(VERSIONS).join(version), &new)?;
        fs::rename(new, link)?;
        File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    /// The version that last called [`Self::save_started`] since
    /// [`Self::forget_started`].
    pub fn started(&self) -> Option<String> {
        fs::read_to_string(self.started_file()).ok()
    }

    pub fn save_started(&self) -> Result<()> {
        fs::create_dir_all(self.root.join(STARTED))?;
        write(&self.started_file(), self.version.as_bytes())?;
        Ok(())
    }

    pub fn forget_started(&self) -> Result<()> {
        remove_file(&self.started_file())?;
        Ok(())
    }

    fn started_file(&self) -> PathBuf {
        self.root.join(STARTED).join(&self.program)
    }
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let new = beside(path, "new");
    let mut file = File::create(&new)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(new, path)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether a process runs a program of `folder`, or was told to find one there.
pub fn is_in_use(folder: &Path) -> io::Result<bool> {
    let mut inside = folder.as_os_str().as_bytes().to_vec();
    inside.push(b'/');
    let names_it = |text: &[u8]| text.windows(inside.len()).any(|part| part == inside);
    for process in fs::read_dir("/proc")? {
        let process = process?.path();
        let program = fs::read_link(process.join("exe")).unwrap_or_default();
        let told = ["cmdline", "environ"].map(|file| fs::read(process.join(file)));
        if names_it(program.as_os_str().as_bytes())
            || told.into_iter().flatten().any(|text| names_it(&text))
        {
            return Ok(true);
        }
    }

    Ok(false)
}

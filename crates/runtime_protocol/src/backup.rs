//! Backing up the control plane nodes to a restic repository, and starting a
//! new network from one.

use serde::{Deserialize, Serialize};

use crate::{
    id::{MachineId, Timestamp},
    mcp::Secret,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered with [`Reply::Backup`](crate::command::Reply::Backup).
    Read,
    /// Turns backup on, or changes how it works. Checks the repository first, makes
    /// it if there is none, and changes nothing if that fails.
    Save(Settings),
    /// Stops backing up. The snapshots stay in the repository.
    TurnOff,
    /// Has every control plane node back up. Answers once they were told.
    BackUpNow,
    /// Answered with [`Reply::Snapshots`](crate::command::Reply::Snapshots), oldest
    /// first. This machine needs no network for it, and nothing is saved.
    FindSnapshots(Storage),
    /// Makes this machine the first of a new network, from the newest snapshot of
    /// each machine. Refused if it is already in a network.
    Restore(Restore),
}

/// What a person sets. A secret that is left out stays as it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    /// The address, as restic writes it.
    pub repository: String,
    /// The access key ID or user name, for storage that needs one.
    pub login_name: Option<String>,
    /// Has to be sent again when the repository or the name changes.
    pub login_secret: Option<Secret>,
    pub encryption_key: Option<Secret>,
    /// Divides a day evenly, so that backups start at the same times each day.
    pub every_hours: u32,
    /// How many snapshots of each machine stay.
    pub keep: u32,
}

/// Where a repository is, by the start of its address. Runtime uses no others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StorageKind {
    /// Also of other makers.
    S3,
    B2,
    Azure,
    /// restic's own server. It may work without a login.
    Rest,
    /// Uses the SSH login of each control plane node.
    Sftp,
    /// Uses rclone's settings on each control plane node.
    Rclone,
    /// A path on each control plane node.
    Folder,
}

impl StorageKind {
    pub fn of(repository: &str) -> Option<Self> {
        if repository.starts_with('/') {
            return Some(Self::Folder);
        }

        let (scheme, rest) = repository.split_once(':')?;
        let kind = match scheme {
            "s3" => Self::S3,
            "b2" => Self::B2,
            "azure" => Self::Azure,
            "rest" => Self::Rest,
            "sftp" => Self::Sftp,
            "rclone" => Self::Rclone,
            _ => return None,
        };
        (!rest.is_empty()).then_some(kind)
    }

    pub fn needs_login(self) -> bool {
        matches!(self, Self::S3 | Self::B2 | Self::Azure)
    }

    pub fn takes_login(self) -> bool {
        self.needs_login() || self == Self::Rest
    }
}

/// Everything it takes to open a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Storage {
    pub repository: String,
    pub login: Option<StorageLogin>,
    pub encryption_key: Secret,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageLogin {
    pub name: String,
    pub secret: Secret,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restore {
    /// What this machine is called in the new network.
    pub name: String,
    pub storage: Storage,
    /// Which network's snapshots, as in [`Snapshot::network`].
    pub network: String,
    /// Later snapshots are left out.
    pub until: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// `None` while backup is off.
    pub settings: Option<SavedSettings>,
    /// Newest first.
    pub runs: Vec<Run>,
    pub next: Option<Timestamp>,
    /// The machines that back up now.
    pub running: Vec<MachineId>,
}

/// The settings without their secrets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSettings {
    pub repository: String,
    pub login_name: Option<String>,
    pub every_hours: u32,
    pub keep: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub at: Timestamp,
    pub machine: MachineId,
    /// As it was called then.
    pub machine_name: String,
    pub result: RunResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunResult {
    Saved {
        /// Bytes of everything in the snapshot.
        size: u64,
        /// Bytes that the repository did not have yet.
        added: u64,
    },
    /// It is tried again until it works or the next one is due.
    Failed {
        /// A few words for a person to read, such as "Couldn't reach storage".
        summary: String,
        detail: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub at: Timestamp,
    /// The same for every snapshot of a network. A network that was started from a
    /// backup has another one than the network before it.
    pub network: String,
    pub machine: MachineId,
    pub machine_name: String,
}

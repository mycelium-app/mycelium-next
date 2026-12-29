use std::path::{Path, PathBuf};

use runtime_protocol::{backup::Storage, id::MachineId, mcp::Secret};
use serde::{Deserialize, Serialize};

use crate::{
    error::Error,
    restic::{
        Patience::{self, Long, Short},
        Restic,
    },
    snapshots::{Listed, OURS, Origin, Saved, machine_tag},
};

/// Waits for another machine that removes old snapshots.
const WAIT_FOR_OTHERS: &str = "--retry-lock=30m";
/// For what a person waits for, and what is tried again later.
const WAIT_A_LITTLE: &str = "--retry-lock=1m";

/// A restic repository and the key that opens it.
pub struct Repository(Restic);

/// One of the keys that open a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeyId(String);

#[derive(Deserialize)]
struct ListedKey {
    current: bool,
    id: KeyId,
}

impl Repository {
    /// `program` is restic, and `cache` a folder it may fill. Nothing is reached or
    /// checked yet, apart from the address.
    pub fn new(program: PathBuf, cache: PathBuf, storage: &Storage) -> Result<Self, Error> {
        Restic::new(program, cache, storage).map(Self)
    }

    /// Checks that the repository is there and that the key opens it.
    pub async fn open(&self) -> Result<(), Error> {
        self.run(&["cat", "config", "--no-lock"], Short)
            .await
            .map(drop)
    }

    /// Makes the repository if there is none.
    pub async fn open_or_create(&self) -> Result<(), Error> {
        match self.open().await {
            Err(Error::NoRepository) => {}
            opened => return opened,
        }

        match self.run(&["init"], Short).await {
            Ok(_) => Ok(()),
            Err(error) => match self.open().await {
                Err(Error::NoRepository) => Err(error),
                made_by_another => made_by_another,
            },
        }
    }

    /// Saves everything in `folder`, which nothing else may change meanwhile. A file
    /// with the same time and size as before is taken to be the same.
    pub async fn back_up(&self, folder: &Path, origin: &Origin) -> Result<(), Error> {
        self.open().await?;
        self.run(&["unlock"], Short).await?;
        let host = format!("--host={}", origin.machine_name);
        let tags = origin.tags().map(|tag| format!("--tag={tag}"));
        let mut arguments = vec!["backup", ".", "--quiet", "--ignore-ctime", WAIT_FOR_OTHERS];
        arguments.push(&host);
        arguments.extend(tags.iter().map(String::as_str));
        self.0.run(&arguments, Some(folder), None, Long).await?;
        Ok(())
    }

    /// Those that Runtime made, oldest first.
    pub async fn snapshots(&self) -> Result<Vec<Saved>, Error> {
        let printed = self
            .run(&["snapshots", "--no-lock", "--tag", OURS], Short)
            .await?;
        let listed: Vec<Listed> = serde_json::from_slice(&printed)?;
        let mut saved: Vec<Saved> = listed.into_iter().filter_map(Listed::read).collect();
        saved.sort_by_key(|snapshot| snapshot.at);
        Ok(saved)
    }

    /// Removes all but the newest `count` snapshots of a machine, and what only they
    /// used.
    pub async fn keep_newest(&self, machine: &MachineId, count: u32) -> Result<(), Error> {
        let tags = format!("--tag={OURS},{}", machine_tag(machine));
        let count = format!("--keep-last={count}");
        let arguments = [
            "forget",
            "--quiet",
            "--prune",
            "--group-by=",
            WAIT_FOR_OTHERS,
            &tags,
            &count,
        ];
        self.run(&arguments, Long).await.map(drop)
    }

    /// Writes what a snapshot holds to `folder`.
    pub async fn restore(&self, snapshot: &Saved, folder: &Path) -> Result<(), Error> {
        let mut target = std::ffi::OsString::from("--target=");
        target.push(folder);
        let target = target.to_str().ok_or_else(|| {
            Error::Failed(format!("{} is not a folder it can use", folder.display()))
        })?;
        let arguments = ["restore", "--quiet", "--no-lock", target, &snapshot.id];
        self.run(&arguments, Long).await.map(drop)
    }

    /// The key that this opens the repository with.
    pub async fn current_key(&self) -> Result<KeyId, Error> {
        let current = self.keys().await?.into_iter().find(|key| key.current);
        let current = current.ok_or_else(|| Error::Failed("no key is in use".to_owned()))?;
        Ok(current.id)
    }

    /// Lets another key open the repository too.
    pub async fn add_key(&self, key: &Secret) -> Result<(), Error> {
        let arguments = [
            "key",
            "add",
            "--new-password-file=/dev/stdin",
            WAIT_A_LITTLE,
        ];
        self.0.run(&arguments, None, Some(key), Long).await?;
        Ok(())
    }

    /// The key that this opens the repository with cannot be removed. Does nothing
    /// if the key is gone already.
    pub async fn remove_key(&self, key: &KeyId) -> Result<(), Error> {
        let keys = self.keys().await?;
        if keys.iter().all(|listed| listed.id != *key) {
            return Ok(());
        }

        let arguments = ["key", "remove", WAIT_A_LITTLE, &key.0];
        self.run(&arguments, Long).await.map(drop)
    }

    async fn keys(&self) -> Result<Vec<ListedKey>, Error> {
        let printed = self.run(&["key", "list", "--no-lock"], Short).await?;
        Ok(serde_json::from_slice(&printed)?)
    }

    async fn run(&self, arguments: &[&str], patience: Patience) -> Result<Vec<u8>, Error> {
        self.0.run(arguments, None, None, patience).await
    }
}

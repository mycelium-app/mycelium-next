use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use runtime_mesh::{RelayAddress, SecretKey};
use runtime_protocol::{id::MachineId, settings::Relays};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

const KEY: &str = "key";
const JOINED: &str = "joined.json";
const LEDGER: &str = "ledger.db";

#[derive(Debug, thiserror::Error)]
pub enum FolderError {
    #[error("the arbiter's folder cannot be used: {0}")]
    Io(#[from] io::Error),
    #[error("the file {JOINED} in the arbiter's folder is damaged: {0}")]
    Damaged(#[from] serde_json::Error),
    #[error("the file {KEY} in the arbiter's folder is damaged")]
    DamagedKey,
    #[error(
        "the file {KEY} is missing from the arbiter's folder. Remove this arbiter from the \
         network, and join again with an empty folder"
    )]
    MissingKey,
    #[error("other users can open the arbiter's folder. Run chmod 700 on it, or choose another")]
    OpenToOthers,
}

/// How this arbiter came into its network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Joined {
    /// The machine that let it in.
    pub machine: MachineId,
    pub relays: Vec<RelayAddress>,
    /// The network's relays, as the arbiter was last told them. `None` also if
    /// what was saved cannot be read.
    #[serde(
        default,
        deserialize_with = "readable",
        skip_serializing_if = "Option::is_none"
    )]
    pub told_relays: Option<Relays>,
}

fn readable<'de, D: Deserializer<'de>>(saved: D) -> Result<Option<Relays>, D::Error> {
    let value = Value::deserialize(saved)?;
    Ok(Relays::deserialize(value).ok())
}

/// Everything the arbiter keeps. Only its own user can read it.
pub struct Folder(PathBuf);

impl Folder {
    pub fn open(path: &Path) -> Result<Self, FolderError> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        if fs::metadata(path)?.permissions().mode() & 0o077 != 0 {
            return Err(FolderError::OpenToOthers);
        }

        Ok(Self(path.to_owned()))
    }

    /// This arbiter's key, made on first use.
    pub fn secret(&self) -> Result<SecretKey, FolderError> {
        if let Some(bytes) = self.read(KEY)? {
            let bytes = bytes.as_slice().try_into();
            return Ok(SecretKey::from_bytes(
                bytes.map_err(|_| FolderError::DamagedKey)?,
            ));
        }

        if self.joined()?.is_some() {
            return Err(FolderError::MissingKey);
        }

        let secret = SecretKey::generate();
        self.write(KEY, &secret.to_bytes())?;
        Ok(secret)
    }

    /// `None` until this arbiter has joined a network.
    pub fn joined(&self) -> Result<Option<Joined>, FolderError> {
        let Some(joined) = self.read(JOINED)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&joined)?))
    }

    pub fn save_joined(&self, joined: &Joined) -> Result<(), FolderError> {
        self.write(JOINED, &serde_json::to_vec_pretty(joined)?)
    }

    pub fn ledger(&self) -> PathBuf {
        self.0.join(LEDGER)
    }

    fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        match fs::read(self.0.join(name)) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> Result<(), FolderError> {
        let unfinished = self.0.join(format!("{name}.new"));
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&unfinished)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(unfinished, self.0.join(name))?;
        fs::File::open(&self.0)?.sync_all()?;
        Ok(())
    }
}

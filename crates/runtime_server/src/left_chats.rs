use std::{
    collections::BTreeSet,
    fs, io,
    path::PathBuf,
    sync::{Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result};
use runtime_protocol::id::ChatId;
use serde::{Deserialize, Serialize};

use crate::files::write_private;

/// The chats of networks that this machine has left. They can be read and
/// deleted here, and never go into another network's ledger.
pub struct LeftChats {
    file: PathBuf,
    saved: Mutex<Saved>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Saved {
    chats: BTreeSet<ChatId>,
    /// What this machine kept of the network is not deleted yet.
    is_leaving: bool,
}

impl LeftChats {
    pub fn open(file: PathBuf) -> Result<Self> {
        let saved = match fs::read(&file) {
            Ok(saved) => serde_json::from_slice(&saved)
                .with_context(|| format!("{} cannot be read", file.display()))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            file,
            saved: Mutex::new(saved),
        })
    }

    pub fn contains(&self, chat: ChatId) -> bool {
        self.lock().chats.contains(&chat)
    }

    pub fn all(&self) -> BTreeSet<ChatId> {
        self.lock().chats.clone()
    }

    pub fn add(&self, chats: impl IntoIterator<Item = ChatId>) -> Result<()> {
        self.change(|saved| saved.chats.extend(chats))
    }

    /// Whether the machine decided to leave and has not finished.
    pub fn is_leaving(&self) -> bool {
        self.lock().is_leaving
    }

    /// Decides to leave. A restart cannot undo it.
    pub fn begin(&self, chats: impl IntoIterator<Item = ChatId>) -> Result<()> {
        self.change(|saved| {
            saved.chats.extend(chats);
            saved.is_leaving = true;
        })
    }

    pub fn finish(&self) -> Result<()> {
        self.change(|saved| saved.is_leaving = false)
    }

    /// Takes back a chat that this machine's network turned out to have.
    pub fn remove(&self, chat: ChatId) -> Result<()> {
        if !self.contains(chat) {
            return Ok(());
        }

        self.change(|saved| {
            saved.chats.remove(&chat);
        })
    }

    fn change(&self, change: impl FnOnce(&mut Saved)) -> Result<()> {
        let mut saved = self.lock();
        let mut next = saved.clone();
        change(&mut next);
        write_private(&self.file, &serde_json::to_vec(&next)?)?;
        *saved = next;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

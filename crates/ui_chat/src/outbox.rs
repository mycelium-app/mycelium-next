//! Messages Runtime has not confirmed, kept on disk so that closing the app
//! does not lose them.
//!
//! The app never waits for the disk. If it is killed before the disk has taken
//! the newest state:
//!
//! - a message is lost, unless Runtime has taken it
//! - a message the person gave up can come back
//! - a message Runtime refused can be sent once more without being asked for
//! - a message Runtime has taken is sent again with the same ID, and Runtime
//!   takes it only once.

use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, DirBuilder},
    future::Future,
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

use runtime_client::Connection;
use runtime_protocol::{
    client::RequestError,
    command::{Command, ErrorReason, StartChat},
    id::{ChatId, PromptId},
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::images::{Message, Picture};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Unsent {
    pub prompt: PromptId,
    pub chat: ChatId,
    /// How to start the chat, if Runtime does not have it either.
    pub start: Option<StartChat>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Picture>,
    /// Why Runtime refused it. It is then the person who sends it again.
    pub refused: Option<String>,
}

/// The app's side of what is kept.
pub struct Outbox {
    /// What an earlier app left behind, oldest first.
    pub unsent: Vec<Unsent>,
    /// Takes all messages to keep, each time they change. Dropping it says that
    /// these were the last.
    pub newest: watch::Sender<Vec<Unsent>>,
    /// Why messages are not being kept, once for each new reason.
    pub failures: mpsc::UnboundedReceiver<String>,
}

impl Outbox {
    /// The outbox, and the work of saving what it is given. That work waits for
    /// the disk, so it belongs on a thread of its own. It saves in order,
    /// skips what is out of date by the time the disk is free, and ends once the
    /// last messages are saved.
    pub fn open(folder: PathBuf) -> io::Result<(Self, impl Future<Output = ()> + Send + use<>)> {
        let store = Store::open(folder)?;
        let unsent = store.saved.values().cloned().collect();
        let (newest, given) = watch::channel(Vec::new());
        let (failed, failures) = mpsc::unbounded_channel();
        let outbox = Self {
            unsent,
            newest,
            failures,
        };
        Ok((outbox, store.save(given, failed)))
    }
}

/// Sends what an app has left in `folder`, for when it has no window that does.
/// Returns whether nothing is left that Runtime may still take: without a
/// connection, call it again. A message that an app sends at the same time
/// arrives once, because the ID stays the same.
pub async fn send_unsent(folder: &Path, connection: &Connection) -> io::Result<bool> {
    let mut store = Store {
        folder: folder.to_owned(),
        saved: read(folder)?,
    };
    let unsent: Vec<Unsent> = store.saved.values().cloned().collect();
    for mut unsent in unsent {
        if unsent.refused.is_some() {
            continue;
        }

        match send(&unsent, connection).await {
            Ok(()) => store.remove(unsent.prompt)?,
            Err(RequestError::Disconnected) => return Ok(false),
            Err(RequestError::Refused(error)) => match error.reason {
                ErrorReason::Conflict | ErrorReason::Unavailable => return Ok(false),
                _ => {
                    unsent.refused = Some(error.message);
                    store.write(unsent)?;
                }
            },
        }
    }

    Ok(true)
}

/// Whether [`send_unsent`] has something to send.
pub fn has_unsent(folder: &Path) -> io::Result<bool> {
    let unsent = read(folder)?;
    Ok(unsent.values().any(|unsent| unsent.refused.is_none()))
}

async fn send(unsent: &Unsent, connection: &Connection) -> Result<(), RequestError> {
    if let Some(start) = &unsent.start {
        connection
            .request(Command::StartChat(start.clone()))
            .await?;
    }

    let message = Message {
        text: unsent.text.clone(),
        images: unsent.images.clone(),
    };
    let prompt = Command::SendPrompt {
        chat: unsent.chat,
        prompt: unsent.prompt,
        content: message.content(),
    };
    connection.request(prompt).await?;

    Ok(())
}

fn read(folder: &Path) -> io::Result<BTreeMap<PromptId, Unsent>> {
    let mut saved = BTreeMap::new();
    for file in fs::read_dir(folder)? {
        let path = file?.path();
        if path.extension() != Some(OsStr::new("json")) {
            continue;
        }

        let unsent = fs::read(&path).and_then(|json| Ok(serde_json::from_slice::<Unsent>(&json)?));
        match unsent {
            Ok(unsent) => {
                saved.insert(unsent.prompt, unsent);
            }
            Err(error) => log::error!("{} cannot be read: {error}", path.display()),
        }
    }

    Ok(saved)
}

/// One file for each message, so that two windows never undo each other's
/// changes.
struct Store {
    folder: PathBuf,
    saved: BTreeMap<PromptId, Unsent>,
}

impl Store {
    fn open(folder: PathBuf) -> io::Result<Self> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&folder)?;
        for file in fs::read_dir(&folder)? {
            let path = file?.path();
            if path.extension() == Some(OsStr::new("part")) {
                fs::remove_file(&path)?;
            }
        }

        let saved = read(&folder)?;
        Ok(Self { folder, saved })
    }

    async fn save(
        mut self,
        mut given: watch::Receiver<Vec<Unsent>>,
        failed: mpsc::UnboundedSender<String>,
    ) {
        let mut failure = None;
        while given.changed().await.is_ok() {
            let unsent = given.borrow_and_update().clone();
            let error = self.keep(unsent).err().map(|error| error.to_string());
            if let Some(reason) = &error
                && error != failure
            {
                let _ = failed.send(reason.clone());
            }

            failure = error;
        }
    }

    /// Makes these the only messages kept, as far as the disk allows.
    fn keep(&mut self, unsent: Vec<Unsent>) -> io::Result<()> {
        let unsent: BTreeMap<PromptId, Unsent> = unsent
            .into_iter()
            .map(|unsent| (unsent.prompt, unsent))
            .collect();
        let confirmed: Vec<PromptId> = self.saved.keys().copied().collect();
        for prompt in confirmed {
            if !unsent.contains_key(&prompt) {
                self.remove(prompt)?;
            }
        }

        for (prompt, unsent) in unsent {
            if self.saved.get(&prompt) != Some(&unsent) {
                self.write(unsent)?;
            }
        }

        Ok(())
    }

    fn write(&mut self, unsent: Unsent) -> io::Result<()> {
        let path = self.path(unsent.prompt);
        let part = path.with_extension("part");
        fs::write(&part, serde_json::to_vec(&unsent)?)?;
        fs::rename(&part, &path)?;
        self.saved.insert(unsent.prompt, unsent);
        Ok(())
    }

    fn remove(&mut self, prompt: PromptId) -> io::Result<()> {
        match fs::remove_file(self.path(prompt)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => {
                self.saved.remove(&prompt);
                Ok(())
            }
        }
    }

    fn path(&self, prompt: PromptId) -> PathBuf {
        self.folder.join(format!("{prompt}.json"))
    }
}

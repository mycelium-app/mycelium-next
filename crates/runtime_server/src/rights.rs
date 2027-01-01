use std::{
    collections::BTreeSet,
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use runtime_harness::agent::{Deadline, Moment};
use runtime_ledger::renewal::{
    Asked, MayRun, OwnedChat, PAUSE_AFTER, Renewal, RenewalRequest, RightToRun, STOP_AFTER,
};
use runtime_protocol::id::{ChatId, Term};
use tokio::{sync::watch, time::Instant};

use crate::{blocking::blocking, clock::since_boot, files::write_private};

/// What this machine may do with a chat now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    /// The machine is in no network, so nobody else can have the chat.
    Free,
    Owned {
        term: Term,
        may_start: bool,
        stops: Stops,
    },
    /// The machine has left the network of the chat, or is leaving it.
    Left,
    /// The control plane has not said that this machine owns the chat.
    /// `contact` is the deadline of chats that stop when it is cut off.
    NotOwned { contact: Option<Deadline> },
}

/// When an agent has to stop, unless it is given a later deadline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stops {
    Never,
    At(Deadline),
    /// The control plane has not answered since this server started.
    NotKnown,
}

/// The chats with an agent that this server is not connected to, so that it
/// cannot pass a deadline on. `None` until the chats were read.
#[derive(Clone, Default)]
pub struct OutOfReach(Arc<Mutex<Option<BTreeSet<ChatId>>>>);

impl OutOfReach {
    pub fn begin(&self, chats: BTreeSet<ChatId>) {
        *self.lock() = Some(chats);
    }

    pub fn set(&self, chat: ChatId, is_out_of_reach: bool) {
        if let Some(chats) = self.lock().as_mut() {
            if is_out_of_reach {
                chats.insert(chat);
            } else {
                chats.remove(&chat);
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.lock().as_ref().is_some_and(BTreeSet::is_empty)
    }

    fn lock(&self) -> MutexGuard<'_, Option<BTreeSet<ChatId>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Which chats of its network this machine may run.
pub struct Rights {
    file: PathBuf,
    held: Mutex<Held>,
    /// What the file holds. Locked while it is replaced.
    saved: tokio::sync::Mutex<Vec<u8>>,
    changed: watch::Sender<()>,
    out_of_reach: OutOfReach,
}

struct Held {
    right: RightToRun,
    /// Follows from the newest renewal.
    contact: Option<Deadline>,
}

impl Rights {
    /// The rights this machine had when it last stopped, or none. `changed` is
    /// told of each answer from the control plane.
    pub async fn open(
        file: PathBuf,
        changed: watch::Sender<()>,
        out_of_reach: OutOfReach,
    ) -> Result<Self> {
        let path = file.clone();
        let read = blocking(move || match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        });
        let saved = read.await?.unwrap_or_default();
        let right = if saved.is_empty() {
            RightToRun::default()
        } else {
            serde_json::from_slice(&saved)
                .with_context(|| format!("{} cannot be read", file.display()))?
        };
        Ok(Self {
            file,
            held: Mutex::new(Held {
                right,
                contact: None,
            }),
            saved: tokio::sync::Mutex::new(saved),
            changed,
            out_of_reach,
        })
    }

    /// Says which state of the ledger this machine obeys only once every agent
    /// can be told to stop.
    pub fn ask(&self) -> (Asked, RenewalRequest) {
        let (asked, mut request) = self.lock().right.ask(since_boot());
        if !self.out_of_reach.is_empty() {
            request.seen = None;
        }

        (asked, request)
    }

    /// Takes an answer in. Returns once a restart would not lose it.
    pub async fn renewed(&self, asked: Asked, renewal: Renewal) -> Result<()> {
        let mut saved = self.saved.lock().await;
        let next = {
            let mut held = self.lock();
            let before = held.right.pauses_at();
            held.right.renewed(asked, renewal);
            let pauses_at = held.right.pauses_at();
            if pauses_at != before {
                held.contact = pauses_at.map(deadline);
            }

            serde_json::to_vec(&held.right)?
        };
        self.save(&mut saved, next).await
    }

    async fn save(&self, saved: &mut Vec<u8>, next: Vec<u8>) -> Result<()> {
        self.changed.send_replace(());
        if next != *saved {
            let (file, content) = (self.file.clone(), next.clone());
            blocking(move || write_private(&file, &content)).await?;
            *saved = next;
        }

        Ok(())
    }

    /// The state of the ledger that [`Rights::owned`] is from.
    pub fn seen(&self) -> u64 {
        self.lock().right.seen().unwrap_or(0)
    }

    /// Every chat that the control plane gave to this machine.
    pub fn owned(&self) -> Vec<(ChatId, Term)> {
        let held = self.lock();
        let owned = held.right.chats();
        owned.map(|owned| (owned.chat, owned.term)).collect()
    }

    /// What the control plane said about a chat of this machine.
    pub fn owned_chat(&self, chat: ChatId) -> Option<OwnedChat> {
        let held = self.lock();
        held.right.chats().find(|owned| owned.chat == chat).cloned()
    }

    /// Returns once this machine will never run the chat in `term` again.
    pub async fn give_up(&self, chat: ChatId, term: Term) -> Result<()> {
        let mut saved = self.saved.lock().await;
        let next = {
            let mut held = self.lock();
            held.right.give_up(chat, term);
            serde_json::to_vec(&held.right)?
        };
        self.save(&mut saved, next).await
    }

    pub fn right(&self, chat: ChatId) -> Right {
        let held = self.lock();
        let owned = held.right.chats().find(|owned| owned.chat == chat);
        let Some(owned) = owned else {
            return Right::NotOwned {
                contact: held.contact,
            };
        };
        let may_run = held.right.may_run(chat, owned.term, since_boot());
        Right::Owned {
            term: owned.term,
            may_start: may_run == MayRun::Yes,
            stops: match held.contact {
                _ if !owned.stops_when_cut_off => Stops::Never,
                Some(contact) => Stops::At(contact),
                None => Stops::NotKnown,
            },
        }
    }

    /// When the machine may no longer start anything for the chat, unless the control
    /// plane answers before. `None` if it never has to stop, or already had to.
    pub fn may_start_until(&self, chat: ChatId) -> Option<Instant> {
        let held = self.lock();
        let owned = held.right.chats().find(|owned| owned.chat == chat)?;
        let pauses_at = held.right.pauses_at().filter(|_| owned.stops_when_cut_off);
        let left = pauses_at?.checked_sub(since_boot())?;

        Some(Instant::now() + left)
    }

    fn lock(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The same moments on the keeper's clock, or slightly earlier.
fn deadline(pauses_at: Duration) -> Deadline {
    let (now, here) = (Moment::now(), since_boot());
    Deadline {
        pause_at: now + pauses_at.saturating_sub(here),
        stop_at: now + (pauses_at + (STOP_AFTER - PAUSE_AFTER)).saturating_sub(here),
    }
}

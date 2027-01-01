use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use runtime_log::{Batch, Change, Held, HeldSession, Log, SessionBatch};
use runtime_protocol::{
    command::CommandError,
    id::{ChatId, GroupId, MachineId, Term},
};
use serde::{Deserialize, Serialize};
use tokio::{sync::watch, task::JoinSet, time::sleep};

use crate::{
    blocking::blocking,
    network::{ChatChange, ChatChanged, Network},
    refusal::refused,
};

const ASK_AGAIN: Duration = Duration::from_secs(1);

/// What the owner of a chat asks a machine that keeps a copy.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogCopy {
    pub chat: ChatId,
    /// The term in which the asking machine owns the chat.
    pub term: Term,
    /// The state of the ledger that says so. 0 from a machine with an older version.
    #[serde(default)]
    pub seen: u64,
    /// Entries to add. `None` only asks what the copy holds.
    pub batch: Option<Batch>,
}

/// The same for the agent's own files about its session.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SessionFilesCopy {
    pub chat: ChatId,
    pub term: Term,
    /// See [`LogCopy::seen`].
    #[serde(default)]
    pub seen: u64,
    pub batch: Option<SessionBatch>,
}

/// Sends a machine the newest session files it lacks. Send the log first.
pub async fn send_session(
    network: &Network,
    log: &Arc<Log>,
    chat: ChatId,
    term: Term,
    machine: &MachineId,
) -> Result<(), CommandError> {
    let mut batch = None;
    let mut before: Option<HeldSession> = None;
    loop {
        let question = SessionFilesCopy {
            chat,
            term,
            seen: network.seen(),
            batch,
        };
        let held = network.send_session(machine, &question).await?;
        if before.as_ref() == Some(&held) {
            return Ok(());
        }

        let (reading, known) = (log.clone(), held.clone());
        let missing = blocking(move || reading.missing_session(chat, term, &known));
        batch = missing.await.map_err(refused)?;
        if batch.is_none() {
            return Ok(());
        }

        before = Some(held);
    }
}

/// What each machine's copy of a chat holds, as far as its owner knows.
pub type Copied = watch::Sender<BTreeMap<MachineId, Held>>;

/// Sends a chat that this machine owns in `term` to every control plane node
/// that may have it, and then each new entry. Runs until it is dropped.
pub async fn keep_copies(
    network: Network,
    log: Arc<Log>,
    chat: ChatId,
    group: Option<GroupId>,
    term: Term,
    copied: Arc<Copied>,
) {
    let mut rights = network.follow_rights();
    let mut sending = JoinSet::new();
    let mut targets = BTreeSet::new();
    loop {
        let wanted = network.copy_targets(group);
        if wanted != targets {
            sending.shutdown().await;
            copied.send_modify(|copied| copied.retain(|machine, _| wanted.contains(machine)));
            for machine in &wanted {
                let copy = Copy {
                    network: network.clone(),
                    log: log.clone(),
                    chat,
                    term,
                    machine: machine.clone(),
                    copied: copied.clone(),
                };
                sending.spawn(copy.keep());
            }

            targets = wanted;
        }

        if rights.changed().await.is_err() {
            return;
        }
    }
}

/// One machine's copy of one chat.
struct Copy {
    network: Network,
    log: Arc<Log>,
    chat: ChatId,
    term: Term,
    machine: MachineId,
    copied: Arc<Copied>,
}

impl Copy {
    async fn keep(self) {
        loop {
            self.network.wait_until_online(&self.machine).await;
            match self.send_all().await {
                Ok(()) => return,
                Err(error) => {
                    eprintln!("Chat {} is not copied yet: {}", self.chat, error.message);
                    sleep(ASK_AGAIN).await;
                }
            }
        }
    }

    /// Returns once the chat is deleted.
    async fn send_all(&self) -> Result<(), CommandError> {
        let holder = self.machine.clone();
        let change = ChatChange::Share { with: holder };
        if self.network.change_chat(self.chat, change).await? == ChatChanged::IsDeleted {
            return Ok(());
        }

        let mut held = self.send(None).await?;
        let (log, chat) = (self.log.clone(), self.chat);
        let follower = blocking(move || log.follow(chat)).await;
        let mut follower = follower.map_err(refused)?;
        loop {
            let (log, chat, term) = (self.log.clone(), self.chat, self.term);
            let known = held.clone();
            let read = blocking(move || {
                let newest = log.state(chat)?.newest;
                runtime_log::Result::Ok((newest, log.missing(chat, term, &known)?))
            });
            let (newest, missing) = read.await.map_err(refused)?;
            if let Some(batch) = missing {
                held = self.send(Some(batch)).await?;
                continue;
            }

            let (network, log) = (&self.network, &self.log);
            send_session(network, log, self.chat, self.term, &self.machine).await?;
            if follower.changed(Some(newest)).await != Change::Entries {
                return Ok(());
            }
        }
    }

    async fn send(&self, batch: Option<Batch>) -> Result<Held, CommandError> {
        let question = LogCopy {
            chat: self.chat,
            term: self.term,
            seen: self.network.seen(),
            batch,
        };
        let held = self.network.send_copy(&self.machine, &question).await?;
        self.copied.send_modify(|copied| {
            copied.insert(self.machine.clone(), held.clone());
        });
        Ok(held)
    }
}

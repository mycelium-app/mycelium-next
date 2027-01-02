use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use runtime_log::{Batch, Change, Held, HeldSession, Log, SessionBatch};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    id::{ChatId, GroupId, MachineId, Term},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::watch,
    task::JoinSet,
    time::{sleep, timeout},
};

use crate::{
    blocking::blocking,
    network::{ChatChange, ChatChanged, Network},
    refusal::{refusal, refused},
};

const ASK_AGAIN: Duration = Duration::from_secs(1);
const SESSION_QUERY: Duration = Duration::from_secs(60);
const SESSION_BATCH: Duration = Duration::from_secs(240);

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

pub async fn send_sessions(
    copies: impl IntoIterator<Item = (String, impl Future<Output = Result<bool, CommandError>>)>,
) -> Result<(), CommandError> {
    let mut confirmed = false;
    let mut failure = None;
    for (name, copy) in copies {
        match copy.await {
            Ok(true) => confirmed = true,
            Ok(false) => {
                failure = Some(refusal(
                    ErrorReason::Unavailable,
                    format!("{name} did not accept the chat session"),
                ))
            }
            Err(error) => failure = Some(error),
        }
    }

    match failure {
        Some(error) if !confirmed => Err(error),
        _ => Ok(()),
    }
}

/// Sends a machine the newest session files it lacks. Send the log first.
pub async fn send_session(
    network: &Network,
    log: &Arc<Log>,
    chat: ChatId,
    term: Term,
    machine: &MachineId,
) -> Result<bool, CommandError> {
    let name = network.name_of(machine);
    let send = |batch| async {
        let question = SessionFilesCopy {
            chat,
            term,
            seen: network.seen(),
            batch,
        };
        let reply = network.send_session(machine, &question);
        session_reply(&name, question.batch.is_some(), reply).await
    };
    let missing = |known| {
        let reading = log.clone();
        async move {
            blocking(move || reading.missing_session(chat, term, &known))
                .await
                .map_err(refused)
        }
    };
    copy_session(send, missing).await
}

async fn copy_session<B, S, M>(
    mut send: impl FnMut(Option<B>) -> S,
    mut missing: impl FnMut(HeldSession) -> M,
) -> Result<bool, CommandError>
where
    S: Future<Output = Result<HeldSession, CommandError>>,
    M: Future<Output = Result<Option<B>, CommandError>>,
{
    let mut batch = None;
    let mut before = None;
    loop {
        let held = send(batch).await?;
        if before.as_ref() == Some(&held) {
            return Ok(false);
        }

        batch = missing(held.clone()).await?;
        if batch.is_none() {
            return Ok(true);
        }

        before = Some(held);
    }
}

async fn session_reply(
    name: &str,
    batch: bool,
    reply: impl Future<Output = Result<HeldSession, CommandError>>,
) -> Result<HeldSession, CommandError> {
    let within = if batch { SESSION_BATCH } else { SESSION_QUERY };
    match timeout(within, reply).await {
        Ok(Ok(held)) => Ok(held),
        Ok(Err(error)) => Err(refusal(
            error.reason,
            format!(
                "The session could not be copied to {name}. {}",
                error.message
            ),
        )),
        Err(_) => Err(refusal(
            ErrorReason::Unavailable,
            format!("{name} did not answer while the chat session was being copied"),
        )),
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

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn copying_continues_after_a_receiver_waits_for_a_log_entry() -> Result<(), CommandError>
    {
        for has_entry in [false, true] {
            let send = |_| std::future::ready(Ok(HeldSession::default()));
            let missing = |_| std::future::ready(Ok((!has_entry).then_some(())));
            let complete = copy_session(send, missing).await?;
            assert_eq!(complete, has_entry);
        }

        Ok(())
    }

    #[tokio::test]
    async fn one_session_copy_is_enough_even_if_another_machine_refuses() {
        let refusal = || {
            Err(refusal(
                ErrorReason::Unavailable,
                "orion refused".to_owned(),
            ))
        };
        let target = |reply| ("orion".to_owned(), std::future::ready(reply));
        for replies in [
            [refusal(), Ok(true)],
            [Ok(true), refusal()],
            [Ok(false), Ok(true)],
        ] {
            let result = send_sessions(replies.map(target)).await;
            assert!(result.is_ok());
        }

        let refused = send_sessions([target(refusal())]).await;
        assert!(refused.is_err());
        let incomplete = send_sessions([target(Ok(false))]).await;
        assert!(
            incomplete.is_err_and(|error| error.message == "orion did not accept the chat session")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_session_gets_a_fresh_wait_for_each_batch() {
        for _ in 0..3 {
            let reply = async {
                sleep(Duration::from_secs(190)).await;
                Ok(HeldSession::default())
            };

            assert!(session_reply("orion", true, reply).await.is_ok());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_session_receiver_is_named_and_the_wait_ends() {
        for (batch, seconds) in [(false, 60), (true, 240)] {
            let started = tokio::time::Instant::now();
            let reply = session_reply("orion", batch, std::future::pending());
            let result = reply.await;
            let Err(error) = result else {
                panic!("the receiver never answered");
            };

            assert_eq!(error.reason, ErrorReason::Unavailable);
            assert!(error.message.contains("orion"));
            assert_eq!(started.elapsed(), Duration::from_secs(seconds));
        }
    }
}

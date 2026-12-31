use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use runtime_log::Log;
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    id::ChatId,
};
use tokio::{
    sync::oneshot,
    time::{sleep, timeout},
};

use crate::{
    blocking::blocking,
    chat::{Answer, Change},
    network::Network,
    refusal::refusal,
};

/// Less than another machine waits for its answer.
const HELD_WITHIN: Duration = Duration::from_secs(50);
const LOOKED_AT_EVERY: Duration = Duration::from_millis(50);

type Held = BTreeMap<ChatId, Vec<(Change, Answer)>>;

/// The changes to chats that are on their way to this machine.
#[derive(Default)]
pub struct HeldChanges(Mutex<Held>);

impl HeldChanges {
    fn lock(&self) -> MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes to the chat are held from now on.
    pub fn begin(&self, chat: ChatId) {
        self.lock().entry(chat).or_default();
    }

    /// Returns those that somebody still waits for, once the chat has arrived.
    pub fn take(&self, chat: ChatId) -> Vec<(Change, Answer)> {
        let mut held = self.lock().remove(&chat).unwrap_or_default();
        held.retain(|(_, answer)| !answer.is_closed());
        held
    }

    fn hold(
        &self,
        chat: ChatId,
        change: &Change,
    ) -> Option<oneshot::Receiver<Result<(), CommandError>>> {
        let mut held = self.lock();
        let of_chat = held.get_mut(&chat)?;
        let (answer, answered) = oneshot::channel();
        of_chat.push((change.clone(), answer));
        Some(answered)
    }
}

/// Makes a change once the chat has arrived on this machine, before its agent starts.
/// `None` if the chat is not on its way to this machine.
pub async fn change_on_arrival(
    network: &Network,
    log: &Arc<Log>,
    chat: ChatId,
    change: &Change,
) -> Option<Result<(), CommandError>> {
    if change.is_deletion() || !is_on_its_way(network, log, chat).await {
        return None;
    }

    let made = async {
        loop {
            if let Some(answered) = network.held().hold(chat, change)
                && let Ok(result) = answered.await
            {
                return Some(result);
            }

            if !is_on_its_way(network, log, chat).await {
                return None;
            }

            sleep(LOOKED_AT_EVERY).await;
        }
    };
    timeout(HELD_WITHIN, made).await.unwrap_or_else(|_| {
        Some(Err(refusal(
            ErrorReason::Unavailable,
            "The chat is still on its way to its new machine. Try again in a moment",
        )))
    })
}

async fn is_on_its_way(network: &Network, log: &Arc<Log>, chat: ChatId) -> bool {
    let owned = network
        .owned()
        .into_iter()
        .find(|(owned, _)| *owned == chat);
    let Some((_, term)) = owned else {
        return false;
    };
    let log = log.clone();
    let state = blocking(move || log.state(chat)).await;
    state.map_or(true, |state| state.newest.term < term)
}

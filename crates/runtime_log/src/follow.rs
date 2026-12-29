use std::collections::HashMap;

use runtime_protocol::id::{ChatId, Mark};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// The chat's newest entry is another one than the follower has seen.
    Entries,
    /// The chat was deleted. A follower never sees a later chat with the same ID.
    Deleted,
    /// The log itself was closed.
    Closed,
}

/// Tells one reader that a chat changed. It misses nothing, because it
/// compares the newest entry with the one the reader has.
#[derive(Clone, Debug)]
pub struct Follower(watch::Receiver<Option<Mark>>);

impl Follower {
    /// Waits until the chat's newest entry differs from `seen`, or returns at
    /// once if it already does. Safe to cancel.
    pub async fn changed(&mut self, seen: Option<Mark>) -> Change {
        let newest = self
            .0
            .wait_for(|newest| newest.is_none() || *newest != seen)
            .await;
        match newest {
            Ok(newest) if newest.is_some() => Change::Entries,
            Ok(_) => Change::Deleted,
            Err(_) => Change::Closed,
        }
    }
}

#[derive(Default)]
pub struct Followers(HashMap<ChatId, watch::Sender<Option<Mark>>>);

impl Followers {
    pub fn follow(&mut self, chat: ChatId, newest: Mark) -> Follower {
        let sender = self
            .0
            .entry(chat)
            .or_insert_with(|| watch::Sender::new(Some(newest)));
        Follower(sender.subscribe())
    }

    pub fn publish(&mut self, chat: ChatId, newest: Mark) {
        let Some(sender) = self.0.get(&chat) else {
            return;
        };
        if sender.receiver_count() == 0 {
            self.0.remove(&chat);
        } else {
            sender.send_replace(Some(newest));
        }
    }

    pub fn deleted(&mut self, chat: ChatId) {
        if let Some(sender) = self.0.remove(&chat) {
            sender.send_replace(None);
        }
    }
}

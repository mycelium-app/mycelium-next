//! Keeps the text of this machine's chats in an index, and finds chats by it.

use std::{
    collections::{BTreeSet, HashMap},
    future::pending,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use runtime_index::{Among, Index};
use runtime_log::{Log, QueuedPrompt};
use runtime_protocol::{
    command::{CommandError, ErrorReason, FollowFrom},
    id::{ChatId, GroupId},
    search::Found,
};
use tokio::{
    sync::{
        Mutex, Notify,
        broadcast::{Receiver, error::RecvError},
    },
    time::{Instant, sleep_until},
};

use crate::{blocking::blocking, changes::Changes, network::Network, refusal::refusal};

const ENTRIES_AT_ONCE: usize = 500;
const TRY_AGAIN_AFTER: Duration = Duration::from_mins(1);

/// Finds what the index has. Without an index, chats work and cannot be searched.
pub struct Search {
    log: Arc<Log>,
    index: Option<Arc<Index>>,
    was_emptied: Arc<Notify>,
    searching: Arc<Mutex<()>>,
}

/// A find, and the title that its chat has now.
pub struct InChat {
    pub found: Found,
    pub title: Option<String>,
}

impl Search {
    /// Follows the chats until `changes` is dropped.
    pub async fn begin(path: PathBuf, log: Arc<Log>, network: Network, changes: &Changes) -> Self {
        let was_emptied = Arc::new(Notify::new());
        let index = match blocking(move || Index::open(path)).await {
            Ok(index) => Some(Arc::new(index)),
            Err(error) => {
                eprintln!("The chats cannot be searched: {error}");
                None
            }
        };
        if let Some(index) = index.clone() {
            let indexing = Indexing {
                log: log.clone(),
                index,
                network,
            };
            tokio::spawn(indexing.follow(changes.follow(), was_emptied.clone()));
        }

        Self {
            log,
            index,
            was_emptied,
            searching: Arc::default(),
        }
    }

    /// Asks `is_open` about each chat with the group that its log names, because the index can
    /// be behind. One search runs at a time.
    pub async fn find(
        &self,
        text: String,
        among: Among,
        limit: usize,
        is_open: impl Fn(ChatId, Option<GroupId>) -> bool + Send + 'static,
    ) -> Result<Vec<InChat>, CommandError> {
        let unavailable = || {
            refusal(
                ErrorReason::Unavailable,
                "The chats on this machine cannot be searched now. Try again in a moment",
            )
        };
        let index = self.index.clone().ok_or_else(unavailable)?;
        let log = self.log.clone();
        let turn = self.searching.clone().lock_owned().await;
        let found = blocking(move || {
            let _turn = turn;
            let mut asked_for = limit;
            loop {
                let found = index.search(&text, &among, asked_for)?;
                let is_everything = found.len() < asked_for;
                let in_open_chats = found.into_iter().filter_map(|found| {
                    let state = log.state(found.chat).ok()?;
                    let title = state.title().map(str::to_owned);
                    is_open(found.chat, state.group).then_some(InChat { found, title })
                });
                let in_open_chats: Vec<InChat> = in_open_chats.take(limit).collect();
                if is_everything || in_open_chats.len() == limit {
                    return runtime_index::Result::Ok(in_open_chats);
                }

                asked_for = asked_for.saturating_mul(2);
            }
        });
        found.await.map_err(|error| {
            eprintln!("A search in the chats failed: {error}");
            self.look_at_damage(&error);
            unavailable()
        })
    }

    /// Makes sure that nothing of a deleted chat is found once its ID is used again.
    pub async fn forget(&self, chat: ChatId) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let forgotten = blocking(move || index.forget(chat)).await;
        if let Err(error) = forgotten {
            eprintln!("A search may still find what chat {chat} was before: {error}");
            self.look_at_damage(&error);
        }
    }

    fn look_at_damage(&self, error: &runtime_index::Error) {
        if matches!(error, runtime_index::Error::Damaged) {
            self.was_emptied.notify_one();
        }
    }
}

/// The only one that adds to the index.
#[derive(Clone)]
struct Indexing {
    log: Arc<Log>,
    index: Arc<Index>,
    network: Network,
}

/// What a chat shows while its agent works, apart from the turn itself.
type Shown = (Vec<QueuedPrompt>, Option<String>);

impl Indexing {
    async fn follow(self, mut changes: Receiver<ChatId>, was_emptied: Arc<Notify>) {
        let mut shown = HashMap::new();
        let mut changed = None;
        let mut try_again_at = None;
        loop {
            if !self.catch_up(changed).await {
                try_again_at.get_or_insert_with(|| Instant::now() + TRY_AGAIN_AFTER);
            } else if changed.is_none() {
                try_again_at = None;
            }

            let next_try = async move {
                match try_again_at {
                    Some(time) => sleep_until(time).await,
                    None => pending().await,
                }
            };
            tokio::pin!(next_try);
            changed = loop {
                tokio::select! {
                    () = &mut next_try => {
                        try_again_at = None;
                        break None;
                    }
                    () = was_emptied.notified() => break None,
                    change = changes.recv() => match change {
                        Ok(chat) => {
                            if self.has_news(chat, &mut shown).await {
                                break Some(chat);
                            }
                        }
                        Err(RecvError::Lagged(_)) => break None,
                        Err(RecvError::Closed) => return,
                    },
                }
            };
        }
    }

    /// False for a piece of what an agent is still saying.
    async fn has_news(&self, chat: ChatId, shown: &mut HashMap<ChatId, Shown>) -> bool {
        let log = self.log.clone();
        let Ok(state) = blocking(move || log.state(chat)).await else {
            shown.remove(&chat);
            return true;
        };
        let is_working = state.turn.is_some();
        let title = state.title().map(str::to_owned);
        let now = (state.queue, title);
        let is_same = shown.get(&chat) == Some(&now);
        shown.insert(chat, now);
        !(is_working && is_same)
    }

    /// Without a chat it is every one. False if something is missing from the index.
    async fn catch_up(&self, chat: Option<ChatId>) -> bool {
        let caught_up = match self.catch_up_with(chat).await {
            Err(error) if is_damaged(&error) => {
                eprintln!("The search index was damaged and is made again");
                self.catch_up_with(None).await
            }
            result => result,
        };
        caught_up.unwrap_or_else(|error| {
            eprintln!("The search index is behind the chats: {error:#}");
            false
        })
    }

    async fn catch_up_with(&self, chat: Option<ChatId>) -> anyhow::Result<bool> {
        let chats: BTreeSet<ChatId> = match chat {
            Some(chat) => [chat].into(),
            None => {
                let indexing = self.clone();
                blocking(move || indexing.every_chat()).await?
            }
        };
        let mut is_complete = true;
        for chat in chats {
            match self.add(chat).await {
                Err(error) if !is_damaged(&error) => {
                    eprintln!("A search may not find the newest of chat {chat}: {error:#}");
                    is_complete = false;
                }
                result => result?,
            }
        }

        Ok(is_complete)
    }

    /// Also those that only the index still has.
    fn every_chat(&self) -> anyhow::Result<BTreeSet<ChatId>> {
        let logged = self.log.chats(&BTreeSet::new())?;
        let logged = logged.into_iter().map(|(chat, _)| chat);
        Ok(logged.chain(self.index.chats()?.into_keys()).collect())
    }

    /// Never holds up the end of the server for longer than one page takes.
    async fn add(&self, chat: ChatId) -> anyhow::Result<()> {
        loop {
            let indexing = self.clone();
            match blocking(move || indexing.add_page(chat)).await {
                Ok(true) => {}
                Ok(false) => return Ok(()),
                Err(error) if is_deleted(&error) => {
                    let index = self.index.clone();
                    let forgotten = blocking(move || index.forget(chat)).await;
                    return forgotten.map_err(anyhow::Error::from);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Whether there may be more to add.
    fn add_page(&self, chat: ChatId) -> anyhow::Result<bool> {
        let state = self.log.state(chat)?;
        let group = self.network.recorded_group(chat).unwrap_or(state.group);
        let read_to = self.index.read_to(chat)?;
        let from = read_to.map_or(FollowFrom::Start, FollowFrom::After);
        let page = self.log.read(chat, from, ENTRIES_AT_ONCE)?;
        let index = &self.index;
        let added = index.add(chat, group, read_to, page.after, &page.entries)?;
        Ok(added != read_to)
    }
}

fn is_deleted(error: &anyhow::Error) -> bool {
    matches!(
        error.downcast_ref(),
        Some(runtime_log::Error::ChatNotFound(_))
    )
}

fn is_damaged(error: &anyhow::Error) -> bool {
    matches!(error.downcast_ref(), Some(runtime_index::Error::Damaged))
}

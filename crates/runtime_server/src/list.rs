use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use runtime_log::{ChatState, Error, Log, Result};
use runtime_protocol::{
    command::{ChatSummary, FromServer, Reply},
    id::{ChatId, Tag},
    log::Status,
};
use tokio::sync::{
    broadcast::{Receiver, error::RecvError},
    mpsc, watch,
};

use crate::{blocking::blocking, changes::Changes, network::Network, reader::Reader};

/// The chats with all of these tags that `reader` may open.
pub async fn list(log: Arc<Log>, reader: &Reader, tags: BTreeSet<Tag>) -> Result<Vec<ChatSummary>> {
    let chats = blocking(move || log.chats(&tags)).await?;
    Ok(chats
        .into_iter()
        .filter(|(chat, state)| reader.may_open(*chat, state.group).is_ok())
        .map(|(chat, state)| summarise(reader.network(), chat, state))
        .collect())
}

fn summarise(network: &Network, chat: ChatId, state: ChatState) -> ChatSummary {
    let place = network.chosen_place(chat, &state);
    let title = state.title().map(str::to_owned);
    let status = shown_status(&state);
    let started = state.agent.map(|agent| agent.harness);
    ChatSummary {
        chat,
        machine: network.owner_of(chat),
        place: place.unwrap_or_else(|_| state.place.clone()),
        path: state.path,
        agent: started.or_else(|| state.chosen_agent.map(|agent| agent.harness)),
        title,
        group: state.group,
        status,
        folder: state.folder,
        tags: state.tags,
        last_active: state.last_turn,
        archived: state.archived,
        repository: state.repository,
    }
}

/// The status that apps are sent. A chat whose repository could not be cloned has failed for
/// them, while its log says that it is paused.
pub fn shown_status(state: &ChatState) -> Status {
    let has_no_clone = state.paused.as_ref().is_some_and(|it| it.clone_failed);
    match state.status() {
        Status::Paused if has_no_clone => Status::Failed,
        status => status,
    }
}

/// Sends one client the chats that have all of some tags, and then each change
/// to one of them.
pub struct FollowingList {
    log: Arc<Log>,
    reader: Reader,
    settings: watch::Receiver<()>,
    rights: watch::Receiver<()>,
    tags: BTreeSet<Tag>,
    changes: Receiver<ChatId>,
    known: BTreeMap<ChatId, ChatSummary>,
    /// Those that are read on another machine, which `LiveList` tells of.
    elsewhere: BTreeSet<ChatId>,
    to_client: mpsc::Sender<FromServer>,
}

impl FollowingList {
    /// Returns the list as it is now, to be sent before running this.
    pub async fn begin(
        log: Arc<Log>,
        reader: Reader,
        tags: BTreeSet<Tag>,
        changes: &Changes,
        to_client: mpsc::Sender<FromServer>,
    ) -> Result<(Reply, Self)> {
        let changes = changes.follow();
        let settings = reader.network().follow_settings();
        let rights = reader.network().follow_rights();
        let chats = list(log.clone(), &reader, tags.clone()).await?;
        let known = chats.iter().map(|chat| (chat.chat, chat.clone())).collect();
        let following = Self {
            log,
            settings,
            rights,
            reader,
            tags,
            changes,
            known,
            elsewhere: BTreeSet::new(),
            to_client,
        };
        Ok((Reply::Chats(chats), following))
    }

    pub async fn run(mut self) {
        loop {
            let result = tokio::select! {
                changed = self.changes.recv() => match changed {
                    Ok(chat) => self.report(chat).await,
                    Err(RecvError::Lagged(_)) => self.catch_up().await,
                    Err(RecvError::Closed) => return,
                },
                Ok(()) = self.settings.changed() => self.catch_up().await,
                Ok(()) = self.rights.changed() => self.report_closed().await,
            };
            match result {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => return eprintln!("Stopped following the list of chats: {error}"),
            }
        }
    }

    /// False once the client is gone.
    async fn catch_up(&mut self) -> Result<bool> {
        let listed = list(self.log.clone(), &self.reader, self.tags.clone()).await?;
        let mut chats: BTreeSet<ChatId> = self.known.keys().copied().collect();
        chats.extend(listed.iter().map(|chat| chat.chat));
        for chat in chats {
            if !self.report(chat).await? {
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Reports those that another machine runs now and that may not be shown here any more.
    /// False once the client is gone.
    async fn report_closed(&mut self) -> Result<bool> {
        let listed = self.known.values();
        let listed = listed.filter(|it| !self.elsewhere.contains(&it.chat));
        let closed = listed.filter(|it| self.reader.may_open(it.chat, it.group).is_err());
        let closed: Vec<_> = closed.map(|it| it.chat).collect();
        for chat in closed {
            if !self.report(chat).await? {
                return Ok(false);
            }
        }

        Ok(true)
    }

    async fn report(&mut self, chat: ChatId) -> Result<bool> {
        let log = self.log.clone();
        let state = match blocking(move || log.state(chat)).await {
            Ok(state) => state,
            Err(Error::ChatNotFound(_)) => {
                return self.send_gone(chat).await;
            }
            Err(error) => return Err(error),
        };
        if self.reader.may_open(chat, state.group).is_err() {
            if self.reader.may_open_elsewhere(chat).is_some() {
                self.elsewhere.insert(chat);
                return Ok(true);
            }

            return self.send_gone(chat).await;
        }

        let summary = summarise(self.reader.network(), chat, state);
        let before = self.known.get(&chat);
        let is_listed = summary.tags.is_superset(&self.tags);
        let is_back = self.elsewhere.remove(&chat);
        let is_news = is_back || before != Some(&summary);
        if !is_news || (before.is_none() && !is_listed) {
            return Ok(true);
        }

        if is_listed {
            self.known.insert(chat, summary.clone());
        } else {
            self.known.remove(&chat);
        }

        Ok(self.send(FromServer::ChatChanged(summary)).await)
    }

    /// False once the client is gone.
    async fn send_gone(&mut self, chat: ChatId) -> Result<bool> {
        let was_listed = self.known.remove(&chat).is_some();
        Ok(!was_listed || self.send(FromServer::ChatGone { chat }).await)
    }

    async fn send(&self, message: FromServer) -> bool {
        self.to_client.send(message).await.is_ok()
    }
}

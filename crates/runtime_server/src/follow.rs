use std::{future::pending, sync::Arc, time::Duration};

use runtime_log::{Change, ChatState, Follower, Log, NewestPart, Page, Result};
use runtime_protocol::{
    command::{ChatProgress, CommandError, FollowFrom, FromServer, Reply},
    id::{ChatId, GroupId, Mark},
    log::Status,
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, timeout_at},
};

use crate::{
    blocking::blocking,
    changes::Changes,
    list::shown_status,
    network::out_of_contact,
    news::Known,
    reader::Reader,
    refusal::{on_its_way, refused},
    rights::Right,
};

const LARGEST_PAGE: usize = 500;
const LOG_ARRIVES_WITHIN: Duration = Duration::from_secs(5);

/// Returns once this machine has the log of a chat that `reader` may open. Waits for it, but
/// not for long, if the chat was given to this machine and has not arrived yet. Asks the
/// control plane if this machine has not heard of the chat.
pub async fn wait_for_log(
    log: &Arc<Log>,
    reader: &Reader,
    chat: ChatId,
    changes: &Changes,
) -> std::result::Result<(), CommandError> {
    let mut changes = changes.follow();
    let until = Instant::now() + LOG_ARRIVES_WITHIN;
    let mut has_asked = false;
    loop {
        let reading = log.clone();
        let error = match blocking(move || reading.state(chat)).await {
            Ok(state) => return reader.may_open(chat, state.group),
            Err(error) => error,
        };
        let network = reader.network();
        let is_given = matches!(network.right(chat), Right::Owned { .. });
        let is_missing = matches!(error, runtime_log::Error::ChatNotFound(_));
        let can_ask = !has_asked && network.machine().is_some();
        if !is_missing || !(is_given || can_ask) {
            return Err(refused(error));
        }

        if !is_given {
            has_asked = true;
            let network = network.clone();
            let asking = tokio::spawn(async move { network.renew_right().await });
            let Ok(Ok(renewed)) = timeout_at(until, asking).await else {
                return Err(out_of_contact());
            };
            renewed?;
            continue;
        }

        if let Some(group) = network.recorded_group(chat) {
            reader.may_open(chat, group)?;
        }

        let heard = timeout_at(until, changes.recv()).await;
        if heard.is_err() {
            return Err(on_its_way());
        }
    }
}

/// Sends one client a chat's entries, and then each new one.
///
/// It reads them from the log and keeps nothing for later, so a slow client
/// neither misses an entry nor holds up the chat.
pub struct Following {
    chat: ChatId,
    group: Option<GroupId>,
    log: Arc<Log>,
    reader: Reader,
    settings: watch::Receiver<()>,
    rights: watch::Receiver<()>,
    changes: Follower,
    from: FollowFrom,
    /// What the client gets first, if its answer says what came before.
    first: Option<(Page, ChatState)>,
    status: Status,
    news: watch::Receiver<Known>,
    /// What the client was told that the chat waits for, and does.
    told: (Option<String>, Option<ChatProgress>),
    /// The entry the client was told its history ends at, until it has it.
    awaited: Option<Mark>,
    to_client: mpsc::Sender<FromServer>,
}

impl Following {
    /// Returns what to answer the client before running this.
    pub async fn begin(
        log: Arc<Log>,
        reader: Reader,
        chat: ChatId,
        from: FollowFrom,
        to_client: mpsc::Sender<FromServer>,
    ) -> Result<(Reply, Self)> {
        let reading = log.clone();
        let (changes, state, newest) = blocking(move || {
            let changes = reading.follow(chat)?;
            let FollowFrom::Newest(count) = from else {
                return Result::Ok((changes, reading.state(chat)?, None));
            };
            let NewestPart {
                page,
                context,
                state,
            } = reading.newest_part(chat, count)?;
            Ok((changes, state, Some((page, context))))
        })
        .await?;
        let (page, context) = newest.unzip();
        let status = shown_status(&state);
        let news = reader.network().news().follow();
        let progress = news_of(&news.borrow(), chat, &state).1;
        let reply = Reply::Following {
            newest: Some(state.newest),
            status,
            progress: progress.clone(),
            context,
        };
        let following = Self {
            chat,
            group: state.group,
            log,
            settings: reader.network().follow_settings(),
            rights: reader.network().follow_rights(),
            reader,
            changes,
            from,
            first: page.map(|page| (page, state.clone())),
            status,
            news,
            told: (None, progress),
            awaited: Some(state.newest),
            to_client,
        };
        Ok((reply, following))
    }

    /// Returns the newest entry that the client has, and the status, once the chat has to be
    /// read on another machine.
    pub async fn run(mut self) -> Option<(Option<Mark>, Status)> {
        let result = self.send_until_gone().await;
        if let Err(error) = &result {
            eprintln!("Stopped following chat {}: {error}", self.chat);
        }

        let seen = match self.from {
            FollowFrom::After(mark) => Some(mark),
            FollowFrom::Start | FollowFrom::Newest(_) => None,
        };
        let goes_on = self.reader.may_open_elsewhere(self.chat).is_some();
        (goes_on && !self.to_client.is_closed()).then_some((seen, self.status))
    }

    async fn send_until_gone(&mut self) -> Result<()> {
        loop {
            let Some((page, state)) = self.read().await? else {
                if self.reader.may_open_elsewhere(self.chat).is_some() {
                    return Ok(());
                }

                self.send(FromServer::ChatGone { chat: self.chat }).await;
                return Ok(());
            };
            let end = page.end();
            let is_up_to_date = end == Some(page.newest);
            let status = shown_status(&state);
            let has_awaited = page.after == self.awaited
                || page
                    .entries
                    .iter()
                    .any(|it| Some(it.mark()) == self.awaited);
            if has_awaited {
                self.awaited = None;
            }

            if let FollowFrom::After(mark) = self.from
                && page.after != Some(mark)
            {
                let rewound = FromServer::Rewound {
                    chat: self.chat,
                    to: page.after.map(|after| after.position),
                };
                if !self.send(rewound).await {
                    return Ok(());
                }

                self.awaited = None;
            }

            if !page.entries.is_empty() {
                let entries = FromServer::Entries {
                    chat: self.chat,
                    entries: page.entries,
                };
                if !self.send(entries).await {
                    return Ok(());
                }
            }

            self.from = end.map_or(FollowFrom::Start, FollowFrom::After);
            if !is_up_to_date {
                continue;
            }

            if self.awaited.take().is_some() {
                let rewound = FromServer::Rewound {
                    chat: self.chat,
                    to: end.map(|end| end.position),
                };
                if !self.send(rewound).await {
                    return Ok(());
                }
            }

            let news = news_of(&self.news.borrow_and_update(), self.chat, &state);
            let is_news = (self.status, &self.told) != (status, &news);
            if is_news && state.newest == page.newest {
                self.status = status;
                self.told.clone_from(&news);
                let (waits_for, progress) = news;
                let changed = FromServer::StatusChanged {
                    chat: self.chat,
                    status,
                    waits_for,
                    progress,
                };
                if !self.send(changed).await {
                    return Ok(());
                }
            }

            let change = tokio::select! {
                change = self.changes.changed(end) => change,
                _ = self.settings.changed() => continue,
                () = until_closed(&mut self.rights, &self.reader, self.chat, self.group) => continue,
                Ok(()) = self.news.changed() => continue,
            };
            match change {
                Change::Entries => {}
                Change::Deleted => {
                    self.send(FromServer::ChatGone { chat: self.chat }).await;
                    return Ok(());
                }
                Change::Closed => return Ok(()),
            }
        }
    }

    /// `None` once the chat was deleted or may not be opened here any more.
    async fn read(&mut self) -> Result<Option<(Page, ChatState)>> {
        self.settings.borrow_and_update();
        self.rights.borrow_and_update();
        if self.reader.may_open(self.chat, self.group).is_err() {
            return Ok(None);
        }

        if let Some(first) = self.first.take() {
            return Ok(Some(first));
        }

        let (log, chat, from) = (self.log.clone(), self.chat, self.from);
        let read = blocking(move || {
            let page = log.read(chat, from, LARGEST_PAGE)?;
            Ok((page, log.state(chat)?))
        })
        .await;
        match read {
            Ok(read) => Ok(Some(read)),
            Err(runtime_log::Error::ChatNotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn send(&self, message: FromServer) -> bool {
        self.to_client.send(message).await.is_ok()
    }
}

/// Returns once another machine runs the chat and this one may not show its log any more.
async fn until_closed(
    rights: &mut watch::Receiver<()>,
    reader: &Reader,
    chat: ChatId,
    group: Option<GroupId>,
) {
    while rights.changed().await.is_ok() {
        if reader.may_open(chat, group).is_err() {
            return;
        }
    }

    pending().await
}

/// What the chat waits for, and what it does. A machine that had the chat before its log went on
/// elsewhere has nothing to say any more.
fn news_of(
    known: &Known,
    chat: ChatId,
    state: &ChatState,
) -> (Option<String>, Option<ChatProgress>) {
    let news = known.of(chat).filter(|it| it.term >= state.newest.term);
    news.map(|it| (it.waits_for.clone(), it.progress.clone()))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::{
        collections::BTreeSet,
        path::{Path, PathBuf},
        pin::pin,
    };

    use runtime_protocol::{
        command::{Context, ErrorReason},
        id::{Position, Tag, Term, Timestamp},
        log::{ChatCreated, ChatFolder, Event, TagsChanged},
        settings::PlaceChoice,
    };
    use tokio::time::timeout;

    use super::*;
    use crate::network::{ChatChange, Network};

    const AT: Timestamp = Timestamp(0);

    fn new_chat() -> ChatCreated {
        ChatCreated {
            group: None,
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            agent: None,
        }
    }

    async fn network_of_atlas(folder: &Path) -> Network {
        let opened = Network::open(folder, PathBuf::new(), false, "1.0.0");
        let (network, _arriving) = opened.await.unwrap();
        network.create("atlas".to_owned()).await.unwrap();
        network
    }

    fn tagged(tag: &str) -> Event {
        let tags = BTreeSet::from([Tag::new(tag)]);
        TagsChanged { tags }.into()
    }

    #[tokio::test]
    async fn a_chat_that_was_given_to_this_machine_is_opened_once_its_log_is_here() {
        let folder = tempfile::tempdir().unwrap();
        let network = network_of_atlas(folder.path()).await;
        let log = Arc::new(Log::open(folder.path().join("log")).unwrap());
        let (reader, changes) = (Reader::here(network.clone()), Changes::new());
        let chat = ChatId::generate();
        let never_there = wait_for_log(&log, &reader, chat, &changes).await;
        assert_eq!(never_there.unwrap_err().reason, ErrorReason::ChatNotFound);
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        network.change_chat(chat, create).await.unwrap();

        let mut opening = pin!(wait_for_log(&log, &reader, chat, &changes));
        let early = timeout(Duration::from_millis(100), &mut opening).await;
        assert!(early.is_err(), "{early:?}");
        changes.publish(ChatId::generate());
        log.create_chat(chat, Term::FIRST, AT, &new_chat()).unwrap();
        changes.publish(chat);

        opening.await.unwrap();
    }

    #[tokio::test]
    async fn a_chat_whose_log_does_not_arrive_is_not_called_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let network = network_of_atlas(folder.path()).await;
        let log = Arc::new(Log::open(folder.path().join("log")).unwrap());
        let chat = ChatId::generate();
        let create = ChatChange::create(None, &ChatFolder::Throwaway, PlaceChoice::default());
        network.change_chat(chat, create).await.unwrap();
        let (reader, changes) = (Reader::here(network), Changes::new());

        tokio::time::pause();
        let opened = wait_for_log(&log, &reader, chat, &changes).await;

        assert_eq!(opened.unwrap_err(), on_its_way());
    }

    #[tokio::test]
    async fn a_client_does_not_wait_for_an_entry_that_was_rewound() {
        let folder = tempfile::tempdir().unwrap();
        let atlas = Arc::new(Log::open(folder.path().join("atlas")).unwrap());
        let orion = Log::open(folder.path().join("orion")).unwrap();
        let chat = ChatId::generate();
        atlas
            .create_chat(chat, Term::FIRST, AT, &new_chat())
            .unwrap();
        let held = orion.held(chat).unwrap();
        let batch = atlas.missing(chat, Term::FIRST, &held).unwrap();
        orion.receive(chat, Term::FIRST, &batch.unwrap()).unwrap();
        let shared = orion.state(chat).unwrap().newest;
        let lost = [tagged("one"), tagged("two"), tagged("three")];
        atlas.append(chat, Term::FIRST, AT, &lost, None).unwrap();

        let (to_client, mut messages) = mpsc::channel(16);
        let from = FollowFrom::Start;
        let (network, _arriving) = Network::open(folder.path(), "".into(), false, "1.0.0")
            .await
            .unwrap();
        let reader = Reader::here(network);
        let following = Following::begin(atlas.clone(), reader, chat, from, to_client);
        let (reply, following) = following.await.unwrap();
        let Reply::Following { newest, .. } = reply else {
            panic!("expected to follow, got {reply:?}");
        };
        assert_eq!(newest.unwrap().position, Position(4));
        let second = Term(2);
        let event = tagged("four");
        orion.take_over(chat, second, AT, shared, &event).unwrap();
        let held = atlas.held(chat).unwrap();
        let batch = orion.missing(chat, second, &held).unwrap();
        atlas.receive(chat, second, &batch.unwrap()).unwrap();
        let task = tokio::spawn(following.run());

        let entries = messages.recv().await.unwrap();
        let rewound = messages.recv().await.unwrap();

        assert!(matches!(entries, FromServer::Entries { entries, .. } if entries.len() == 2));
        let to = Some(Position(2));
        assert_eq!(rewound, FromServer::Rewound { chat, to });
        task.abort();
    }

    #[tokio::test]
    async fn an_entry_that_is_added_while_following_begins_comes_after_the_first_part() {
        let folder = tempfile::tempdir().unwrap();
        let log = Arc::new(Log::open(folder.path().join("log")).unwrap());
        let chat = ChatId::generate();
        log.create_chat(chat, Term::FIRST, AT, &new_chat()).unwrap();
        let tags = [tagged("one"), tagged("two"), tagged("three")];
        let entries = log.append(chat, Term::FIRST, AT, &tags, None).unwrap();
        let (_network, context, following, mut messages) =
            follow_newest(folder.path(), &log, chat, 2).await;

        let added = [tagged("four")];
        let added = log.append(chat, Term::FIRST, AT, &added, None).unwrap();
        let task = tokio::spawn(following.run());

        let first = messages.recv().await.unwrap();
        let second = messages.recv().await.unwrap();
        assert!(context.has_earlier);
        let entries = entries[1..].to_vec();
        assert_eq!(first, FromServer::Entries { chat, entries });
        let entries = added;
        assert_eq!(second, FromServer::Entries { chat, entries });
        task.abort();
    }

    #[tokio::test]
    async fn a_rewind_to_before_the_first_part_sends_everything_after_it() {
        let folder = tempfile::tempdir().unwrap();
        let atlas = Arc::new(Log::open(folder.path().join("atlas")).unwrap());
        let orion = Log::open(folder.path().join("orion")).unwrap();
        let chat = ChatId::generate();
        atlas
            .create_chat(chat, Term::FIRST, AT, &new_chat())
            .unwrap();
        let held = orion.held(chat).unwrap();
        let batch = atlas.missing(chat, Term::FIRST, &held).unwrap();
        orion.receive(chat, Term::FIRST, &batch.unwrap()).unwrap();
        let shared = orion.state(chat).unwrap().newest;
        let lost = [tagged("one"), tagged("two"), tagged("three")];
        let lost = atlas.append(chat, Term::FIRST, AT, &lost, None).unwrap();
        let (_network, _, following, mut messages) =
            follow_newest(folder.path(), &atlas, chat, 1).await;
        let task = tokio::spawn(following.run());
        let first = messages.recv().await.unwrap();

        let second = Term(2);
        let event = tagged("four");
        let replacing = orion.take_over(chat, second, AT, shared, &event).unwrap();
        let held = atlas.held(chat).unwrap();
        let batch = orion.missing(chat, second, &held).unwrap();
        atlas.receive(chat, second, &batch.unwrap()).unwrap();
        let rewound = messages.recv().await.unwrap();
        let after = messages.recv().await.unwrap();

        let entries = lost[2..].to_vec();
        assert_eq!(first, FromServer::Entries { chat, entries });
        let to = Some(shared.position);
        assert_eq!(rewound, FromServer::Rewound { chat, to });
        let entries = vec![replacing];
        assert_eq!(after, FromServer::Entries { chat, entries });
        task.abort();
    }

    async fn follow_newest(
        folder: &Path,
        log: &Arc<Log>,
        chat: ChatId,
        count: u32,
    ) -> (Network, Context, Following, mpsc::Receiver<FromServer>) {
        let opened = Network::open(folder, PathBuf::new(), false, "1.0.0");
        let (network, _arriving) = opened.await.unwrap();
        let (to_client, messages) = mpsc::channel(16);
        let (from, reader) = (FollowFrom::Newest(count), Reader::here(network.clone()));
        let following = Following::begin(log.clone(), reader, chat, from, to_client);
        let (reply, following) = following.await.unwrap();
        let Reply::Following {
            context: Some(context),
            ..
        } = reply
        else {
            panic!("expected a context, got {reply:?}");
        };
        (network, context, following, messages)
    }
}

use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use runtime_protocol::{
    command::ChatProgress,
    id::{ChatId, MachineId, Term},
};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// What another machine said counts this long, unless it says it again.
const COUNTS_FOR: Duration = Duration::from_secs(15);

/// What a chat does or waits for and its log does not say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct News {
    /// The term in which the machine that says it has the chat, or gets it.
    pub term: Term,
    /// Why the next message has not started, for a person to read.
    pub waits_for: Option<String>,
    pub progress: Option<ChatProgress>,
}

impl News {
    fn is_empty(&self) -> bool {
        self.waits_for.is_none() && self.progress.is_none()
    }
}

pub type NewsOfChats = BTreeMap<ChatId, News>;

/// The news of the chats of every machine.
#[derive(Clone, Default)]
pub struct Known {
    pub own: NewsOfChats,
    told: BTreeMap<MachineId, (Instant, NewsOfChats)>,
}

impl Known {
    /// Of the machine that got the chat last.
    pub fn of(&self, chat: ChatId) -> Option<&News> {
        let told = self.told.values();
        let told = told.filter(|(at, _)| at.elapsed() < COUNTS_FOR);
        let told = told.filter_map(|(_, news)| news.get(&chat));
        told.chain(self.own.get(&chat)).max_by_key(|it| it.term)
    }
}

#[derive(Default)]
pub struct AllNews(watch::Sender<Known>);

impl AllNews {
    pub fn follow(&self) -> watch::Receiver<Known> {
        self.0.subscribe()
    }

    /// Says what a chat of this machine does. Replaces what was said before.
    pub fn tell(&self, chat: ChatId, news: News) {
        self.0.send_if_modified(|known| {
            let before = known.own.remove(&chat);
            let now = Some(news).filter(|news| !news.is_empty());
            let is_new = before != now;
            known.own.extend(now.map(|news| (chat, news)));
            is_new
        });
    }

    /// Has the last news of a chat count until `to`, which gets the chat, has some.
    pub fn hand_on(&self, chat: ChatId, to: &MachineId) {
        self.0.send_modify(|known| {
            if let Some(news) = known.own.remove(&chat) {
                let told = known.told.entry(to.clone());
                let (at, told) = told.or_insert_with(|| (Instant::now(), BTreeMap::new()));
                *at = Instant::now();
                told.insert(chat, news);
            }
        });
    }

    /// Takes everything that another machine has to say.
    pub fn hear(&self, from: MachineId, news: NewsOfChats) {
        self.0.send_if_modified(|known| {
            let before = known.told.remove(&from).map(|(_, news)| news);
            let is_new = before.unwrap_or_default() != news;
            if !news.is_empty() {
                known.told.insert(from, (Instant::now(), news));
            }

            is_new
        });
    }

    /// Wakes those who follow news that a machine has not repeated.
    pub fn forget_old(&self) {
        self.0.send_if_modified(|known| {
            let before = known.told.len();
            known.told.retain(|_, (at, _)| at.elapsed() < COUNTS_FOR);
            known.told.len() < before
        });
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_mesh::SecretKey;

    use super::*;

    fn machine() -> MachineId {
        SecretKey::generate().machine()
    }

    fn moving(term: Term, text: &str) -> News {
        News {
            term,
            waits_for: None,
            progress: Some(ChatProgress {
                text: text.to_owned(),
                amount: None,
                percent: None,
            }),
        }
    }

    fn text(news: &AllNews, chat: ChatId) -> Option<String> {
        let known = news.0.borrow();
        let progress = known.of(chat)?.progress.as_ref();
        progress.map(|it| it.text.clone())
    }

    #[test]
    fn a_chat_that_moves_has_news_until_its_new_machine_ends_them() {
        let (news, chat, orion) = (AllNews::default(), ChatId::generate(), machine());
        let second = Term(2);
        news.tell(chat, moving(Term::FIRST, "Moving to orion"));

        news.hand_on(chat, &orion);
        assert_eq!(text(&news, chat).unwrap(), "Moving to orion");
        let starting = BTreeMap::from([(chat, moving(second, "Starting Codex"))]);
        news.hear(orion.clone(), starting);
        assert_eq!(text(&news, chat).unwrap(), "Starting Codex");
        news.hear(orion, BTreeMap::new());

        assert_eq!(text(&news, chat), None);
    }

    #[test]
    fn the_machine_that_got_a_chat_last_says_what_it_does() {
        let (news, chat) = (AllNews::default(), ChatId::generate());
        news.tell(chat, moving(Term(2), "Moving to orion"));

        news.hear(
            machine(),
            [(chat, moving(Term(3), "Saving the chat"))].into(),
        );
        assert_eq!(text(&news, chat).unwrap(), "Saving the chat");
        news.tell(chat, moving(Term(4), "Starting Codex"));

        assert_eq!(text(&news, chat).unwrap(), "Starting Codex");
    }
}

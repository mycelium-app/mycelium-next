//! What each phone is to show of the chats that this machine runs, and what it shows.
//! Nothing here asks a phone. `notifications.rs` does.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use runtime_protocol::{
    id::{ChatId, MachineId, Mark},
    notifications::Show,
};
use tokio::sync::Notify;

/// What a phone has to hear next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum News {
    Show(Show),
    Withdraw(ChatId),
}

#[derive(Default)]
struct Phone {
    wanted: BTreeMap<ChatId, Show>,
    /// `None` if the phone was asked to show something and did not answer.
    shown: BTreeMap<ChatId, Option<Mark>>,
    changed: Arc<Notify>,
    is_served: bool,
    /// The apps whose last notice it showed. It may not have every app.
    rings: BTreeSet<String>,
}

impl Phone {
    fn news(&self) -> Option<News> {
        let is_new = |show: &&Show| self.shown.get(&show.chat) != Some(&Some(show.about));
        if let Some(show) = self.wanted.values().find(is_new) {
            return Some(News::Show(show.clone()));
        }

        let mut shown = self.shown.keys();
        let over = shown.find(|chat| !self.wanted.contains_key(chat))?;
        Some(News::Withdraw(*over))
    }
}

#[derive(Default)]
pub struct Phones(BTreeMap<MachineId, Phone>);

impl Phones {
    /// These phones show it in place of what was told of the chat before. The others show
    /// nothing of the chat any more.
    pub fn show(&mut self, phones: Vec<MachineId>, show: &Show) {
        self.withdraw(show.chat);
        for phone in phones {
            let phone = self.0.entry(phone).or_default();
            phone.wanted.insert(show.chat, show.clone());
        }
    }

    pub fn withdraw(&mut self, chat: ChatId) {
        for phone in self.0.values_mut() {
            phone.wanted.remove(&chat);
        }
    }

    /// Unless something newer is to be shown of the chat.
    pub fn withdraw_told(&mut self, told: &Show) {
        for phone in self.0.values_mut() {
            if phone.wanted.get(&told.chat) == Some(told) {
                phone.wanted.remove(&told.chat);
            }
        }
    }

    /// Whether one of these phones showed the last that it was told of this app.
    pub fn ring(&self, phones: &[MachineId], app: &str) -> bool {
        let mut known = phones.iter().filter_map(|phone| self.0.get(phone));
        known.any(|phone| phone.rings.contains(app))
    }

    /// The phone was not reached.
    pub fn missed(&mut self, phone: &MachineId) {
        if let Some(phone) = self.0.get_mut(phone) {
            phone.rings.clear();
        }
    }

    /// The phones with news that nobody brings to them yet. From now on the caller does.
    /// Those who bring news to the others hear of it.
    pub fn begin_to_serve(&mut self) -> Vec<MachineId> {
        let mut unserved = Vec::new();
        for (machine, phone) in &mut self.0 {
            if phone.news().is_none() {
                continue;
            }

            if phone.is_served {
                phone.changed.notify_one();
            } else {
                phone.is_served = true;
                unserved.push(machine.clone());
            }
        }

        unserved
    }

    /// Without news nobody serves the phone from now on. With them, also returns what wakes
    /// when there are others.
    pub fn go_on(&mut self, phone: &MachineId) -> Option<(News, Arc<Notify>)> {
        let known = self.0.get_mut(phone)?;
        if let Some(news) = known.news() {
            return Some((news, known.changed.clone()));
        }

        known.is_served = false;
        None
    }

    /// The phone is about to be asked, and may show it even if its answer is lost.
    pub fn may_show(&mut self, phone: &MachineId, chat: ChatId) {
        if let Some(phone) = self.0.get_mut(phone) {
            phone.shown.insert(chat, None);
        }
    }

    pub fn shows(&mut self, phone: &MachineId, show: &Show) {
        if let Some(phone) = self.0.get_mut(phone) {
            phone.shown.insert(show.chat, Some(show.about));
            phone.rings.insert(show.app.clone());
        }
    }

    pub fn shows_nothing(&mut self, phone: &MachineId, chat: ChatId) {
        if let Some(phone) = self.0.get_mut(phone) {
            phone.shown.remove(&chat);
        }
    }

    /// The phone does not show it, and is not asked again.
    pub fn give_up(&mut self, phone: &MachineId, show: &Show) {
        if let Some(phone) = self.0.get_mut(phone) {
            phone.rings.remove(&show.app);
        }

        self.shows_nothing(phone, show.chat);
        if let Some(phone) = self.0.get_mut(phone)
            && phone.wanted.get(&show.chat) == Some(show)
        {
            phone.wanted.remove(&show.chat);
        }
    }

    pub fn forget(&mut self, phone: &MachineId) {
        self.0.remove(phone);
    }

    /// What phones are to show of the chat. It is the same on all of them.
    pub fn told(&self, chat: ChatId) -> Option<&Show> {
        self.0.values().find_map(|phone| phone.wanted.get(&chat))
    }

    pub fn chats(&self) -> BTreeSet<ChatId> {
        let wanted = self.0.values().flat_map(|phone| phone.wanted.keys());
        wanted.copied().collect()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use runtime_protocol::id::{Position, Term};

    use super::*;

    fn show(chat: ChatId, position: u64) -> Show {
        Show {
            chat,
            app: "chat".to_owned(),
            title: "Plan the harbour".to_owned(),
            text: "Finished".to_owned(),
            about: Mark {
                position: Position(position),
                term: Term::FIRST,
            },
            is_question: false,
            needs_person: false,
            question: None,
            sound: false,
        }
    }

    fn next(phones: &mut Phones, phone: &MachineId) -> Option<News> {
        phones.go_on(phone).map(|(news, _)| news)
    }

    #[test]
    fn a_phone_hears_what_is_new_and_then_what_is_over() {
        let (mut phones, willow) = (Phones::default(), MachineId::new("willow"));
        let (first, second) = (show(ChatId::generate(), 1), show(ChatId::generate(), 1));
        phones.show(vec![willow.clone()], &first);
        assert_eq!(phones.begin_to_serve(), std::slice::from_ref(&willow));
        phones.shows(&willow, &first);
        phones.show(vec![willow.clone()], &second);
        phones.withdraw(first.chat);
        assert!(phones.begin_to_serve().is_empty());

        assert_eq!(next(&mut phones, &willow), Some(News::Show(second.clone())));
        phones.shows(&willow, &second);
        assert_eq!(next(&mut phones, &willow), Some(News::Withdraw(first.chat)));
        phones.shows_nothing(&willow, first.chat);
        assert_eq!(next(&mut phones, &willow), None);

        phones.withdraw(second.chat);
        assert_eq!(phones.begin_to_serve(), [willow]);
    }

    #[test]
    fn what_is_over_before_a_phone_was_reached_is_never_told() {
        let (mut phones, willow) = (Phones::default(), MachineId::new("willow"));
        let told = show(ChatId::generate(), 1);
        phones.show(vec![willow.clone()], &told);
        phones.begin_to_serve();

        phones.withdraw(told.chat);

        assert_eq!(next(&mut phones, &willow), None);
    }

    #[test]
    fn a_phone_that_may_have_shown_it_is_asked_again_and_told_when_it_is_over() {
        let (mut phones, willow) = (Phones::default(), MachineId::new("willow"));
        let told = show(ChatId::generate(), 1);
        phones.show(vec![willow.clone()], &told);
        phones.may_show(&willow, told.chat);

        assert_eq!(next(&mut phones, &willow), Some(News::Show(told.clone())));
        phones.withdraw(told.chat);
        assert_eq!(next(&mut phones, &willow), Some(News::Withdraw(told.chat)));
    }

    #[test]
    fn a_phone_rings_from_the_first_notice_it_shows_until_it_is_missed() {
        let (mut phones, willow) = (Phones::default(), MachineId::new("willow"));
        let all = [willow.clone()];
        let told = show(ChatId::generate(), 1);
        phones.show(all.to_vec(), &told);
        assert!(!phones.ring(&all, "chat"));

        phones.shows(&willow, &told);
        assert!(phones.ring(&all, "chat"));

        let of_notes = Show {
            app: "notes".to_owned(),
            ..show(ChatId::generate(), 1)
        };
        phones.give_up(&willow, &of_notes);
        assert!(phones.ring(&all, "chat"));
        assert!(!phones.ring(&all, "notes"));

        phones.missed(&willow);
        assert!(!phones.ring(&all, "chat"));
    }

    #[test]
    fn a_newer_notice_takes_the_place_of_the_one_on_the_phone() {
        let (mut phones, willow) = (Phones::default(), MachineId::new("willow"));
        let (chat, orion) = (ChatId::generate(), MachineId::new("orion"));
        let both = vec![willow.clone(), orion.clone()];
        phones.show(both, &show(chat, 1));
        phones.shows(&willow, &show(chat, 1));
        phones.shows(&orion, &show(chat, 1));

        phones.show(vec![willow.clone()], &show(chat, 2));

        assert_eq!(next(&mut phones, &willow), Some(News::Show(show(chat, 2))));
        assert_eq!(next(&mut phones, &orion), Some(News::Withdraw(chat)));
        phones.give_up(&willow, &show(chat, 1));
        assert_eq!(next(&mut phones, &willow), Some(News::Show(show(chat, 2))));
        phones.give_up(&willow, &show(chat, 2));
        assert_eq!(next(&mut phones, &willow), None);
    }
}

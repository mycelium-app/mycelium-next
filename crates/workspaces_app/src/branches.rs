//! The branch that is checked out in the folder of each workspace.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use gpui_kit::*;
use runtime_protocol::{id::ChatId, log::ChatFolder};
use ui_chat::chats::Chats;
use workspaces_protocol::message::{Reply, Request};

use crate::{
    listing::is_assistant,
    servers::{On, Said, Servers},
};

pub struct Branches {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    known: HashMap<ChatId, String>,
    /// The chats that were last asked about, by their machine.
    asked: BTreeMap<On, BTreeSet<ChatId>>,
}

impl Branches {
    pub fn new(chats: Entity<Chats>, servers: Entity<Servers>, cx: &mut Context<Self>) -> Self {
        cx.observe(&servers, |this, _, cx| this.follow(cx)).detach();
        cx.subscribe(&servers, |this, _, said: &Said, cx| match said {
            Said::FolderChanged(chat) => this.read_one(*chat, cx),
            Said::Lost(on) => {
                this.asked.remove(on);
            }
            Said::Output { .. } | Said::TerminalEnded { .. } | Said::ArtefactsChanged => {}
        })
        .detach();
        Self {
            chats,
            servers,
            known: HashMap::new(),
            asked: BTreeMap::new(),
        }
    }

    pub fn of(&self, chat: ChatId) -> Option<&str> {
        self.known.get(&chat).map(String::as_str)
    }

    /// Reads those of every workspace again.
    pub fn read_all(&mut self, cx: &mut Context<Self>) {
        self.asked.clear();
        self.follow(cx);
    }

    /// Reads those of workspaces that are new.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if !self.servers.read(cx).is_in_reach() {
            return;
        }

        let chats = self.chats.read(cx);
        let online = |on: &On| {
            let mut machines = chats.machines().iter();
            on.as_ref()
                .is_none_or(|on| machines.any(|known| known.is_online && known.machine == *on))
        };
        let mut wanted: BTreeMap<On, BTreeSet<ChatId>> = BTreeMap::new();
        for summary in chats.list().into_iter().flatten() {
            let has_folder = matches!(summary.folder, ChatFolder::Chosen(_));
            if has_folder && !is_assistant(summary) && online(&summary.machine) {
                let of_machine = wanted.entry(summary.machine.clone()).or_default();
                of_machine.insert(summary.chat);
            }
        }

        for (on, chats) in &wanted {
            let known = self.asked.get(on);
            let new = chats
                .iter()
                .filter(|chat| known.is_none_or(|known| !known.contains(chat)));
            let new: Vec<ChatId> = new.copied().collect();
            if !new.is_empty() {
                self.read(on.clone(), new, cx);
            }
        }

        self.asked = wanted;
    }

    fn read_one(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        let summary = self.chats.read(cx).summary(chat);
        if let Some(on) = summary.map(|summary| summary.machine.clone()) {
            self.read(on, vec![chat], cx);
        }
    }

    fn read(&mut self, on: On, chats: Vec<ChatId>, cx: &mut Context<Self>) {
        let request = Request::Branches {
            chats: chats.clone(),
        };
        let answer = self
            .servers
            .update(cx, |servers, cx| servers.ask(on, request, cx));
        cx.spawn(async move |this, cx| {
            let Ok(Reply::Branches(branches)) = answer.await else {
                return;
            };

            let _ = this.update(cx, |this, cx| {
                for chat in chats {
                    this.known.remove(&chat);
                }

                this.known.extend(branches);
                cx.notify();
            });
        })
        .detach();
    }
}

//! What every part beside a chat needs to ask about the chat's folder.

use std::{path::PathBuf, rc::Rc};

use gpui_kit::*;
use jiff::ZonedDateTime;
use runtime_protocol::{
    id::{ChatId, Timestamp},
    log::ChatFolder,
};
use ui_appearance::{appearance, times};
use ui_chat::{chats::Chats, view::ChatView};
use workspaces_protocol::{files, git, message};

use crate::servers::{On, Servers};

#[derive(Clone)]
pub struct Reach {
    pub chats: Entity<Chats>,
    pub servers: Entity<Servers>,
    pub view: Entity<ChatView>,
    pub now: Rc<dyn Fn() -> ZonedDateTime>,
}

impl Reach {
    /// The machine that has the folder of the chat.
    pub fn machine(&self, chat: ChatId, cx: &App) -> On {
        let summary = self.chats.read(cx).summary(chat);
        summary.and_then(|summary| summary.machine.clone())
    }

    /// The error is for a person to read, as with the others.
    pub fn git(
        &self,
        chat: ChatId,
        request: git::Request,
        cx: &mut App,
    ) -> impl Future<Output = Result<git::Reply, String>> + use<> {
        let on = self.machine(chat, cx);
        self.servers
            .update(cx, |servers, cx| servers.git(on, chat, request, cx))
    }

    pub fn files(
        &self,
        chat: ChatId,
        request: files::Request,
        cx: &mut App,
    ) -> impl Future<Output = Result<files::Reply, String>> + use<> {
        let on = self.machine(chat, cx);
        self.servers
            .update(cx, |servers, cx| servers.files(on, chat, request, cx))
    }

    pub fn ask(
        &self,
        chat: ChatId,
        request: message::Request,
        cx: &mut App,
    ) -> impl Future<Output = Result<message::Reply, String>> + use<> {
        let on = self.machine(chat, cx);
        self.servers
            .update(cx, |servers, cx| servers.ask(on, request, cx))
    }

    /// Where the folder of the chat is, if it is on this computer.
    pub fn local_folder(&self, chat: ChatId, cx: &App) -> Option<PathBuf> {
        let chats = self.chats.read(cx);
        let summary = chats.summary(chat)?;
        let mut machines = chats.machines().iter();
        let is_here = summary.machine.as_ref().is_none_or(|machine| {
            machines.any(|known| known.is_this_machine && known.machine == *machine)
        });
        let chosen = match &summary.folder {
            ChatFolder::Chosen(path) => Some(path),
            ChatFolder::Throwaway => None,
        };
        let path = summary.path.as_ref().or(chosen)?;
        is_here.then(|| PathBuf::from(path))
    }

    /// "3 hours ago", or the time, as the person chose.
    pub fn moment(&self, at: Timestamp, cx: &App) -> String {
        times::moment(at.0, &(self.now)(), appearance(cx).times)
    }
}

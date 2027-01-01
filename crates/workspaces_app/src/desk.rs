//! What Workspaces adds to the view of a chat.

use std::{collections::HashSet, rc::Rc};

use gpui_kit::{component::StyledExt, *};
use runtime_protocol::{
    git::Repository,
    id::{ChatId, GroupId},
};
use ui_appearance::{filled_button, palette};
use ui_artefacts::{
    draw::{kind_icon, kind_name},
    library::Entry,
};
use ui_chat::{
    chats::{Chats, NewPlace},
    transcript::{Detail, Item},
    view::{ChatView, Host},
};
use workspaces_protocol::{STARTED, record::AssistantId};

use crate::{
    assistant_panel::started_row,
    cards::{Cards, access_card, refused_secrets},
    controls::{list_entry, row, text},
    folder_menu::FolderMenu,
    goal::{goal_card, todo_card},
    icons::{self, icon},
    listing,
    place::{self, Place, WorksIn},
    servers::Servers,
    shelf::Shelf,
    widgets::one_line,
    window::{Page, WorkspacesWindow},
};

pub struct Desk {
    pub chats: Entity<Chats>,
    pub servers: Entity<Servers>,
    pub shelf: Entity<Shelf>,
    pub place: Entity<Place>,
    pub folder_menu: Entity<FolderMenu>,
    /// The chats whose to-do list is open.
    pub open_todos: Entity<HashSet<ChatId>>,
    pub cards: Rc<Cards>,
    pub window: WeakEntity<WorkspacesWindow>,
}

impl Desk {
    fn assistant_name(&self, chat: ChatId, cx: &App) -> Option<String> {
        let records = self.servers.read(cx).records();
        let assistant: AssistantId = records.assistant_of(chat)?;
        let (_, assistant) = records.assistant(assistant)?;
        Some(assistant.name.clone())
    }

    /// Buttons that send the message of a schedule now.
    fn schedules(&self, assistant: AssistantId, cx: &App) -> Option<AnyElement> {
        let colours = *palette(cx);
        let records = self.servers.read(cx).records();
        let chat = records.chat_of(assistant);
        let mut schedules: Vec<_> = records.schedules(assistant).collect();
        schedules.sort_by_key(|(_, schedule)| schedule.name.to_lowercase());
        let buttons = schedules.into_iter().map(|(id, schedule)| {
            let (chats, message) = (self.chats.clone(), schedule.message.clone());
            let id = ElementId::Name(format!("run-{id}").into());
            filled_button(id, colours.raised, colours.hover, colours.soft, cx)
                .h(row(px(28.), cx))
                .px(px(11.))
                .rounded(px(14.))
                .text_size(text(px(13.), cx))
                .icon(icon(icons::RUN).size(px(14.)))
                .label(schedule.name.clone())
                .on_click(move |_, _, cx| {
                    let message = message.as_str().into();
                    chats.update(cx, |chats, cx| chats.send(chat, message, cx));
                })
        });
        let buttons: Vec<_> = buttons.collect();
        let row = div().h_flex().flex_wrap().gap_2();
        (!buttons.is_empty()).then(|| row.children(buttons).into_any_element())
    }

    fn artefact_link(&self, chat: ChatId, entry: &Entry, cx: &App) -> AnyElement {
        let colours = *palette(cx);
        let (window_, target) = (self.window.clone(), entry.target);
        let kind = kind_name(entry.kind);
        let label = format!("{}, {kind}", entry.title);
        list_entry(
            ElementId::Name(format!("artefact-link-{target:?}").into()),
            label,
            false,
            cx,
        )
        .gap(px(9.))
        .min_h(row(px(44.), cx))
        .px(px(12.))
        .rounded(px(10.))
        .bg(colours.raised)
        .child(
            kind_icon(entry.kind)
                .size(px(17.))
                .flex_none()
                .text_color(colours.muted),
        )
        .child(one_line(entry.title.clone()).text_color(colours.text))
        .child(
            div()
                .flex_none()
                .text_size(text(px(13.), cx))
                .text_color(colours.muted)
                .child(kind),
        )
        .on_click(move |_, window, cx| {
            let _ = window_.update(cx, |this, cx| {
                this.open_artefact(chat, target, window, cx);
            });
        })
        .into_any_element()
    }
}

impl Host for Desk {
    fn new_title(&self) -> SharedString {
        "New workspace".into()
    }

    fn placeholder(&self, chat: Option<ChatId>, cx: &App) -> SharedString {
        let Some(chat) = chat else {
            return "What do you want done?".into();
        };

        match self.assistant_name(chat, cx) {
            Some(name) => format!("Message {name}").into(),
            None => "Message".into(),
        }
    }

    fn place(&self, group: Option<GroupId>, cx: &App) -> Option<NewPlace> {
        Some(self.place.read(cx).chosen(group, cx))
    }

    fn link_repository(&self, repository: Option<Repository>, cx: &mut App) -> bool {
        let works_in = match repository {
            Some(repository) => WorksIn::Repository(repository),
            None => WorksIn::OwnFolder,
        };
        self.place
            .update(cx, |place, cx| place.choose(works_in, cx));
        true
    }

    fn choices(
        &self,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        place::choices(&self.place, &self.folder_menu, group, window, cx)
    }

    fn above_message_box(
        &self,
        chat: ChatId,
        window: &mut Window,
        cx: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        let records = self.servers.read(cx).records();
        let assistant = records.assistant_of(chat);
        let group = match assistant.and_then(|id| records.assistant(id)) {
            Some((group, _)) => group,
            None => {
                let summary = self.chats.read(cx).summary(chat);
                summary.and_then(|summary| summary.group)
            }
        };
        let goal = records.goal(group, chat);
        let goal = goal.map(|goal| goal_card(group, chat, goal, &self.servers, window, cx));
        let todos = records.todos(group, chat);
        let is_open = self.open_todos.read(cx).contains(&chat);
        let open = self.open_todos.clone();
        let toggle = move |cx: &mut App| {
            open.update(cx, |open, cx| {
                if !open.remove(&chat) {
                    open.insert(chat);
                }

                cx.notify();
            });
        };
        let todos = (!todos.is_empty()).then(|| todo_card(todos, is_open, toggle, cx));
        let schedules = assistant.and_then(|id| self.schedules(id, cx));
        let summary = self.chats.read(cx).summary(chat);
        let agent = summary.and_then(|summary| summary.agent.as_ref());
        let refused = assistant.zip(agent);
        let refused = refused.map(|(id, agent)| refused_secrets(id, agent, records, cx));
        let refused = refused.unwrap_or_default();
        let cards = self
            .cards
            .show(chat, group, assistant.is_none(), window, cx);
        let above = goal.into_iter().chain(todos).chain(refused).chain(cards);
        above.chain(schedules).collect()
    }

    /// Links to the workspaces that the agent started and the artefact that it worked
    /// on, and what it asked Artefacts for.
    fn below(&self, chat: ChatId, item: &Item, cx: &mut Context<ChatView>) -> Vec<AnyElement> {
        let Item::Tool(tool) = item else {
            return Vec::new();
        };
        let texts = tool.details.iter().filter_map(|detail| match detail {
            Detail::Text(text) => Some(text.as_str()),
            Detail::Patch(_) | Detail::Picture(_) => None,
        });
        let texts: Vec<&str> = texts.collect();
        let shelf = self.shelf.read(cx);
        let all = texts.join("\n");
        let access = shelf.asked_in(&all).into_iter();
        let access = access.map(|request| access_card(request, &self.shelf, cx));
        let artefact = shelf
            .library()
            .named_in(&all)
            .and_then(|target| shelf.library().entry(target));
        let artefact = artefact.map(|entry| self.artefact_link(chat, &entry, cx));
        let artefacts: Vec<AnyElement> = access.chain(artefact).collect();
        let chats = self.chats.read(cx);
        let records = self.servers.read(cx).records();
        let started = texts
            .into_iter()
            .flat_map(started_in)
            .filter_map(|started| {
                let is_own = records.started_by(chat).any(|known| known == started);
                let summary = chats.summary(started).filter(|_| is_own)?;
                Some(listing::entry(summary, chats, records))
            });
        let started: Vec<listing::Entry> = started.collect();
        let rows = started.iter().map(|entry| {
            let (window_, chat) = (self.window.clone(), entry.chat);
            started_row("started", entry, &self.chats, cx)
                .min_h(row(px(44.), cx))
                .px(px(12.))
                .rounded(px(10.))
                .bg(palette(cx).raised)
                .on_click(move |_, window, cx| {
                    let _ = window_.update(cx, |this, cx| this.open(chat, window, cx));
                })
                .into_any_element()
        });
        rows.chain(artefacts).collect()
    }

    fn in_front(&self, chat: Option<ChatId>, cx: &App) -> Option<ChatId> {
        let page = self.window.upgrade()?.read(cx).page;
        match page {
            Page::Workspaces => chat,
            _ => None,
        }
    }
}

/// The chats that a tool says it started.
fn started_in(text: &str) -> impl Iterator<Item = ChatId> {
    text.split(STARTED).skip(1).filter_map(|rest| {
        let end = rest.find(|letter: char| !letter.is_ascii_hexdigit() && letter != '-');
        rest[..end.unwrap_or(rest.len())].parse().ok()
    })
}

#[cfg(test)]
mod tests {
    use runtime_protocol::id::ChatId;
    use workspaces_protocol::STARTED;

    use super::started_in;

    #[test]
    fn the_id_of_a_started_workspace_is_read_from_what_the_tool_said() {
        let chat = ChatId::generate();
        let said = format!("Done.\n{STARTED}{chat}\"");
        assert_eq!(started_in(&said).collect::<Vec<_>>(), [chat]);
        assert_eq!(started_in("Started with the ID of it").count(), 0);
    }
}

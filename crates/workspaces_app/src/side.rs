//! The panel beside a chat: Git, files, terminals and artefacts for a workspace, and
//! for an assistant its work, schedules, files, secrets and instructions. One artefact
//! can stand in the place of all.

use std::collections::HashMap;

use artefacts_client::Target;
use gpui_kit::{
    component::{ActiveTheme, StyledExt, TITLE_BAR_HEIGHT, button::Button},
    *,
};
use runtime_protocol::{desktop::Command, id::ChatId};
use ui_appearance::{
    filled_button, icon_button, list_entry, palette, pick, quiet_button, row, select, text,
};
use ui_artefacts::library::Entry;
use ui_chat::chats::{Link, Membership};
use workspaces_protocol::message::Request;

use crate::{
    assistant_panel::{AssistantPanel, OpenChat, Part},
    desktop::{Desktop, Wish},
    files::Files,
    git::{Git, Open},
    git_panel::{empty, waiting},
    header::show_failure,
    icons,
    reach::Reach,
    reader::{Below, Reader, artefact_line},
    servers::{On, Said, TRY_AGAIN},
    shelf::{Notice, Shelf, Status},
    sidebar::RAIL_WIDTH,
    terminals::Terminals,
    widgets::{heading, note, title_bar},
    window::WorkspacesWindow,
};

const WIDTH: Pixels = px(380.);
const DESKTOP_WIDTH: Pixels = px(420.);
const ASSISTANT_WIDTH: Pixels = px(390.);
const AROUND_BAR: Pixels = px(8.);
const AROUND_TAB: Pixels = px(8.);
const TEXT_OF_A_BUTTON: Rems = rems(0.875);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Git,
    Files,
    Terminal,
    Artefacts,
    Desktop,
    Of(Part),
}

/// What the person asked of the window.
pub enum Ask {
    Close,
    Open(ChatId, Open),
    OpenChat(ChatId),
    ExpandDesktop(Entity<Desktop>),
}

pub struct Side {
    reach: Reach,
    shelf: Entity<Shelf>,
    tab: Tab,
    assistant_tab: Tab,
    shown: Option<ChatId>,
    /// Kept while the window is open, with what the person wrote in them.
    benches: HashMap<ChatId, Bench>,
    /// The machine that watches the folder of the shown chat.
    watching: Option<(On, ChatId)>,
    /// Its server is gone, and it was not found again yet.
    is_lost: bool,
    is_connected: bool,
    is_seen: bool,
}

struct Bench {
    files: Entity<Files>,
    /// The artefact that is open in the place of the parts.
    artefact: Option<Entity<Reader>>,
    of: Of,
}

enum Of {
    Workspace {
        git: Entity<Git>,
        terminals: Entity<Terminals>,
        desktop: Entity<Desktop>,
    },
    Assistant(Entity<AssistantPanel>),
}

impl EventEmitter<Ask> for Side {}

impl Side {
    pub fn new(reach: Reach, shelf: Entity<Shelf>, cx: &mut Context<Self>) -> Self {
        cx.observe(&shelf, |_, _, cx| cx.notify()).detach();
        cx.subscribe(&reach.servers, |this, _, said: &Said, cx| match said {
            Said::FolderChanged(chat) => this.read(*chat, cx),
            Said::Lost(on) => this.lost(on, cx),
            Said::Output { .. } | Said::TerminalEnded { .. } => {}
        })
        .detach();
        cx.observe(&reach.chats, |this, chats, cx| {
            let is_connected = *chats.read(cx).link() == Link::Connected;
            if is_connected && !this.is_connected {
                this.recover(cx);
            }

            this.is_connected = is_connected;
        })
        .detach();
        Self {
            reach,
            shelf,
            tab: Tab::Git,
            assistant_tab: Tab::Of(Part::Work),
            shown: None,
            benches: HashMap::new(),
            watching: None,
            is_lost: false,
            is_connected: false,
            is_seen: false,
        }
    }

    /// An assistant has another chat now. What the person changes beside it stays.
    pub fn replace(
        &mut self,
        old: ChatId,
        new: ChatId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(bench) = self.benches.remove(&old) else {
            return;
        };
        let files = cx.new(|cx| Files::new(self.reach.clone(), new, None, cx));
        self.benches.insert(new, Bench { files, ..bench });
        if self.shown == Some(old) {
            self.show(Some(new), window, cx);
        }
    }

    /// `None` while no chat with a folder is open.
    pub fn show(&mut self, chat: Option<ChatId>, window: &mut Window, cx: &mut Context<Self>) {
        let is_new = self.shown != chat;
        self.shown = chat;
        self.watch_desktop(cx);
        let has_moved = !self.is_lost && self.watch(cx);
        let Some(chat) = chat.filter(|_| is_new || has_moved) else {
            return;
        };

        if self.benches.contains_key(&chat) {
            self.read(chat, cx);
        } else {
            let bench = self.bench(chat, window, cx);
            self.benches.insert(chat, bench);
        }

        self.follow_tab(cx);
        cx.notify();
    }

    fn bench(&self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) -> Bench {
        let reach = self.reach.clone();
        let records = reach.servers.read(cx).records();
        let assistant = records.assistant_of(chat);
        let assistant = assistant.and_then(|id| Some((records.assistant(id)?.0, id)));
        if let Some((group, assistant)) = assistant {
            let files = cx.new(|cx| Files::new(reach.clone(), chat, None, cx));
            let panel = cx.new(|cx| AssistantPanel::new(reach, group, assistant, window, cx));
            cx.subscribe(&panel, |_, _, OpenChat(chat): &OpenChat, cx| {
                cx.emit(Ask::OpenChat(*chat));
            })
            .detach();
            let of = Of::Assistant(panel);
            return Bench {
                files,
                artefact: None,
                of,
            };
        }

        let git = cx.new(|cx| Git::new(reach.clone(), chat, window, cx));
        let files = cx.new(|cx| Files::new(reach.clone(), chat, Some(git.clone()), cx));
        let terminals = cx.new(|cx| Terminals::new(reach.clone(), chat, cx));
        let desktop = cx.new(|cx| Desktop::new(reach, chat, window, cx));
        cx.subscribe_in(&desktop, window, |_, desktop, wish: &Wish, window, cx| {
            let (command, message) = match wish {
                Wish::Expand => {
                    cx.emit(Ask::ExpandDesktop(desktop.clone()));
                    return;
                }
                Wish::Refused(command, message) => (*command, message.clone()),
            };
            let desktop = desktop.clone();
            let again = move |_: &mut Window, cx: &mut App| {
                desktop.update(cx, |desktop, cx| {
                    desktop.ask(command, cx);
                });
            };
            show_failure(not_done(command), message, again, window, cx);
        })
        .detach();
        cx.subscribe(&git, move |_, _, open: &Open, cx| {
            cx.emit(Ask::Open(chat, open.clone()));
        })
        .detach();
        let of = Of::Workspace {
            git,
            terminals,
            desktop,
        };
        Bench {
            files,
            artefact: None,
            of,
        }
    }

    fn shown_bench(&self) -> Option<&Bench> {
        self.benches.get(&self.shown?)
    }

    /// The shown chat is at the chosen part. It gets its first terminal when the
    /// person looks at that.
    fn follow_tab(&mut self, cx: &mut Context<Self>) {
        self.watch_desktop(cx);
        match self.shown_bench().map(|bench| &bench.of) {
            Some(Of::Workspace { terminals, .. }) if self.tab == Tab::Terminal => {
                terminals.clone().update(cx, Terminals::show);
            }
            Some(Of::Assistant(panel)) => {
                if let Tab::Of(part) = self.assistant_tab {
                    panel.clone().update(cx, |panel, cx| panel.show(part, cx));
                }
            }
            _ => {}
        }
    }

    /// Whether the person can see the panel, or the desktop of its chat as a page.
    pub fn is_seen(&self) -> bool {
        self.is_seen
    }

    pub fn set_seen(&mut self, is_seen: bool, cx: &mut Context<Self>) {
        self.is_seen = is_seen;
        self.watch_desktop(cx);
    }

    fn watch_desktop(&self, cx: &mut Context<Self>) {
        for (chat, bench) in &self.benches {
            if let Of::Workspace { desktop, .. } = &bench.of {
                let is_shown = self.is_seen && self.shown == Some(*chat);
                let is_watched = is_shown && self.tab == Tab::Desktop;
                desktop.update(cx, |desktop, cx| desktop.watch(is_watched, cx));
            }
        }
    }

    pub fn has(&self, chat: ChatId) -> bool {
        self.benches.contains_key(&chat)
    }

    pub fn git(&self, chat: ChatId) -> Option<&Entity<Git>> {
        match &self.benches.get(&chat)?.of {
            Of::Workspace { git, .. } => Some(git),
            Of::Assistant(_) => None,
        }
    }

    /// Beside a chat. The names of all parts fit.
    pub fn width(&self, window: &Window, cx: &App) -> Pixels {
        let width = match self.shown_bench().map(|bench| &bench.of) {
            Some(Of::Assistant(_)) => ASSISTANT_WIDTH,
            Some(Of::Workspace { .. }) if self.tab == Tab::Desktop => DESKTOP_WIDTH,
            _ => WIDTH,
        };
        width.max(self.parts_width(window, cx))
    }

    fn parts(&self) -> &'static [(&'static str, Tab)] {
        const WORKSPACE: [(&str, Tab); 5] = [
            ("Git", Tab::Git),
            ("Files", Tab::Files),
            ("Terminal", Tab::Terminal),
            ("Artefacts", Tab::Artefacts),
            ("Desktop", Tab::Desktop),
        ];
        const ASSISTANT: [(&str, Tab); 5] = [
            ("Work", Tab::Of(Part::Work)),
            ("Schedules", Tab::Of(Part::Schedules)),
            ("Files", Tab::Files),
            ("Secrets", Tab::Of(Part::Secrets)),
            ("Instructions", Tab::Of(Part::Instructions)),
        ];
        match self.shown_bench().map(|bench| &bench.of) {
            Some(Of::Assistant(_)) => &ASSISTANT,
            _ => &WORKSPACE,
        }
    }

    /// What the names of all parts need beside each other, with the buttons after them.
    fn parts_width(&self, window: &Window, cx: &App) -> Pixels {
        let font = font(cx.theme().font_family.clone());
        let size = TEXT_OF_A_BUTTON.to_pixels(window.rem_size());
        let names = self.parts().iter().map(|(name, _)| {
            let run = TextRun {
                len: name.len(),
                font: font.clone(),
                color: palette(cx).text,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let name = window
                .text_system()
                .shape_line((*name).into(), size, &[run], None);
            name.width.ceil() + AROUND_TAB * 2.
        });
        let names = names.fold(px(0.), |all, name| all + name);
        let close = row(px(32.), cx);
        names + close + AROUND_BAR * 2. + window_buttons_width(window, cx)
    }

    fn has_started(&self, chat: ChatId, cx: &App) -> bool {
        self.reach.chats.read(cx).summary(chat).is_some()
    }

    /// Drops what is kept about chats that are gone.
    pub fn keep_only(&mut self, is_known: impl Fn(ChatId) -> bool) {
        self.benches.retain(|chat, _| is_known(*chat));
    }

    fn read(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        if self.shown != Some(chat) {
            return;
        }

        if let Some(bench) = self.benches.get(&chat) {
            bench.files.update(cx, Files::read);
            if let Of::Workspace { git, .. } = &bench.of {
                git.update(cx, Git::read);
            }
        }
    }

    /// Has the machine of the shown chat report changes in its folder. Says whether
    /// that is something new.
    fn watch(&mut self, cx: &mut Context<Self>) -> bool {
        let wanted = self.shown.filter(|chat| self.has_started(*chat, cx));
        let wanted = wanted.map(|chat| (self.reach.machine(chat, cx), chat));
        if self.watching == wanted {
            return false;
        }

        let before = self.watching.take();
        let last = before.filter(|(on, _)| wanted.as_ref().is_none_or(|(new, _)| new != on));
        self.watching.clone_from(&wanted);
        let stop = last.map(|(on, _)| (on, None));
        let start = wanted.map(|(on, chat)| (on, Some(chat)));
        self.reach.servers.update(cx, |servers, cx| {
            for (on, chat) in stop.into_iter().chain(start) {
                drop(servers.ask(on, Request::Watch { chat }, cx));
            }
        });
        true
    }

    /// The server of the shown chat is gone. It may come back.
    fn lost(&mut self, on: &On, cx: &mut Context<Self>) {
        if self.watching.as_ref().is_none_or(|(known, _)| known != on) {
            return;
        }

        self.watching = None;
        self.is_lost = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TRY_AGAIN).await;
            let _ = this.update(cx, Self::recover);
        })
        .detach();
    }

    fn recover(&mut self, cx: &mut Context<Self>) {
        if !self.is_lost || *self.reach.chats.read(cx).link() != Link::Connected {
            return;
        }

        self.is_lost = false;
        self.watch(cx);
        if let Some(chat) = self.shown {
            self.read(chat, cx);
        }
    }

    fn tab_button(
        &self,
        name: &'static str,
        tab: Tab,
        shown: Tab,
        cx: &mut Context<Self>,
    ) -> Button {
        let colours = *palette(cx);
        let is_shown = shown == tab;
        let (colour, text_colour) = if is_shown {
            (colours.selected, colours.text)
        } else {
            (colours.side, colours.muted)
        };
        filled_button(name, colour, colours.hover, text_colour, cx)
            .h(row(px(30.), cx))
            .px(AROUND_TAB)
            .label(name)
            .toggled(is_shown)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.choose(tab, window, cx);
            }))
    }

    fn part_choice(
        &self,
        parts: &[(&'static str, Tab)],
        shown: Tab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = parts.iter().find(|(_, tab)| *tab == shown);
        let name = name.map_or("", |(name, _)| *name);
        let options: Vec<(SharedString, Tab, bool)> = parts
            .iter()
            .map(|(name, tab)| ((*name).into(), *tab, *tab == shown))
            .collect();
        let this = cx.entity();
        let button = select("part", "Part", None, name, cx);
        let choose = move |tab, window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| this.choose(tab, window, cx));
        };
        div()
            .flex_1()
            .min_w_0()
            .child(pick(button, options, choose))
            .into_any_element()
    }

    fn choose(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        let of = self.shown_bench().map(|bench| &bench.of);
        let terminals = match of {
            Some(Of::Workspace { terminals, .. }) => {
                let terminals = terminals.clone();
                self.tab = tab;
                Some(terminals)
            }
            Some(Of::Assistant(_)) => {
                self.assistant_tab = tab;
                None
            }
            None => None,
        };
        self.follow_tab(cx);
        if let Some(terminals) = terminals.filter(|_| tab == Tab::Terminal) {
            terminals.update(cx, |terminals, cx| terminals.focus(window, cx));
        }

        cx.notify();
    }

    /// Shows an artefact beside the chat.
    pub fn open_artefact(
        &mut self,
        chat: ChatId,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (reach, shelf) = (self.reach.clone(), self.shelf.clone());
        if let Some(bench) = self.benches.get_mut(&chat) {
            let reader = cx.new(|cx| Reader::new(reach, shelf, target, window, cx));
            cx.observe(&reader, |_, _, cx| cx.notify()).detach();
            bench.artefact = Some(reader);
            cx.notify();
        }
    }

    fn close_artefact(&mut self, cx: &mut Context<Self>) {
        let bench = self.shown.and_then(|chat| self.benches.get_mut(&chat));
        if let Some(bench) = bench {
            bench.artefact = None;
            cx.notify();
        }
    }

    /// What the agent of the chat made, and what else its group can open.
    fn artefacts(&self, cx: &mut Context<Self>) -> AnyElement {
        let away = match self.shelf.read(cx).status(cx) {
            Status::Connected => None,
            Status::Unknown => return waiting().size_full().into_any_element(),
            Status::Unreadable(message) => {
                let again = quiet_button("artefacts-action", "Try again", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.shelf.update(cx, Shelf::read)));
                Some((message, None, Some(again)))
            }
            Status::Away(Notice {
                title,
                sentence,
                button,
            }) => {
                let sentence = sentence.filter(|_| button.is_none());
                let button = button.map(|button| {
                    quiet_button("artefacts-action", button.label(), cx).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.shelf.update(cx, |shelf, cx| shelf.press(&button, cx));
                        },
                    ))
                });
                Some((title, sentence, button))
            }
        };
        if let Some((title, sentence, button)) = away {
            return div()
                .v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .p(px(20.))
                .text_size(text(px(13.), cx))
                .text_color(palette(cx).muted)
                .child(note("artefacts-title", title))
                .children(sentence.map(|sentence| note("artefacts-sentence", sentence)))
                .children(button)
                .into_any_element();
        }

        let shelf = self.shelf.read(cx);
        let Some(chat) = self.shown else {
            return div().into_any_element();
        };
        let chats = self.reach.chats.read(cx);
        let group = chats.summary(chat).and_then(|summary| summary.group);
        let made = shelf.library().made_in(&chat.to_string());
        let theirs = shelf.group(group);
        let mut of_group = theirs.map_or_else(Vec::new, |id| shelf.library().of_group(id));
        of_group.retain(|entry| !made.contains(entry));
        if made.is_empty() && of_group.is_empty() {
            return empty("No artefacts yet", cx).size_full().into_any_element();
        }

        let name = match chats.network() {
            Membership::In(network) => network.group(group).map(|group| group.name.clone()),
            Membership::Unknown | Membership::Alone => None,
        };
        let made = self.artefact_section("Made in this chat".to_owned(), &made, cx);
        let of_group = self.artefact_section(name.unwrap_or_default(), &of_group, cx);
        div()
            .id("chat-artefacts")
            .v_flex()
            .size_full()
            .overflow_y_scroll()
            .px_2()
            .pb_3()
            .children(made)
            .children(of_group)
            .into_any_element()
    }

    fn artefact_section(
        &self,
        name: String,
        entries: &[Entry],
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let rows = entries.iter().map(|entry| {
            let target = entry.target;
            let (label, line) = artefact_line(entry, &self.reach, cx);
            let id = ElementId::Name(format!("artefact-{target:?}").into());
            list_entry(id, label, false, cx)
                .min_h(row(px(46.), cx))
                .child(line)
                .on_click(cx.listener(move |this, _, window, cx| {
                    if let Some(chat) = this.shown {
                        this.open_artefact(chat, target, window, cx);
                    }
                }))
        });
        let rows: Vec<_> = rows.collect();
        (!rows.is_empty()).then(|| {
            div()
                .v_flex()
                .flex_none()
                .child(heading(name, cx).px_2().pt(px(13.)).pb(px(5.)))
                .children(rows)
        })
    }

    fn body(&self, bench: &Bench, cx: &mut Context<Self>) -> AnyElement {
        match &bench.of {
            Of::Workspace {
                git,
                terminals,
                desktop,
            } => match self.tab {
                Tab::Git | Tab::Of(_) => git.clone().into_any_element(),
                Tab::Files => bench.files.clone().into_any_element(),
                Tab::Terminal => terminals.clone().into_any_element(),
                Tab::Artefacts => self.artefacts(cx),
                Tab::Desktop => desktop.clone().into_any_element(),
            },
            Of::Assistant(panel) => {
                let has_files = self.shown.is_some_and(|chat| self.has_started(chat, cx));
                match self.assistant_tab {
                    Tab::Files if has_files => bench.files.clone().into_any_element(),
                    Tab::Files => empty("No files yet", cx).size_full().into_any_element(),
                    _ => panel.clone().into_any_element(),
                }
            }
        }
    }
}

fn not_done(command: Command) -> &'static str {
    match command {
        Command::Start => "The desktop did not start",
        Command::Stop => "The desktop did not stop",
        Command::Restart => "The desktop did not restart",
        Command::TakeOver => "You could not take over",
        Command::HandBack => "The desktop was not handed back",
        Command::CheckAgain => "The programs were not checked",
    }
}

impl Render for Side {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bench = self.shown_bench();
        let room = window.viewport_size().width - RAIL_WIDTH;
        let fits_parts =
            WorkspacesWindow::fits_panel(window) || room >= self.parts_width(window, cx);
        let tabs = self.parts();
        let shown = match bench.map(|bench| &bench.of) {
            Some(Of::Assistant(_)) => self.assistant_tab,
            _ => self.tab,
        };
        let artefact = bench.and_then(|bench| bench.artefact.clone());
        let body = match &artefact {
            Some(artefact) => Some(artefact.clone().into_any_element()),
            None => bench.map(|bench| self.body(bench, cx)),
        };
        let top: Vec<AnyElement> = match &artefact {
            Some(artefact) => {
                let back = icon_button("close-artefact", icons::LEFT, "Back to the side panel", cx)
                    .on_click(cx.listener(|this, _, _, cx| this.close_artefact(cx)));
                let name = artefact.read(cx).name(cx);
                let buttons = [
                    Reader::below_button(artefact, Below::Comments, cx).into_any_element(),
                    Reader::open_button(artefact, cx).into_any_element(),
                ];
                let first = [back.into_any_element(), name.into_any_element()];
                first.into_iter().chain(buttons).collect()
            }
            None if !fits_parts => vec![self.part_choice(tabs, shown, cx)],
            None => {
                let tabs = tabs.iter();
                let tabs = tabs
                    .map(|(name, tab)| self.tab_button(name, *tab, shown, cx).into_any_element());
                let space = div().flex_1().into_any_element();
                let tabs: Vec<AnyElement> = tabs.collect();
                tabs.into_iter().chain([space]).collect()
            }
        };
        let top = div().h_flex().w_full().min_w_0().children(top).child(
            icon_button("close-panel", icons::CLOSE, "Close side panel", cx)
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Ask::Close))),
        );
        div()
            .id("side-panel")
            .role(Role::Complementary)
            .aria_label("Side panel")
            .v_flex()
            .size_full()
            .bg(palette(cx).side)
            .child(title_bar(top, AROUND_BAR, palette(cx).side))
            .child(div().flex_1().min_h_0().children(body))
    }
}

/// What a title bar gives to its own buttons, where the desktop draws none.
fn window_buttons_width(window: &Window, cx: &App) -> Pixels {
    let is_client = matches!(window.window_decorations(), Decorations::Client { .. });
    if !cfg!(windows) && !(cfg!(target_os = "linux") && is_client) {
        return px(0.);
    }

    let supported = window.window_controls();
    let is_supported = |button: &WindowButton| match button {
        WindowButton::Minimize => supported.minimize,
        WindowButton::Maximize => supported.maximize,
        WindowButton::Close => true,
    };
    let count = match cx.button_layout() {
        Some(layout) => {
            let buttons = layout.left.iter().chain(&layout.right).flatten();
            buttons.filter(|button| is_supported(button)).count()
        }
        None => {
            let buttons = [
                WindowButton::Minimize,
                WindowButton::Maximize,
                WindowButton::Close,
            ];
            buttons.iter().filter(|button| is_supported(button)).count()
        }
    };
    let inset = if cfg!(target_os = "linux") && window.is_fullscreen() {
        px(12.)
    } else {
        px(0.)
    };
    TITLE_BAR_HEIGHT * count + inset
}

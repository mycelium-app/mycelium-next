//! The window on a phone: the list of chats, the pages that lie over it, and sheets in place
//! of dialogs and menus.

use std::rc::Rc;

use gpui_kit::{
    component::{Icon, IconName, StyledExt, WindowExt, button::Button},
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{ChatSummary, MachineSummary},
    id::ChatId,
    log::Status,
    version::{is_newer, numbers},
};
use ui_appearance::{Accent, CodeSize, Times, focus_line_inside, list_entry, palette, text};
use ui_chat::{
    chats::{Action, Chats, Link},
    network::Network,
    rows,
    swipe::{Pages, Sends, held, pages, swiped, swiped_row},
    touch::{self, Entry, PRESSED, ROW, Sheet, header, page, round_button, setting},
    view::{ChatView, chat_sheet, chat_title, symbol},
};

use crate::window::{ADD, BACK, ChatsWindow, group_of, nothing_archived, state_of};

const NO_CONNECTION: &[u8] = include_bytes!("../icons/no_connection.svg");
const DOWNLOAD: &[u8] = include_bytes!("../icons/download.svg");
const MORE_UPRIGHT: &[u8] = include_bytes!("../icons/more_upright.svg");
const NEWEST_APP: &str =
    "https://github.com/mycelium-app/mycelium-next/releases/latest/download/mycelium-chats.apk";

/// What lies over the list of chats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Chat,
    Search,
    Archived,
    Appearance,
}

/// The list of chats at the bottom, and the pages over it. A page that was left stays until
/// another takes its place, because it is still seen while it moves away.
pub(crate) struct Stack {
    over_list: Vec<Page>,
    pages: Pages,
}

impl Default for Stack {
    fn default() -> Self {
        Self {
            over_list: Vec::new(),
            pages: Pages::new(0, 0),
        }
    }
}

impl Stack {
    /// `None` for the list.
    fn page(&self, index: usize) -> Option<Page> {
        self.over_list.get(index.checked_sub(1)?).copied()
    }

    fn front(&self) -> Option<Page> {
        self.page(self.pages.at())
    }

    fn open(&mut self, page: Page, cx: &App) {
        if self.front() != Some(page) {
            let at = self.pages.at();
            self.over_list.truncate(at);
            self.over_list.push(page);
            self.pages.show(at + 1, cx);
        }
    }
}

/// The list as it was last drawn, to keep its place while it does not change.
pub(crate) struct Listed {
    state: ListState,
    headings: Vec<bool>,
}

impl Default for Listed {
    fn default() -> Self {
        Self {
            state: ListState::new(0, ListAlignment::Top, px(200.)),
            headings: Vec::new(),
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "nearly every line is a chat, so a box would save nothing"
)]
enum Line {
    Heading(SharedString),
    Chat(ChatSummary),
}

/// The newest published version that a machine of the network knows, if it is newer than
/// `own`, the version of this app.
fn newer_app(machines: &[MachineSummary], own: &str) -> Option<String> {
    let known = machines.iter().flat_map(|machine| {
        let newer = machine.updates.as_ref();
        let newer = newer.and_then(|updates| updates.newer.as_ref());
        newer.into_iter().chain(&machine.version)
    });
    let newer = known.filter(|version| is_newer(version, own));
    newer.max_by_key(|version| numbers(version)).cloned()
}

impl ChatsWindow {
    pub(crate) fn on_phone(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let shown = self.stack.pages.shown(window, cx);
        let behind = shown.behind.map(|index| self.page_at(index, window, cx));
        let front = self.page_at(shown.front, window, cx);
        let (this, moved) = (cx.entity(), cx.entity());
        let finger = swiped(
            "pages",
            move |way, cx| this.read(cx).stack.pages.leads(way),
            move |swipe, window, cx| {
                moved.update(cx, |this, cx| {
                    let width = window.viewport_size().width;
                    this.move_pages(window, cx, |pages, cx| pages.swipe(swipe, width, cx));
                });
            },
            window,
            cx,
        );
        div()
            .relative()
            .size_full()
            .bg(colours.background)
            .text_color(colours.text)
            .text_size(text(px(16.), cx))
            .line_height(relative(1.5))
            .child(finger)
            .child(self.back(cx))
            .child(pages(shown, front, behind, colours.background))
            .children(touch::sheet(window, cx))
            .into_any_element()
    }

    fn page_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let edges = window.insets().effective();
        let page = match self.stack.page(index) {
            None => self.list_page(cx),
            Some(Page::Search) => self.search_page(cx),
            Some(Page::Archived) => self.archived_page(cx),
            Some(Page::Appearance) => appearance_page(cx),
            Some(Page::Chat) => div()
                .id("chat")
                .role(Role::Main)
                .v_flex()
                .size_full()
                .child(self.chat_header(index, cx))
                .children(self.no_connection(cx))
                .child(div().flex_1().min_h_0().child(self.view.clone()))
                .into_any_element(),
        };
        div()
            .size_full()
            .pt(edges.top)
            .pb(edges.bottom)
            .pl(edges.left)
            .pr(edges.right)
            .child(page)
            .into_any_element()
    }

    /// Hears the back gesture wherever it starts, also over a dialog.
    fn back(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.on_mouse_event(move |back: &BackGestureEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }

                    let closes = window.has_active_dialog(cx) || touch::has_sheet(cx);
                    if !closes && this.read(cx).stack.front().is_none() {
                        return;
                    }

                    window.prevent_default();
                    cx.stop_propagation();
                    if !closes {
                        this.update(cx, |this, cx| {
                            this.move_pages(window, cx, |pages, cx| pages.back(back.phase, cx));
                        });
                    } else if back.phase == BackGesturePhase::Committed {
                        this.update(cx, |this, cx| this.go_back(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
        } else if !touch::close_sheet(window, cx) {
            self.move_pages(window, cx, |pages, cx| {
                pages.back(BackGesturePhase::Committed, cx);
            });
        }

        cx.notify();
    }

    /// The keyboard goes away with the page it was for.
    fn move_pages(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        moves: impl FnOnce(&mut Pages, &mut App),
    ) {
        let before = self.stack.pages.at();
        moves(&mut self.stack.pages, cx);
        if self.stack.pages.at() != before {
            self.list_focus.focus(window, cx);
            self.tell_shown(cx);
        }

        cx.notify();
    }

    fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.stack.open(page, cx);
        self.list_focus.focus(window, cx);
        self.tell_shown(cx);
        cx.notify();
    }

    /// Lays the open chat over what is shown now.
    pub(crate) fn show_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page(Page::Chat, window, cx);
    }

    fn tell_shown(&self, cx: &mut Context<Self>) {
        let is_shown = self.stack.front() == Some(Page::Chat);
        self.chats
            .update(cx, |chats, cx| chats.set_shown(is_shown, cx));
    }

    fn chat_header(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.chats.read(cx).current();
        let title = match current {
            Some(chat) => self.view.read(cx).title(chat, cx),
            None => "New chat".into(),
        };
        let more = current.map(|chat| {
            let view = self.view.clone();
            round_button("chat-menu", MORE_UPRIGHT, "More for this chat").on_click(
                move |_, window, cx| {
                    let view = view.clone();
                    let sheet = move |cx: &App| chat_sheet(chat, &view, cx);
                    touch::open_sheet(sheet, window, cx);
                },
            )
        });
        let to = match self.stack.page(index - 1) {
            Some(Page::Search) => "Back to the search",
            Some(Page::Archived) => "Back to archived chats",
            _ => "Back to chats",
        };
        header(Some(back_button("back-from-chat", to, cx)), title, more, cx)
    }

    fn no_connection(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let chats = self.chats.read(cx);
        let needs_newer_app = chats.other_server().is_some();
        let lost = match chats.link() {
            Link::Lost(lost) => Some(lost),
            Link::Connecting | Link::Connected => chats.other_server(),
        };
        let reason = SharedString::from(lost?.reason.clone());
        let icon = if needs_newer_app {
            DOWNLOAD
        } else {
            NO_CONNECTION
        };
        let colours = *palette(cx);
        let bar = div()
            .id("no-connection")
            .test_support()
            .role(Role::Status)
            .aria_label(reason.clone())
            .h_flex()
            .flex_none()
            .gap_3()
            .px(px(20.))
            .py_3()
            .text_size(text(px(15.), cx))
            .bg(colours.banner)
            .text_color(colours.on_banner)
            .child(rows::icon(icon).size(px(20.)).flex_none())
            .child(div().flex_1().min_w_0().child(reason))
            .when(needs_newer_app, |this| {
                this.role(Role::Button)
                    .tab_index(0)
                    .min_h(PRESSED)
                    .on_click(|_, _, cx| cx.open_url(NEWEST_APP))
            });
        Some(bar)
    }

    fn list_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut lines = Vec::new();
        for (heading, chats) in self.by_age(false, cx) {
            lines.push(Line::Heading(heading));
            lines.extend(chats.into_iter().cloned().map(Line::Chat));
        }

        let headings: Vec<bool> = lines
            .iter()
            .map(|line| matches!(line, Line::Heading(_)))
            .collect();
        if headings != self.listed.headings {
            self.listed.state.reset(headings.len());
            self.listed.headings = headings;
        }

        let this = cx.entity();
        let chats = list(self.listed.state.clone(), move |index, window, cx| {
            this.update(cx, |this, cx| match lines.get(index) {
                Some(Line::Heading(name)) => age_heading(name.clone(), cx),
                Some(Line::Chat(summary)) => this.listed(summary, window, cx),
                None => Empty.into_any_element(),
            })
        });
        let colours = *palette(cx);
        let (this, chats_now, version) = (cx.entity(), self.chats.clone(), self.version);
        let more = round_button("more", MORE_UPRIGHT, "More").on_click(move |_, window, cx| {
            let (this, chats) = (this.clone(), chats_now.clone());
            let sheet = move |cx: &App| more_sheet(&this, chats.read(cx), version);
            touch::open_sheet(sheet, window, cx);
        });
        let search = div()
            .id("search")
            .test_support()
            .role(Role::Button)
            .aria_label("Search chats")
            .focusable()
            .tab_index(0)
            .cursor_pointer()
            .h_flex()
            .flex_none()
            .min_h(PRESSED)
            .mx_4()
            .mb_2()
            .px_4()
            .gap_3()
            .rounded(px(24.))
            .bg(colours.raised)
            .hover(|style| style.bg(colours.hover))
            .text_color(colours.muted)
            .child(rows::icon(rows::SEARCH).size(px(20.)).flex_none())
            .child("Search chats")
            .on_click(cx.listener(|this, _, window, cx| {
                this.open_page(Page::Search, window, cx);
                this.clear_search(window, cx);
            }));
        let new = div()
            .id("new-chat")
            .test_support()
            .role(Role::Button)
            .aria_label("New chat")
            .focusable()
            .tab_index(0)
            .cursor_pointer()
            .absolute()
            .right_4()
            .bottom_4()
            .size(px(56.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(16.))
            .bg(colours.accent)
            .hover(|style| style.bg(colours.accent_hover))
            .text_color(colours.on_accent)
            .child(rows::icon(ADD).size(px(24.)))
            .on_click(cx.listener(|this, _, window, cx| {
                this.write_new(window, cx);
                this.view
                    .update(cx, |view, cx| view.start_typing(window, cx));
            }));
        div()
            .id("chats")
            .test_support()
            .track_focus(&self.list_focus)
            .role(Role::Navigation)
            .aria_label("Chats")
            .relative()
            .v_flex()
            .size_full()
            .child(header(None, "Chats".into(), Some(more), cx))
            .child(focus_line_inside(search, cx))
            .children(self.no_connection(cx))
            .child(chats.flex_1().min_h_0())
            .child(focus_line_inside(new, cx))
            .children(touch::undo(cx))
            .into_any_element()
    }

    fn search_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let back = back_button("back-from-search", "Back to chats", cx);
        let results = self.search_results(cx);
        div()
            .id("search-page")
            .role(Role::Main)
            .v_flex()
            .size_full()
            .child(self.search_header(back, cx))
            .children(results.map(|results| div().flex_1().min_h_0().child(results)))
            .into_any_element()
    }

    /// A chat in the list, with what it does now.
    fn listed(
        &self,
        summary: &ChatSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chats = self.chats.read(cx);
        let chat = summary.chat;
        let refused = chats.has_refused(chat);
        let state = state_of(summary.status, refused);
        let colours = *palette(cx);
        let status = match summary.status {
            _ if refused => Some(Icon::new(IconName::CircleAlert)),
            Status::Waiting => Some(Icon::new(IconName::Bell).text_color(colours.warning)),
            Status::Paused => Some(Icon::new(IconName::Pause)),
            Status::Failed => Some(Icon::new(IconName::CircleAlert)),
            Status::Starting | Status::Working | Status::Idle => None,
        };
        let is_working = matches!(summary.status, Status::Starting | Status::Working);
        let works = (is_working && !refused).then(|| {
            div()
                .flex_none()
                .size(px(10.))
                .rounded(px(5.))
                .bg(colours.accent)
        });
        let row = self
            .chat_row(("chat", chat), summary, state, cx)
            .children(status.map(|icon| icon.size(px(20.)).flex_none()))
            .children(works)
            .px_4()
            .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)));
        let view = self.view.clone();
        let held = held(move |window, cx| {
            let view = view.clone();
            touch::open_sheet(move |cx| chat_sheet(chat, &view, cx), window, cx);
        });
        let row = div().relative().child(held).child(row);
        let archive = Sends {
            name: "Archive".into(),
            icon: rows::icon(rows::ARCHIVE),
            act: Rc::new({
                let view = self.view.clone();
                move |window, cx| {
                    let set = move |view: &Entity<ChatView>,
                                    archived,
                                    window: &mut Window,
                                    cx: &mut App| {
                        let action = Action::SetArchived(chat, archived);
                        view.update(cx, |view, cx| view.act(action, window, cx));
                    };
                    set(&view, true, window, cx);
                    let view = view.clone();
                    let undo = move |window: &mut Window, cx: &mut App| {
                        set(&view, false, window, cx);
                    };
                    touch::offer_undo("Chat archived", undo, window, cx);
                }
            }),
        };
        let id = ElementId::Name(format!("swiped-{chat}").into());
        swiped_row(id, row, archive, window, cx).into_any_element()
    }

    fn chat_row(
        &self,
        (part, chat): (&str, ChatId),
        summary: &ChatSummary,
        state: Option<&'static str>,
        cx: &App,
    ) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        let title = chat_title(summary);
        let network = self.view.read(cx).network(cx);
        let groups = network.map(Network::groups).unwrap_or_default();
        let group = group_of(summary.group, groups);
        let name = group.map(|(_, group)| group.name.as_str());
        let label = [Some(title.as_str()), state, name];
        let label: Vec<&str> = label.into_iter().flatten().collect();
        let id = ElementId::Name(format!("{part}-{chat}").into());
        list_entry(id, label.join(", "), false, cx)
            .min_h(ROW)
            .px(px(20.))
            .gap_3()
            .rounded_none()
            .text_color(palette(cx).text)
            .children(group.map(|(id, group)| symbol(*id, group, cx).size(px(20.)).flex_none()))
            .child(div().flex_1().min_w_0().truncate().child(title))
    }

    fn archived_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let chats = self.by_age(true, cx).into_iter();
        let chats: Vec<ChatSummary> = chats.flat_map(|(_, chats)| chats).cloned().collect();
        let is_bare = chats.is_empty() && self.chats.read(cx).list().is_some();
        let rows = chats.into_iter().map(|summary| {
            let chat = summary.chat;
            let title = chat_title(&summary);
            let open = self
                .chat_row(("archived", chat), &summary, None, cx)
                .flex_1()
                .pr_0()
                .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)));
            let restore = format!("Restore {title}");
            let id = ElementId::Name(format!("restore-{chat}").into());
            let restore = round_button(id, rows::RESTORE, restore).on_click(cx.listener(
                move |this, _, window, cx| {
                    let action = Action::SetArchived(chat, false);
                    this.view
                        .update(cx, |view, cx| view.act(action, window, cx));
                },
            ));
            div().h_flex().pr_1().child(open).child(restore)
        });
        let rows: Vec<Div> = rows.collect();
        let bare = is_bare.then(|| nothing_archived(cx));
        let back = back_button("back-from-archived", "Back to chats", cx);
        page("Archived chats", back, rows, cx)
            .children(bare)
            .into_any_element()
    }
}

fn back_button(id: &'static str, to: &'static str, cx: &mut Context<ChatsWindow>) -> Button {
    round_button(id, BACK, to).on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
}

fn more_sheet(this: &Entity<ChatsWindow>, chats: &Chats, version: &str) -> Sheet {
    let opens = |page| {
        let this = this.clone();
        move |window: &mut Window, cx: &mut App| {
            this.update(cx, |this, cx| this.open_page(page, window, cx));
        }
    };
    let update = newer_app(chats.machines(), version).map(|version| {
        let name = format!("Update to {version}");
        Entry::new(name, |_, cx| cx.open_url(NEWEST_APP)).icon(rows::icon(DOWNLOAD))
    });
    let archived = Entry::new("Archived", opens(Page::Archived));
    let appearance = Entry::new("Appearance", opens(Page::Appearance));
    Sheet::new("More")
        .entry(archived.icon(rows::icon(rows::ARCHIVE)))
        .entry(appearance.icon(Icon::new(IconName::Sun)))
        .entries(update)
}

/// What the phone does not decide by itself.
fn appearance_page(cx: &mut Context<ChatsWindow>) -> AnyElement {
    let accents = Accent::ALL.iter().copied();
    let accents = accents.filter(|accent| *accent != Accent::System).collect();
    let rows = [
        setting("Accent", accents, |it| &mut it.accent, Accent::label, cx),
        setting(
            "Code size",
            CodeSize::ALL.to_vec(),
            |it| &mut it.code_size,
            CodeSize::label,
            cx,
        ),
        setting(
            "Times",
            Times::ALL.to_vec(),
            |it| &mut it.times,
            Times::label,
            cx,
        ),
    ];
    let back = back_button("back-from-appearance", "Back to chats", cx);
    page("Appearance", back, rows, cx).into_any_element()
}

fn age_heading(name: SharedString, cx: &App) -> AnyElement {
    div()
        .px_4()
        .pt(px(14.))
        .pb_1()
        .text_size(text(px(14.), cx))
        .font_semibold()
        .text_color(palette(cx).muted)
        .child(name)
        .into_any_element()
}

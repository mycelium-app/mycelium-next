//! The window on a phone: the open chat, the list that slides in over it, and pages
//! and sheets in place of dialogs and menus.

use gpui_kit::{
    component::{
        Icon, IconName, Sizable, StyledExt, WindowExt, button::Button, button::ButtonVariants,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{ChatSummary, MachineSummary},
    id::ChatId,
    log::Status,
    version::{is_newer, numbers},
};
use ui_appearance::{
    Accent, Appearance, CodeSize, Times, appearance, change, focus_line_inside, list_entry,
    palette, text,
};
use ui_chat::{
    chats::{Action, Link},
    network::Network,
    rows,
    touch::{self, Entry, KIT_SIZE, PRESSED, Sheet},
    view::{chat_sheet, chat_title, symbol},
};

use crate::window::{ADD, BACK, ChatsWindow, MENU, group_of, nothing_archived, state_of};

const DRAWER: Pixels = px(304.);
const ROW: Pixels = px(52.);
const HEADER: Pixels = px(56.);
const NO_CONNECTION: &[u8] = include_bytes!("../icons/no_connection.svg");
const DOWNLOAD: &[u8] = include_bytes!("../icons/download.svg");
const MORE_UPRIGHT: &[u8] = include_bytes!("../icons/more_upright.svg");
const NEWEST_APP: &str =
    "https://github.com/mycelium-app/mycelium-next/releases/latest/download/mycelium-chats.apk";

/// What covers the open chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Archived,
    Appearance,
}

/// The list as it was last drawn, to keep its place while it does not change.
pub(crate) struct Drawer {
    state: ListState,
    headings: Vec<bool>,
}

impl Default for Drawer {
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
        let edges = window.insets().effective();
        let colours = *palette(cx);
        let page = match self.page {
            Some(Page::Archived) => Some(self.archived_page(cx)),
            Some(Page::Appearance) => Some(appearance_page(cx)),
            None => None,
        };
        let is_covered = page.is_some();
        let shown = match page {
            Some(page) => page,
            None => div()
                .id("chat")
                .role(Role::Main)
                .v_flex()
                .size_full()
                .child(self.phone_header(cx))
                .children(self.no_connection(cx))
                .child(div().flex_1().min_h_0().child(self.view.clone()))
                .into_any_element(),
        };
        let is_listed = self.list_in_front && !is_covered;
        let drawer = is_listed.then(|| self.drawer(edges, window, cx));
        let sheet = touch::sheet(window, cx);
        div()
            .relative()
            .size_full()
            .bg(colours.background)
            .text_color(colours.text)
            .text_size(text(px(16.), cx))
            .line_height(relative(1.5))
            .child(self.back(cx))
            .child(
                div()
                    .size_full()
                    .pt(edges.top)
                    .pb(edges.bottom)
                    .pl(edges.left)
                    .pr(edges.right)
                    .child(shown),
            )
            .children(drawer)
            .children(sheet)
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

                    let can_go_back = window.has_active_dialog(cx)
                        || touch::has_sheet(cx)
                        || this.read(cx).covers_chat();
                    if !can_go_back {
                        return;
                    }

                    window.prevent_default();
                    cx.stop_propagation();
                    if back.phase == BackGesturePhase::Committed {
                        this.update(cx, |this, cx| this.go_back(window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }

    fn covers_chat(&self) -> bool {
        self.list_in_front || self.page.is_some()
    }

    fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
        } else if !touch::close_sheet(window, cx) && self.page.take().is_none() {
            self.list_in_front = false;
        }

        cx.notify();
    }

    fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_in_front = true;
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = Some(page);
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    fn phone_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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
        let menu = round_button("show-list", MENU, "Chats")
            .on_click(cx.listener(|this, _, window, cx| this.show_list(window, cx)));
        header(Some(menu), title, more, cx)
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

    fn drawer(
        &mut self,
        edges: Edges<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let mut lines = Vec::new();
        for (heading, chats) in self.by_age(false, cx) {
            lines.push(Line::Heading(heading));
            lines.extend(chats.into_iter().cloned().map(Line::Chat));
        }

        let headings: Vec<bool> = lines
            .iter()
            .map(|line| matches!(line, Line::Heading(_)))
            .collect();
        if headings != self.drawer.headings {
            self.drawer.state.reset(headings.len());
            self.drawer.headings = headings;
        }

        let this = cx.entity();
        let chats = list(self.drawer.state.clone(), move |index, _, cx| {
            this.update(cx, |this, cx| match lines.get(index) {
                Some(Line::Heading(name)) => age_heading(name.clone(), cx),
                Some(Line::Chat(summary)) => this.listed(summary, cx),
                None => Empty.into_any_element(),
            })
        });
        let new = round_button("new-chat", ADD, "New chat").on_click(cx.listener(
            |this, _, window, cx| {
                this.write_new(window, cx);
                this.view
                    .update(cx, |view, cx| view.start_typing(window, cx));
            },
        ));
        let foot = |id: &'static str, icon: Icon, name: SharedString| {
            list_entry(id, name.clone(), false, cx)
                .min_h(ROW)
                .px(px(20.))
                .gap_3()
                .rounded_none()
                .text_color(colours.text)
                .child(icon.size(px(20.)).flex_none())
                .child(name)
        };
        let is_searched = self.search.has_answer();
        let archived = foot("archived", rows::icon(rows::ARCHIVE), "Archived".into()).on_click(
            cx.listener(|this, _, window, cx| this.show_page(Page::Archived, window, cx)),
        );
        let appearance = foot("appearance", Icon::new(IconName::Sun), "Appearance".into())
            .on_click(
                cx.listener(|this, _, window, cx| this.show_page(Page::Appearance, window, cx)),
            );
        let update = newer_app(self.chats.read(cx).machines(), self.version).map(|version| {
            let name = format!("Update to {version}").into();
            foot("update", rows::icon(DOWNLOAD), name).on_click(|_, _, cx| cx.open_url(NEWEST_APP))
        });
        let results = self.search_results(cx);
        let field = self.search_field(window, cx);
        let content = div()
            .id("chats")
            .test_support()
            .track_focus(&self.list_focus)
            .role(Role::Navigation)
            .aria_label("Chats")
            .occlude()
            .absolute()
            .top_0()
            .bottom_0()
            .v_flex()
            .w(DRAWER + edges.left)
            .max_w(relative(0.9))
            .pt(edges.top)
            .pb(edges.bottom)
            .pl(edges.left)
            .bg(colours.side)
            .child(header(None, "Chats".into(), Some(new), cx))
            .child(field)
            .map(|this| match results {
                Some(results) => this.child(div().flex_1().min_h_0().child(results)),
                None => this.child(chats.flex_1().min_h_0()),
            })
            .when(!is_searched, |this| {
                this.children(update).child(archived).child(appearance)
            })
            .with_animation(
                "slide",
                Animation::new(touch::SLIDE).with_easing(ease_out_quint()),
                |this, shown| this.left(-DRAWER * (1. - shown)),
            );
        let close = cx.entity();
        div()
            .absolute()
            .inset_0()
            .child(touch::scrim("list-scrim", move |_, cx| {
                close.update(cx, |this, cx| {
                    this.list_in_front = false;
                    cx.notify();
                });
            }))
            .child(content)
            .into_any_element()
    }

    /// A chat in the list, with what it does now.
    fn listed(&self, summary: &ChatSummary, cx: &mut Context<Self>) -> AnyElement {
        let chats = self.chats.read(cx);
        let chat = summary.chat;
        let is_current = chats.current() == Some(chat);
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
            .chat_row(("chat", chat), summary, state, is_current, cx)
            .children(status.map(|icon| icon.size(px(20.)).flex_none()))
            .children(works)
            .when(is_current, |this| {
                this.px_3().rounded(px(12.)).font_semibold()
            })
            .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)));
        div()
            .when(is_current, Styled::px_2)
            .child(row)
            .into_any_element()
    }

    fn chat_row(
        &self,
        (part, chat): (&str, ChatId),
        summary: &ChatSummary,
        state: Option<&'static str>,
        is_current: bool,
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
        list_entry(id, label.join(", "), is_current, cx)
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
                .chat_row(("archived", chat), &summary, None, false, cx)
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
        page("Archived chats", rows, cx)
            .children(bare)
            .into_any_element()
    }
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
    page("Appearance", rows, cx).into_any_element()
}

/// What is chosen, and the sheet to choose another.
fn setting<T: Copy + PartialEq + 'static>(
    name: &'static str,
    values: Vec<T>,
    of: fn(&mut Appearance) -> &mut T,
    label: fn(T) -> &'static str,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let chosen = move |cx: &App| *of(&mut appearance(cx));
    let value = label(chosen(cx));
    let sheet = move |cx: &App| {
        let entries = values.iter().map(|value| {
            let value = *value;
            Entry::new(label(value), move |_, cx| {
                change(cx, |appearance| *of(appearance) = value);
            })
            .chosen(chosen(cx) == value)
        });
        Sheet::new(name).heading(name).entries(entries)
    };
    let row = div()
        .id(name)
        .test_support()
        .role(Role::Button)
        .aria_label(SharedString::from(format!("{name}: {value}")))
        .focusable()
        .tab_index(0)
        .cursor_pointer()
        .h_flex()
        .w_full()
        .gap_3()
        .min_h(px(60.))
        .px(px(20.))
        .hover(|style| style.bg(colours.hover))
        .child(div().flex_1().child(name))
        .child(
            div()
                .text_size(text(px(15.), cx))
                .text_color(colours.muted)
                .child(value),
        )
        .child(Icon::new(IconName::ChevronDown).size(px(18.)))
        .on_click(move |_, window, cx| touch::open_sheet(sheet.clone(), window, cx));
    focus_line_inside(row, cx).into_any_element()
}

/// A page over the chat, with the way back to the list.
fn page(
    name: &'static str,
    rows: impl IntoIterator<Item = impl IntoElement>,
    cx: &mut Context<ChatsWindow>,
) -> Stateful<Div> {
    let back = round_button("back-to-chats", BACK, "Back to chats")
        .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)));
    div()
        .id(name)
        .role(Role::Main)
        .v_flex()
        .size_full()
        .child(header(Some(back), name.into(), None, cx))
        .child(
            div()
                .id("page-rows")
                .v_flex()
                .min_h_0()
                .overflow_y_scroll()
                .children(rows),
        )
}

fn header(before: Option<Button>, name: SharedString, after: Option<Button>, cx: &App) -> Div {
    let has_button = before.is_some();
    div()
        .h_flex()
        .flex_none()
        .min_h(HEADER)
        .px_1()
        .when(!has_button, |this| this.pl(px(20.)))
        .gap_1()
        .children(before)
        .child(
            div()
                .id("title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(name.clone())
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(text(px(19.), cx))
                .font_semibold()
                .child(name),
        )
        .children(after)
}

fn round_button(
    id: impl Into<ElementId>,
    picture: &[u8],
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .ghost()
        .with_size(KIT_SIZE)
        .size(PRESSED)
        .rounded(px(24.))
        .icon(rows::icon(picture))
        .accessibility_label(label)
}

fn age_heading(name: SharedString, cx: &App) -> AnyElement {
    div()
        .px(px(20.))
        .pt(px(14.))
        .pb_1()
        .text_size(text(px(14.), cx))
        .font_semibold()
        .text_color(palette(cx).muted)
        .child(name)
        .into_any_element()
}

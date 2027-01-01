//! The window: the list of chats, and the open chat beside it.

use std::{path::PathBuf, rc::Rc, time::Duration};

use gpui_kit::{
    component::{
        ActiveTheme, FocusableExt, Icon, IconName, Sizable, StyledExt, TitleBar,
        button::{Button, ButtonVariants},
        input::InputEvent,
        menu::DropdownMenu,
        sidebar::{Sidebar, SidebarMenuItem},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::{ZonedDateTime, civil::Date};
use runtime_protocol::{
    command::ChatSummary,
    id::{ChatId, GroupId, Mark},
    log::{ChatFolder, Status},
    settings::Group,
};
use ui_appearance::{
    focus_line_inside, icon_button, palette, quiet_button, row, spoken, text, times::age,
};
use ui_chat::{
    chats::{Action, Chats, NewPlace},
    network::Network,
    rows, touch,
    view::{ChatView, Host, TEXT, chat_items, chat_title, show_appearance, symbol},
};

use crate::{
    phone::{Listed, Stack},
    search::{Search, SearchChats},
    section::Section,
};

actions!(chats_app, [NewChat]);

/// The tag of every chat of this app.
pub const TAG: &str = "chat";
const NARROW: Pixels = px(640.);
/// What the title of a chat keeps beside the model in a narrow window.
const TITLE_ROOM: Pixels = px(90.);
/// The model is left out of a narrow window if it would get less.
const LEAST_MODEL_ROOM: Pixels = px(40.);
const MOST_MODEL_ROOM: Pixels = px(96.);
const MINUTE: Duration = Duration::from_secs(60);
const LIST_WIDTH: Pixels = px(244.);
const MYCELIUM: &[u8] = include_bytes!("../icons/mycelium.svg");
pub(crate) const ADD: &[u8] = include_bytes!("../icons/add.svg");
pub(crate) const BACK: &[u8] = include_bytes!("../icons/back.svg");
pub(crate) const MENU: &[u8] = include_bytes!("../icons/menu.svg");
pub(crate) const MORE: &[u8] = include_bytes!("../icons/more.svg");
const BRAND: u32 = 0x7ccba0;

pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("ctrl-n", NewChat, None)]);
    cx.bind_keys(crate::search::bindings());
}

/// Chats in a folder of their own, with nothing around them.
struct Throwaway;

impl Host for Throwaway {
    fn new_title(&self) -> SharedString {
        "New chat".into()
    }

    fn placeholder(&self, _: Option<ChatId>, _: &App) -> SharedString {
        "Message".into()
    }

    fn place(&self, _: Option<GroupId>, _: &App) -> Option<NewPlace> {
        Some(NewPlace {
            folder: ChatFolder::Throwaway,
            machine: None,
            tags: [].into(),
            repository: None,
        })
    }

    fn choices(
        &self,
        _: Option<GroupId>,
        _: &mut Window,
        _: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }

    fn above_message_box(
        &self,
        _: ChatId,
        _: &mut Window,
        _: &mut Context<ChatView>,
    ) -> Vec<AnyElement> {
        Vec::new()
    }
}

pub struct ChatsWindow {
    pub(crate) chats: Entity<Chats>,
    pub(crate) view: Entity<ChatView>,
    pub(crate) search: Search,
    now: Rc<dyn Fn() -> ZonedDateTime>,
    pub(crate) version: &'static str,
    /// The day on which the ages of the chats were last shown.
    today: Date,
    /// Whether the list is in front of the chat, when only one fits.
    pub(crate) list_in_front: bool,
    /// Whether the list has the archived chats, and not the others.
    lists_archived: bool,
    pub(crate) list_focus: FocusHandle,
    pub(crate) stack: Stack,
    pub(crate) listed: Listed,
}

impl ChatsWindow {
    /// `settings_program` is the app that changes the settings of Runtime. `now` is
    /// the clock and the time zone. `version` is that of this app.
    pub fn new(
        chats: Entity<Chats>,
        settings_program: PathBuf,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        version: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let clock = now.clone();
        let view = chats.clone();
        let view = cx.new(|cx| {
            ChatView::new(
                view,
                Rc::new(Throwaway),
                settings_program,
                clock,
                window,
                cx,
            )
        });
        cx.observe(&chats, |_, _, cx| cx.notify()).detach();
        let search = Search::new(window, cx);
        cx.subscribe(&search.input, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.search(cx);
            }
        })
        .detach();

        let today = now().date();
        let clock = now.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let now = clock();
                let midnight = now.tomorrow().and_then(|tomorrow| tomorrow.start_of_day());
                let left = midnight.map(|midnight| now.duration_until(&midnight).unsigned_abs());
                let wait = left.map_or(MINUTE, |left| left.min(MINUTE));
                cx.background_executor().timer(wait).await;
                let today = clock().date();
                let updated = this.update(cx, |this, cx| {
                    if this.today != today {
                        this.today = today;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
        .detach();

        Self {
            chats,
            view,
            search,
            now,
            version,
            today,
            list_in_front: false,
            lists_archived: false,
            list_focus: cx.focus_handle(),
            stack: Stack::default(),
            listed: Listed::default(),
        }
    }

    pub(crate) fn write_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_in_front = false;
        self.lists_archived = false;
        self.chats.update(cx, Chats::write_new);
        self.view.update(cx, |view, cx| view.write(window, cx));
        if touch::is_on(cx) {
            self.show_chat(window, cx);
        }

        cx.notify();
    }

    /// Changes which chats are listed. The control that asked for it goes away,
    /// so the keyboard goes on from the start of the list.
    fn list_archived(&mut self, archived: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.lists_archived = archived;
        self.search
            .input
            .update(cx, |input, cx| input.clean(window, cx));
        self.list_focus.focus(window, cx);
        cx.notify();
    }

    /// Opens a chat, also before Runtime has listed it.
    pub fn open(&mut self, chat: ChatId, window: &mut Window, cx: &mut Context<Self>) {
        self.list_in_front = false;
        self.chats.update(cx, |chats, cx| chats.open(chat, cx));
        self.view.update(cx, |view, cx| view.write(window, cx));
        if touch::is_on(cx) {
            self.show_chat(window, cx);
        }

        cx.notify();
    }

    pub(crate) fn open_at(
        &mut self,
        chat: ChatId,
        entry: Mark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.list_in_front = false;
        self.view
            .update(cx, |view, cx| view.open_at(chat, entry, window, cx));
        if touch::is_on(cx) {
            self.show_chat(window, cx);
        }

        cx.notify();
    }

    /// The chats that are archived, or the others, by when they were last active.
    pub(crate) fn by_age<'a>(
        &self,
        archived: bool,
        cx: &'a App,
    ) -> Vec<(SharedString, Vec<&'a ChatSummary>)> {
        let chats = self.chats.read(cx);
        let now = (self.now)();
        let mut sections: Vec<(SharedString, Vec<&ChatSummary>)> = Vec::new();
        for summary in chats.list().into_iter().flatten() {
            if chats.archived(summary).unwrap_or_default() != archived {
                continue;
            }

            let heading = SharedString::from(age(chats.last_active(summary).0, &now));
            match sections.last_mut() {
                Some((last, listed)) if *last == heading => listed.push(summary),
                _ => sections.push((heading, vec![summary])),
            }
        }

        sections
    }

    fn chat_list(
        &self,
        alone: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chats = self.chats.read(cx);
        let current = chats.current();
        let chats_window = cx.entity();
        let network = self.view.read(cx).network(cx);
        let groups = network.map(Network::groups).unwrap_or_default();
        let mut sections: Vec<Section> = Vec::new();
        for (heading, listed) in self.by_age(self.lists_archived, cx) {
            let mut section = Section {
                heading,
                chats: Vec::new(),
                groups: Vec::new(),
                is_first: sections.is_empty(),
            };
            for summary in listed {
                let archived = chats.archived(summary);
                let group = group_of(summary.group, groups);
                let refused = chats.has_refused(summary.chat);
                let entry = list_entry(summary, refused, current, group, &chats_window, cx);
                let (chat, view) = (summary.chat, self.view.clone());
                let entry =
                    entry.context_menu(move |menu, _, _| chat_items(menu, chat, archived, &view));
                section.chats.push(entry);
                let name = group.map(|(_, group)| group.name.clone().into());
                section.groups.extend(name);
            }

            sections.push(section);
        }

        let colours = *palette(cx);
        let brand = TitleBar::new()
            .window_controls(alone)
            .h(px(54.))
            .pl(if self.lists_archived { px(8.) } else { px(18.) })
            .pr(px(8.))
            .border_b_0()
            .bg(colours.side)
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .gap(if self.lists_archived { px(4.) } else { px(9.) })
                    .child(if self.lists_archived {
                        icon_button("back-to-chats", BACK, "Back to chats", cx)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.list_archived(false, window, cx);
                            }))
                            .into_any_element()
                    } else {
                        Icon::default()
                            .data(MYCELIUM)
                            .size(px(22.))
                            .text_color(rgb(BRAND))
                            .into_any_element()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(text(px(15.), cx))
                            .font_semibold()
                            .child(if self.lists_archived {
                                "Archived"
                            } else {
                                "Mycelium"
                            }),
                    )
                    .when(!self.lists_archived, |this| {
                        this.child(icon_button("new-chat", ADD, "New chat", cx).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.write_new(window, cx);
                            }),
                        ))
                    }),
            );
        let foot = |id: &'static str, icon: Icon, label: &'static str| {
            let entry = Button::new(id)
                .ghost()
                .focus_ring(false)
                .w_full()
                .h(row(px(32.), cx))
                .px(px(10.))
                .rounded(px(7.))
                .text_color(colours.soft)
                .cursor_pointer()
                .accessibility_label(label)
                .child(div().h_flex().w_full().gap_2().child(icon).child(label));
            focus_line_inside(entry, cx)
        };
        let foot = div()
            .v_flex()
            .w_full()
            .gap(px(1.))
            .child(
                foot("archived", rows::icon(rows::ARCHIVE), "Archived").on_click(
                    cx.listener(|this, _, window, cx| this.list_archived(true, window, cx)),
                ),
            )
            .child(
                foot("appearance", Icon::new(IconName::Sun), "Appearance")
                    .on_click(|_, window, cx| show_appearance(window, cx)),
            )
            .child(
                foot(
                    "settings",
                    Icon::new(IconName::Settings),
                    "Runtime settings",
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.view
                        .update(cx, |view, cx| view.open_settings("accounts", window, cx));
                })),
            );
        let (id, name) = if self.lists_archived {
            ("archived-list", "Archived chats")
        } else {
            ("chat-list", "Chats")
        };
        let is_bare = self.lists_archived && sections.is_empty() && chats.list().is_some();
        let list = Sidebar::new(id).w_full().border_0().children(sections);
        let foot = (!self.lists_archived).then(|| {
            div()
                .h_flex()
                .flex_none()
                .px_3()
                .pb_3()
                .text_color(cx.theme().sidebar_foreground)
                .child(foot)
        });
        let is_searched = self.search.has_answer();
        let field = self.search_field(window, cx);
        let results = self.search_results(cx);
        div()
            .id("chats")
            .test_support()
            .track_focus(&self.list_focus)
            .role(Role::Navigation)
            .aria_label(name)
            .v_flex()
            .h_full()
            .bg(colours.side)
            .map(|this| {
                if alone {
                    this.w_full()
                } else {
                    this.w(LIST_WIDTH).flex_none()
                }
            })
            .child(brand)
            .child(field)
            .when(is_bare && !is_searched, |this| {
                this.child(nothing_archived(cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(list)
                    .when(is_searched, Styled::hidden),
            )
            .children(results.map(|results| div().flex_1().min_h_0().child(results)))
            .children(foot)
    }

    fn top_bar(&self, narrow: bool, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let chats = self.chats.read(cx);
        let current = chats.current();
        let summary = current.and_then(|chat| chats.summary(chat));
        let archived = summary.and_then(|summary| chats.archived(summary));
        let runs_on = self.view.read(cx).runs_on(cx);
        let runs_on = runs_on.and_then(|(route, model)| {
            let name = match &model {
                Some(model) => format!("{route}, {model}"),
                None => route,
            };
            let shown = if narrow {
                model.filter(|_| archived != Some(true))?
            } else {
                name.clone()
            };
            Some((SharedString::from(name), shown))
        });
        let title = current.map(|chat| self.view.read(cx).title(chat, cx));
        let folder = current.and_then(|chat| chats.local_folder(chat));
        let view = self.view.clone();
        let colours = *palette(cx);
        let title = div().flex_1().min_w_0().children(title.map(|title| {
            div()
                .id("title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(title.clone())
                .truncate()
                .text_size(text(px(16.), cx))
                .font_semibold()
                .child(title)
        }));
        let runs_on = runs_on.map(|(name, shown)| {
            div()
                .id("runs-on")
                .test_support()
                .role(Role::Label)
                .aria_label(name)
                .h_flex()
                .gap(px(6.))
                .min_w_0()
                .text_size(text(px(13.), cx))
                .text_color(colours.muted)
                .when(!narrow, |this| {
                    this.child(rows::icon(rows::ROUTE).size(px(15.)))
                })
                .child(div().min_w_0().truncate().child(shown))
        });
        let bar = div()
            .h_flex()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .min_w_0()
            .when(!narrow, Styled::gap_2)
            .when(narrow, |this| {
                this.child(
                    icon_button("show-list", MENU, "Chats", cx).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.list_in_front = true;
                            cx.notify();
                        },
                    )),
                )
            })
            .map(|this| {
                if !narrow {
                    let runs_on = runs_on.map(|runs_on| runs_on.max_w(relative(0.45)));
                    return this.child(title).children(runs_on);
                }

                let title_and_model = container_query(move |room, _, _| {
                    let (before_title, before_model, after_model) = (px(6.), px(8.), px(4.));
                    let gaps = before_title + before_model + after_model;
                    let left = room.width - TITLE_ROOM - gaps;
                    let model = runs_on.filter(|_| left >= LEAST_MODEL_ROOM).map(|model| {
                        model
                            .flex_none()
                            .max_w(left.min(MOST_MODEL_ROOM))
                            .ml(before_model)
                            .mr(after_model)
                    });
                    div()
                        .h_flex()
                        .size_full()
                        .child(title.ml(before_title))
                        .children(model)
                });
                this.child(title_and_model.flex_1().min_w_0())
            })
            .when_some(current.filter(|_| archived == Some(true)), |this, chat| {
                this.child(
                    quiet_button("restore", "Restore", cx)
                        .icon(rows::icon(rows::RESTORE))
                        .when(narrow, |button| button.mx(px(4.)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let action = Action::SetArchived(chat, false);
                            this.view
                                .update(cx, |view, cx| view.act(action, window, cx));
                        })),
                )
            })
            .when_some(folder, |this, folder| {
                this.child(
                    icon_button("open-folder", rows::FOLDER, "Open folder", cx)
                        .on_click(move |_, _, cx| cx.open_with_system(&folder)),
                )
            })
            .when_some(current, |this, chat| {
                this.child(
                    icon_button("chat-menu", MORE, "More for this chat", cx)
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                            chat_items(menu, chat, archived, &view)
                        }),
                )
            });
        TitleBar::new()
            .h(px(54.))
            .pl(if narrow { px(8.) } else { px(28.) })
            .border_b_0()
            .bg(colours.background)
            .child(div().relative().flex_1().h_full().child(bar))
    }
}

impl Render for ChatsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if touch::is_on(cx) {
            return self.on_phone(window, cx);
        }

        let narrow = window.viewport_size().width < NARROW;
        let list_only = narrow && self.list_in_front;
        let chat = (!list_only).then(|| {
            div()
                .id("chat")
                .role(Role::Main)
                .v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(self.top_bar(narrow, cx))
                .child(div().flex_1().min_h_0().child(self.view.clone()))
        });
        div()
            .flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(text(TEXT, cx))
            .line_height(relative(1.5))
            .on_action(cx.listener(|this, _: &NewChat, window, cx| this.write_new(window, cx)))
            .on_action(cx.listener(move |this, _: &SearchChats, window, cx| {
                if narrow {
                    this.list_in_front = true;
                    cx.notify();
                }

                this.search.input.update(cx, |input, cx| {
                    input.focus(window, cx);
                    input.select_all(window, cx);
                });
            }))
            .when(!narrow || list_only, |this| {
                this.child(self.chat_list(list_only, window, cx))
            })
            .children(chat)
            .into_any_element()
    }
}

pub(crate) fn group_of(
    group: Option<GroupId>,
    groups: &[(Option<GroupId>, Group)],
) -> Option<&(Option<GroupId>, Group)> {
    let known = groups.iter().find(|(id, _)| *id == group);
    known.or(groups.last()).filter(|_| groups.len() > 1)
}

pub(crate) fn nothing_archived(cx: &App) -> impl IntoElement + use<> {
    let words = "No archived chats";
    let content = div()
        .px(px(20.))
        .pt_3()
        .text_color(palette(cx).muted)
        .child(words);
    spoken(content, "nothing-archived", Role::Status, words)
}

/// What a chat does now, in words.
pub(crate) fn state_of(status: Status, refused: bool) -> Option<&'static str> {
    match status {
        _ if refused => Some("Message not sent"),
        Status::Starting | Status::Working => Some("Working"),
        Status::Waiting => Some("Waiting for your answer"),
        Status::Paused => Some("Paused"),
        Status::Failed => Some("Failed"),
        Status::Idle => None,
    }
}

fn list_entry(
    summary: &ChatSummary,
    refused: bool,
    current: Option<ChatId>,
    group: Option<&(Option<GroupId>, Group)>,
    window: &Entity<ChatsWindow>,
    cx: &App,
) -> SidebarMenuItem {
    let chat = summary.chat;
    let title = chat_title(summary);
    let state = state_of(summary.status, refused);
    let mut label = title.to_string();
    let group_name = group.map(|(_, group)| group.name.as_str());
    for detail in state.into_iter().chain(group_name) {
        label = format!("{label}, {detail}");
    }

    let symbol = group.map(|(id, group)| symbol(*id, group, cx));
    let status = summary.status;
    let open = window.clone();
    SidebarMenuItem::new(title)
        .id(ElementId::Name(format!("chat-{chat}").into()))
        .accessibility_label(label)
        .when_some(symbol, SidebarMenuItem::icon)
        .rounded(px(7.))
        .text_size(text(px(14.), cx))
        .active(current == Some(chat))
        .on_click(move |_, window, cx| {
            open.update(cx, |this, cx| this.open(chat, window, cx));
        })
        .suffix(move |_, cx| match status {
            _ if refused => Icon::new(IconName::CircleAlert).small().into_any_element(),
            Status::Starting | Status::Working => Spinner::new().small().into_any_element(),
            Status::Waiting => Icon::new(IconName::Bell)
                .small()
                .text_color(palette(cx).warning)
                .into_any_element(),
            Status::Paused => Icon::new(IconName::Pause).small().into_any_element(),
            Status::Failed => Icon::new(IconName::CircleAlert).small().into_any_element(),
            Status::Idle => Empty.into_any_element(),
        })
}

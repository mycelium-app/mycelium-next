//! The assistants: beside the workspaces, on a page of their own, and the top of
//! the page of one.

use gpui_kit::{
    component::{
        StyledExt,
        menu::{DropdownMenu, PopupMenu},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{ChatId, GroupId, Timestamp};
use ui_appearance::{palette, row, text, times::distance};
use ui_chat::network::Network;
use workspaces_protocol::{
    message::What,
    record::{Assistant, AssistantId},
};

use crate::{
    assistant_form::{AssistantForm, Left, open_edit},
    goal::open_goal,
    icons::{self, icon},
    listing::{self, Stage, short_age},
    widgets::{
        PAGE_WIDTH, assistant_picture, confirm, entry as item, heading, link, main_button,
        one_line, page, picture_button, stage_sign, title,
    },
    window::{Page, WorkspacesWindow},
};

/// How many show beside the workspaces.
const RECENT: usize = 5;

/// An assistant, as the lists show it.
struct Row {
    assistant: AssistantId,
    group: Option<GroupId>,
    known: Assistant,
    /// Only what the person should know about.
    stage: Option<Stage>,
    at: Timestamp,
}

impl Row {
    fn chat(&self) -> ChatId {
        self.known.chat(self.assistant)
    }

    fn label(&self, group: Option<&str>, age: &str) -> String {
        let state = self.stage.map_or(age, |stage| stage.name());
        let parts = [group, Some(self.known.name.as_str()), Some(state)];
        parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
    }
}

impl WorkspacesWindow {
    /// Those of the chosen group, most recently active first.
    fn assistant_rows(&self, cx: &App) -> Vec<Row> {
        let chats = self.chats.read(cx);
        let records = self.servers.read(cx).records();
        let assistants = records.assistants();
        let mut rows: Vec<Row> = assistants
            .filter(|(group, ..)| self.is_listed(*group))
            .map(|(group, id, known)| {
                let chat = known.chat(id);
                let summary = chats.summary(chat);
                let entry = summary.map(|summary| listing::entry(summary, chats, records));
                let stage = match &entry {
                    Some(entry) => Some(entry.stage),
                    None => chats.has_refused(chat).then_some(Stage::Failed),
                };
                let is_told = |stage: &Stage| !matches!(stage, Stage::ToReview | Stage::Settled);
                Row {
                    assistant: id,
                    group,
                    known: known.clone(),
                    stage: stage.filter(is_told),
                    at: entry.map_or(known.created_at, |entry| entry.at),
                }
            })
            .collect();
        rows.sort_by_key(|row| std::cmp::Reverse(row.at));
        rows
    }

    fn group_name(&self, group: Option<GroupId>, cx: &App) -> Option<String> {
        self.group(group, cx).map(|(_, group)| group.name.clone())
    }

    /// The part of the sidebar above the workspaces.
    pub(crate) fn assistant_section(&self, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let mut rows = self.assistant_rows(cx);
        rows.truncate(RECENT);
        let groups = self.network(cx).map(Network::groups).unwrap_or_default();
        rows.sort_by_key(|row| {
            let place = groups.iter().position(|(id, _)| *id == row.group);
            (place, row.known.name.to_lowercase())
        });
        let rows: Vec<_> = rows
            .iter()
            .map(|row| self.assistant_link(row, cx))
            .collect();
        let is_loaded = self.servers.read(cx).records().is_loaded();
        let has_none = rows.is_empty() && self.only_group.is_none() && is_loaded;
        let (label, name, is_shown) = if has_none {
            let is_shown = self.page == Page::NewAssistant;
            ("New assistant", "New assistant", is_shown)
        } else {
            let is_shown = self.page == Page::Assistants;
            ("Show all assistants", "Show all", is_shown)
        };
        let beside = link("all-assistants", label, is_shown, cx)
            .px(px(7.))
            .py(px(2.))
            .text_size(text(px(12.5), cx))
            .text_color(colours.muted)
            .child(name)
            .on_click(cx.listener(move |this, _, window, cx| {
                if has_none {
                    this.write_assistant(window, cx);
                } else {
                    this.show_page(Page::Assistants, cx);
                }
            }));
        div()
            .v_flex()
            .flex_none()
            .pb(px(8.))
            .child(
                div()
                    .h_flex()
                    .pl_2()
                    .pr(px(1.))
                    .pt(px(6.))
                    .pb(px(2.))
                    .child(heading("Assistants", cx).flex_1())
                    .child(beside),
            )
            .children(rows)
    }

    fn assistant_link(&self, assistant: &Row, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let chat = assistant.chat();
        let current = self.chats.read(cx).current();
        let is_shown = self.page == Page::Workspaces && current == Some(chat);
        let age = short_age(assistant.at, self.time());
        let group = self.group_name(assistant.group, cx);
        let known = &assistant.known;
        let sign = assistant.stage.and_then(|stage| stage_sign(stage, cx));
        let sign = sign.unwrap_or_else(|| {
            div()
                .flex_none()
                .text_size(text(px(12.5), cx))
                .text_color(colours.muted)
                .child(age.clone())
                .into_any_element()
        });
        link(
            ElementId::Name(format!("assistant-{chat}").into()),
            assistant.label(group.as_deref(), &age),
            is_shown,
            cx,
        )
        .gap(px(9.))
        .min_h(row(px(32.), cx))
        .px_2()
        .child(assistant_picture(&known.icon, &known.colour, px(22.), cx))
        .child(
            div()
                .h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(5.))
                .children(group.map(|group| {
                    one_line(group)
                        .flex_shrink_0()
                        .max_w(relative(0.5))
                        .font_semibold()
                        .text_color(colours.text)
                }))
                .child(one_line(known.name.clone())),
        )
        .child(sign)
        .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)))
        .into_any_element()
    }

    pub(crate) fn all_assistants(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.assistant_rows(cx);
        let is_loaded = self.servers.read(cx).records().is_loaded();
        let nothing = (rows.is_empty() && is_loaded).then(|| {
            div()
                .pt_2()
                .text_color(palette(cx).muted)
                .child("No assistants yet")
        });
        let rows: Vec<_> = rows.iter().map(|row| self.assistant_row(row, cx)).collect();
        let new = main_button("new-assistant", "New assistant")
            .icon(icon(icons::ADD).size_4())
            .on_click(cx.listener(|this, _, window, cx| this.write_assistant(window, cx)));
        div()
            .v_flex()
            .size_full()
            .child(Self::title_bar(
                div()
                    .h_flex()
                    .w_full()
                    .max_w(PAGE_WIDTH)
                    .mx_auto()
                    .child(title("Assistants", px(20.), cx).flex_1())
                    .child(new),
                cx,
            ))
            .child(
                page("assistants-page").py(px(10.)).child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(PAGE_WIDTH)
                        .mx_auto()
                        .children(rows)
                        .children(nothing),
                ),
            )
            .into_any_element()
    }

    fn assistant_row(&self, assistant: &Row, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let chat = assistant.chat();
        let age = format!("{} ago", distance(assistant.at.0, &(self.now)()));
        let group = self.group_name(assistant.group, cx);
        let known = &assistant.known;
        let sign = assistant.stage.and_then(|stage| stage_sign(stage, cx));
        let sign = sign.unwrap_or_else(|| {
            div()
                .flex_none()
                .text_size(text(px(13.), cx))
                .text_color(colours.muted)
                .child(age.clone())
                .into_any_element()
        });
        link(
            ElementId::Name(format!("open-assistant-{chat}").into()),
            assistant.label(group.as_deref(), &age),
            false,
            cx,
        )
        .gap_3()
        .min_h(row(px(60.), cx))
        .px(px(10.))
        .child(assistant_picture(&known.icon, &known.colour, px(34.), cx))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    one_line(known.name.clone())
                        .font_medium()
                        .text_color(colours.text),
                )
                .children(group.map(|group| {
                    one_line(group)
                        .text_size(text(px(13.), cx))
                        .text_color(colours.muted)
                })),
        )
        .child(sign)
        .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)))
        .into_any_element()
    }

    /// Shows an empty form for a new assistant.
    fn write_assistant(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (chats, servers) = (self.chats.clone(), self.servers.clone());
        let group = self.only_group;
        let form = cx.new(|cx| AssistantForm::new(chats, servers, group, window, cx));
        cx.subscribe_in(&form, window, |this, _, Left(made): &Left, window, cx| {
            this.new_assistant = None;
            match made {
                Some(assistant) => {
                    let chat = this.servers.read(cx).records().chat_of(*assistant);
                    this.open(chat, window, cx);
                }
                None => this.show_page(Page::Assistants, cx),
            }
        })
        .detach();
        self.new_assistant = Some(form);
        self.show_page(Page::NewAssistant, cx);
    }

    pub(crate) fn new_assistant(&self, cx: &App) -> AnyElement {
        div()
            .v_flex()
            .size_full()
            .child(Self::title_bar(
                div().w_full().max_w(PAGE_WIDTH).mx_auto().child(title(
                    "New assistant",
                    px(20.),
                    cx,
                )),
                cx,
            ))
            .child(
                page("new-assistant-page").py(px(10.)).child(
                    div()
                        .w_full()
                        .max_w(PAGE_WIDTH)
                        .mx_auto()
                        .children(self.new_assistant.clone()),
                ),
            )
            .into_any_element()
    }

    /// What is above the chat of an assistant.
    pub(crate) fn assistant_header(
        &self,
        id: AssistantId,
        can_show_panel: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let bar = div().h_flex().w_full().min_w_0().gap(px(10.));
        let records = self.servers.read(cx).records();
        let Some((group, known)) = records.assistant(id) else {
            return bar;
        };
        let known = known.clone();
        let menu = self.assistant_menu(id, group, known.clone(), cx);
        bar.child(assistant_picture(&known.icon, &known.colour, px(26.), cx))
            .child(title(known.name.clone(), px(16.), cx).flex_shrink_1())
            .child(div().flex_1())
            .when(can_show_panel, |this| this.child(Self::show_panel(cx)))
            .child(
                picture_button(
                    "assistant-menu",
                    icons::MORE,
                    format!("More for {}", known.name),
                )
                .dropdown_menu_with_anchor(Anchor::TopRight, menu),
            )
    }

    fn assistant_menu(
        &self,
        id: AssistantId,
        group: Option<GroupId>,
        known: Assistant,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static + use<>
    {
        let chat = known.chat(id);
        let has_started = self.chats.read(cx).summary(chat).is_some();
        let goal = self.servers.read(cx).records().goal(group, chat).cloned();
        let (chats, servers) = (self.chats.clone(), self.servers.clone());
        let this = cx.entity();
        move |menu, _, _| {
            let (chats, saved) = (chats.clone(), servers.clone());
            let shown = known.clone();
            let menu = menu
                .min_w(px(200.))
                .item(item("Edit", icons::EDIT, move |window, cx| {
                    let (chats, servers) = (chats.clone(), saved.clone());
                    open_edit(chats, servers, group, id, &shown, window, cx);
                }));
            let menu = if has_started {
                let (servers, goal) = (servers.clone(), goal.clone());
                let name = if goal.is_some() {
                    "Edit goal"
                } else {
                    "Set a goal"
                };
                menu.item(item(name, icons::GOAL, move |window, cx| {
                    open_goal(group, chat, goal.as_ref(), &servers, window, cx);
                }))
            } else {
                menu
            };
            let (this, name) = (this.clone(), known.name.clone());
            let delete = item("Delete", icons::DELETE, move |window, cx| {
                let this = this.clone();
                confirm(
                    format!("Delete “{name}”?"),
                    "Its chat, files, schedules and secrets are deleted. The workspaces it \
                     started stay. This cannot be undone.",
                    "Delete",
                    window,
                    cx,
                    move |_, cx| {
                        this.update(cx, |this, cx| {
                            this.change(group, What::DeleteAssistant { assistant: id }, cx);
                            this.leave_assistant(cx);
                        });
                    },
                );
            });
            menu.separator().item(delete.danger())
        }
    }
}

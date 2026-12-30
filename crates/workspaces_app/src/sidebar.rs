//! The rail, and the list of workspaces beside it.

use gpui_kit::{
    component::{
        StyledExt, TitleBar,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::GroupId;
use ui_appearance::{agent_picture, group_colour, list_entry, palette, row, text};
use ui_chat::network::Network;
use workspaces_protocol::record::Key;

use crate::{
    icons::{self, icon},
    import::open_import,
    listing::{Entry, Stage, short_age},
    widgets::{entry as item, heading, one_line, sign, symbol},
    window::{Page, WorkspacesWindow},
};

pub const RAIL_WIDTH: Pixels = px(52.);
const WIDTH: Pixels = px(330.);

impl WorkspacesWindow {
    pub(crate) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fits = Self::fits_sidebar(window);
        if self.page.has_list() {
            let is_shown = self.sidebar.is_shown(fits);
            self.sidebar.show(fits, !is_shown);
        } else {
            self.show_page(Page::Workspaces, cx);
            self.sidebar.show(fits, true);
        }

        cx.notify();
    }

    pub(crate) fn rail(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let is_listed = self.page.has_list() && self.sidebar.is_shown(Self::fits_sidebar(window));
        let needed = self.needed(cx).len();
        let button = |id: &'static str, picture: &[u8], label: String, is_shown: bool| {
            Button::new(id)
                .ghost()
                .size(px(42.))
                .rounded(px(12.))
                .text_color(colours.soft)
                .icon(icon(picture).size(px(19.)))
                .accessibility_label(label.clone())
                .tooltip(label)
                .when(is_shown, |this| this.bg(colours.selected))
        };
        let sidebar = if is_listed {
            "Hide sidebar"
        } else {
            "Show sidebar"
        };
        let needs_you = if needed == 0 {
            "Needs you".to_owned()
        } else {
            format!("Needs you, {needed}")
        };
        let view = self.view.clone();
        let importing = (self.chats.clone(), self.servers.clone());
        div()
            .id("rail")
            .role(Role::Navigation)
            .aria_label("Pages")
            .v_flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .w(RAIL_WIDTH)
            .h_full()
            .py(px(6.))
            .bg(rail_colour(cx))
            .child(
                button("toggle-sidebar", icons::SIDEBAR, sidebar.to_owned(), false)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx))),
            )
            .child(
                button(
                    "new-workspace",
                    icons::ADD,
                    "New workspace".to_owned(),
                    false,
                )
                .on_click(cx.listener(|this, _, window, cx| this.write_new(window, cx))),
            )
            .child(
                button(
                    "workspaces",
                    icons::FOLDER,
                    "Workspaces".to_owned(),
                    self.page.has_list(),
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::Workspaces, cx))),
            )
            .child(div().h(px(1.)).w(px(28.)).my(px(5.)).bg(colours.line))
            .child(
                button(
                    "artefacts",
                    icons::ARTEFACTS,
                    "Artefacts".to_owned(),
                    self.page == Page::Artefacts,
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::Artefacts, cx))),
            )
            .child(
                div()
                    .relative()
                    .child(
                        button(
                            "needs-you",
                            icons::BELL,
                            needs_you,
                            self.page == Page::NeedsYou,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::NeedsYou, cx))),
                    )
                    .when(needed > 0, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .right(px(-1.))
                                .px(px(5.))
                                .rounded(px(6.))
                                .bg(colours.warning)
                                .text_color(colours.background)
                                .text_size(px(11.))
                                .line_height(px(16.))
                                .font_bold()
                                .child(needed.to_string()),
                        )
                    }),
            )
            .child(
                button(
                    "history",
                    icons::HISTORY,
                    "History".to_owned(),
                    self.page == Page::History,
                )
                .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::History, cx))),
            )
            .child(div().flex_1())
            .child(
                button("settings", icons::SETTINGS, "Settings".to_owned(), false)
                    .dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
                        let (view, importing) = (view.clone(), importing.clone());
                        menu.item(item("Appearance", icons::APPEARANCE, |window, cx| {
                            Self::show_appearance(window, cx);
                        }))
                        .item(item(
                            "Runtime settings",
                            icons::RUNTIME,
                            move |window, cx| {
                                view.update(cx, |view, cx| {
                                    view.open_settings("accounts", window, cx);
                                });
                            },
                        ))
                        .item(item(
                            "Import from Mycelium",
                            icons::IMPORT,
                            move |window, cx| {
                                let (chats, servers) = importing.clone();
                                open_import(chats, servers, window, cx);
                            },
                        ))
                    }),
            )
    }

    /// `is_alone` if there is no room for a page beside it.
    pub(crate) fn workspace_list(
        &self,
        is_alone: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let mut entries = self.entries(cx);
        entries.retain(|entry| entry.archived != Some(true));
        let sections = Stage::ALL.map(|stage| {
            let of_stage: Vec<&Entry> = entries
                .iter()
                .filter(|entry| entry.stage == stage)
                .collect();
            (!of_stage.is_empty()).then(|| self.section(stage, &of_stage, cx))
        });
        div()
            .id("workspace-list")
            .role(Role::Navigation)
            .aria_label("Workspaces")
            .v_flex()
            .h_full()
            .bg(colours.side)
            .map(|this| {
                if is_alone {
                    this.flex_1().min_w_0()
                } else {
                    this.w(WIDTH).flex_none()
                }
            })
            .child(
                TitleBar::new()
                    .window_controls(is_alone)
                    .h(px(54.))
                    .px_0()
                    .border_b_0()
                    .bg(colours.side)
                    .child(self.group_filter(cx)),
            )
            .child(
                div()
                    .id("workspace-rows")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb_3()
                    .child(self.assistant_section(cx))
                    .child(heading("Workspaces", cx).px_2().pt(px(8.)).pb(px(4.)))
                    .children(sections.into_iter().flatten()),
            )
    }

    fn group_filter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let groups = self.network(cx).map(Network::groups).unwrap_or_default();
        let groups: Vec<(Option<GroupId>, SharedString)> = groups
            .iter()
            .map(|(id, group)| (*id, group.name.clone().into()))
            .collect();
        let chosen = self.only_group;
        let name = groups.iter().find(|(id, _)| Some(*id) == chosen);
        let name = name.map_or_else(|| "All groups".into(), |(_, name)| name.clone());
        let this = cx.entity();
        Button::new("group-filter")
            .ghost()
            .w_full()
            .h(px(54.))
            .px(px(16.))
            .rounded_none()
            .text_color(colours.soft)
            .accessibility_label(format!("Groups: {name}"))
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .gap(px(10.))
                    .child(icon(icons::ALL_GROUPS).size(px(17.)))
                    .child(one_line(name).flex_1())
                    .child(icon(icons::DOWN).size_4()),
            )
            .dropdown_menu(move |menu, _, _| {
                let options = groups.iter().map(|(id, name)| (Some(*id), name.clone()));
                let all = std::iter::once((None, SharedString::from("All groups")));
                all.chain(options).fold(
                    menu.accessibility_label("Groups")
                        .min_w(px(314.))
                        .scrollable(true),
                    |menu, (only, name)| {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(name).checked(only == chosen).on_click(
                            move |_, _, cx| {
                                this.update(cx, |this, cx| {
                                    this.only_group = only;
                                    cx.notify();
                                });
                            },
                        ))
                    },
                )
            })
    }

    fn section(&self, stage: Stage, entries: &[&Entry], cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let (picture, colour) = match stage {
            Stage::NeedsInput => (icons::NEEDS_INPUT, colours.warning),
            Stage::Failed => (icons::FAILED, colours.bad),
            Stage::ToReview => (icons::REVIEW, colours.warning),
            Stage::Working => (icons::WORKING, colours.accent),
            Stage::Settled => (icons::CHECK, colours.muted),
        };
        let is_open = stage != Stage::Settled || self.shows_settled;
        let name = match stage {
            Stage::Settled => format!("Settled ({})", entries.len()),
            _ => stage.name().to_owned(),
        };
        let content = |this: Div| {
            this.h_flex()
                .gap(px(9.))
                .text_size(text(px(13.), cx))
                .font_medium()
                .text_color(colours.muted)
                .child(icon(picture).size_4().text_color(colour))
                .child(name.clone())
        };
        let head = if stage == Stage::Settled {
            let arrow = if is_open { icons::DOWN } else { icons::RIGHT };
            list_entry("settled", name.clone(), false, cx)
                .role(Role::Button)
                .aria_expanded(is_open)
                .mt(px(8.))
                .py(px(5.))
                .child(content(div()).child(icon(arrow).size(px(15.))))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.shows_settled = !this.shows_settled;
                    cx.notify();
                }))
                .into_any_element()
        } else {
            content(div())
                .id(stage.name())
                .test_support()
                .role(Role::Heading)
                .aria_level(3)
                .aria_label(stage.name())
                .pt(px(13.))
                .pb(px(5.))
                .px_2()
                .into_any_element()
        };
        let rows: Vec<_> = entries
            .iter()
            .filter(|_| is_open)
            .map(|entry| self.workspace_row(entry, cx))
            .collect();
        div()
            .v_flex()
            .flex_none()
            .child(head)
            .children(rows)
            .into_any_element()
    }

    fn workspace_row(&self, entry: &Entry, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let chat = entry.chat;
        let chats = self.chats.read(cx);
        let is_shown = self.page == Page::Workspaces && chats.current() == Some(chat);
        let age = short_age(entry.at, self.time());
        let branch = self.branches.read(cx).of(chat).map(str::to_owned);
        let harness = entry.harness.as_ref();
        let harness_name = harness.map(|harness| chats.harness_name(harness));
        let machine = self.machine(entry, cx);
        let label = [
            Some(entry.name.clone()),
            entry.folder.clone(),
            branch.clone(),
            Some(age.clone()),
        ];
        let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let is_pending = self
            .servers
            .read(cx)
            .records()
            .is_slow(entry.group, &Key::Workspace(chat));
        let place = (entry.folder.is_some() || branch.is_some()).then(|| {
            div()
                .h_flex()
                .min_w_0()
                .gap(px(5.))
                .text_size(text(px(12.), cx))
                .line_height(relative(1.33))
                .text_color(colours.muted)
                .children(entry.folder.clone().map(|folder| {
                    one_line(folder)
                        .flex_shrink_0()
                        .max_w(relative(0.6))
                        .font_medium()
                        .text_color(colours.soft)
                        .mr(px(5.))
                }))
                .children(branch.map(|branch| {
                    div()
                        .h_flex()
                        .min_w_0()
                        .gap(px(5.))
                        .child(icon(icons::BRANCH).size(px(12.)).flex_none())
                        .child(one_line(branch))
                }))
        });
        let signs = harness
            .zip(harness_name)
            .map(|(harness, name)| {
                let picture = agent_picture(harness.as_str());
                sign("harness", picture, px(15.), colours.muted, name).into_any_element()
            })
            .into_iter()
            .chain(machine.map(|(picture, name)| {
                let colour = machine_colour(&name);
                sign("machine", picture, px(15.), colour, name).into_any_element()
            }));
        list_entry(
            ElementId::Name(format!("workspace-{chat}").into()),
            label,
            is_shown,
            cx,
        )
        .gap_2()
        .min_h(row(px(45.), cx))
        .pl(px(20.))
        .pr_2()
        .py(px(5.))
        .when(is_pending, |this| this.opacity(0.6))
        .child(symbol(self.group(entry.group, cx), px(17.), cx))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    one_line(entry.name.clone())
                        .line_height(relative(1.36))
                        .when(is_shown, |this| this.font_medium()),
                )
                .children(place),
        )
        .child(
            div()
                .flex_none()
                .text_size(text(px(12.5), cx))
                .text_color(colours.muted)
                .child(age),
        )
        .children(signs)
        .on_click(cx.listener(move |this, _, window, cx| this.open(chat, window, cx)))
        .into_any_element()
    }
}

/// The colour that stands for a machine wherever it shows.
pub fn machine_colour(name: &str) -> Hsla {
    const COLOURS: [&str; 6] = ["purple", "green", "teal", "yellow", "pink", "blue"];
    let sum = name.bytes().map(usize::from).sum::<usize>();
    group_colour(COLOURS[sum % COLOURS.len()])
}

fn rail_colour(cx: &App) -> Hsla {
    let colours = palette(cx);
    let shade = if colours.dark { 0.7 } else { 0.96 };
    Hsla {
        l: colours.side.l * shade,
        ..colours.side
    }
}

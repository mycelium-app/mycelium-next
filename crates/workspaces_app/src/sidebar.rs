//! The sidebar: the pages, the assistants and the workspaces.

use std::rc::Rc;

use gpui_kit::{
    base::ObservedElement,
    component::{StyledExt, TitleBar, button::Button},
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::GroupId;
use ui_appearance::{
    agent_picture, group_colour, palette,
    sidebar::{self, WIDTH},
};
use ui_chat::{network::Network, touch};
use workspaces_protocol::record::Key;

use crate::{
    controls::{icon_button, list_entry, row, select, text},
    icons::{self, icon},
    import::open_import,
    listing::{Entry, Stage, short_age},
    menu::{Choice, MenuButton},
    widgets::{heading_text, one_line, sign, symbol, title_bar},
    window::{Page, WorkspacesWindow},
};

/// The window whose sidebar is out of sight, for the title rows of the pages.
struct Hidden(WeakEntity<WorkspacesWindow>);

impl Global for Hidden {}

/// Shows the sidebar again, if it is hidden.
pub fn show_button(cx: &App) -> Option<Button> {
    let window = cx.try_global::<Hidden>()?.0.clone();
    let button = icon_button("show-sidebar", icons::SIDEBAR, "Show sidebar", cx);
    Some(button.flex_none().on_click(move |_, shown_in, cx| {
        let _ = window.update(cx, |this, cx| this.toggle_sidebar(shown_in, cx));
    }))
}

/// The title row of a page, which starts with the button for a hidden sidebar.
pub fn page_title_bar(content: impl IntoElement, cx: &App) -> TitleBar {
    let colour = palette(cx).background;
    let Some(button) = show_button(cx) else {
        return title_bar(content, px(24.), colour, cx);
    };
    let content = div()
        .h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(button)
        .child(div().flex_1().min_w_0().child(content));
    title_bar(content, px(12.), colour, cx)
}

/// The room for a page, beside the sidebar if that shows.
pub fn page_width(window: &Window, cx: &App) -> Pixels {
    let all = window.viewport_size().width;
    if cx.has_global::<Hidden>() {
        all
    } else {
        all - WIDTH
    }
}

impl WorkspacesWindow {
    pub(crate) fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let fits = Self::fits_sidebar(window);
        let is_shown = self.sidebar.is_shown(fits);
        self.sidebar.show(fits, !is_shown);
        cx.notify();
    }

    /// Has the title rows know whether the sidebar shows, before they are drawn.
    pub(crate) fn tell_title_rows(is_shown: bool, cx: &mut Context<Self>) {
        if !is_shown {
            cx.set_global(Hidden(cx.weak_entity()));
        } else if cx.has_global::<Hidden>() {
            cx.remove_global::<Hidden>();
        }
    }

    /// `is_alone` if there is no room for a page beside it.
    pub(crate) fn sidebar(
        &self,
        is_alone: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let hide = icon_button("hide-sidebar", icons::SIDEBAR, "Hide sidebar", cx)
            .on_click(cx.listener(|this, _, window, cx| this.toggle_sidebar(window, cx)));
        let new = icon_button("new-workspace", icons::ADD, "New workspace", cx)
            .on_click(cx.listener(|this, _, window, cx| this.write_new(window, cx)));
        let name_row = sidebar::name_row(
            icon(icons::FOLDER),
            "Workspaces",
            [hide.into_any_element(), new.into_any_element()],
            is_alone,
            cx,
        );

        let needed = self.needed(cx).len();
        let needs_you = self
            .page_link("needs-you", icons::BELL, "Needs you", Page::NeedsYou, cx)
            .when(needed > 0, |this| {
                this.aria_label(format!("Needs you, {needed}")).child(
                    div()
                        .flex_none()
                        .text_size(text(px(13.), cx))
                        .font_semibold()
                        .text_color(colours.warning)
                        .child(needed.to_string()),
                )
            });
        let list = sidebar::list()
            .child(self.group_filter(cx))
            .child(needs_you)
            .child(self.page_link(
                "artefacts",
                icons::ARTEFACTS,
                "Artefacts",
                Page::Artefacts,
                cx,
            ))
            .child(self.page_link("history", icons::HISTORY, "History", Page::History, cx))
            .child(self.assistant_section(cx).pt(px(6.)))
            .children(self.sections("", cx));

        let (chats, servers) = (self.chats.clone(), self.servers.clone());
        let foot = sidebar::foot()
            .child(
                sidebar::link(
                    "appearance",
                    icon(icons::APPEARANCE),
                    "Appearance",
                    false,
                    cx,
                )
                .on_click(|_, window, cx| Self::show_appearance(window, cx)),
            )
            .child(
                sidebar::link(
                    "settings",
                    icon(icons::SETTINGS),
                    "Runtime settings",
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.view
                        .update(cx, |view, cx| view.open_settings("accounts", window, cx));
                })),
            )
            .child(
                sidebar::link(
                    "import",
                    icon(icons::IMPORT),
                    "Import from Mycelium",
                    false,
                    cx,
                )
                .on_click(move |_, window, cx| {
                    open_import(chats.clone(), servers.clone(), window, cx);
                }),
            );
        sidebar::frame("Workspaces", is_alone, cx)
            .child(name_row)
            .child(list)
            .child(foot)
    }

    fn page_link(
        &self,
        id: &'static str,
        picture: &[u8],
        name: &'static str,
        page: Page,
        cx: &mut Context<Self>,
    ) -> ObservedElement<Stateful<Div>> {
        sidebar::link(id, icon(picture), name, self.page == page, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.show_page(page, cx)))
    }

    /// The workspaces with the wanted words, under where they stand.
    pub(crate) fn sections(&self, wanted: &str, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut entries = self.entries(cx);
        entries.retain(|entry| entry.archived != Some(true) && self.matches(entry, wanted, cx));
        let is_open = self.shows_settled || !wanted.is_empty();
        let sections = Stage::ALL.map(|stage| {
            let of_stage: Vec<&Entry> = entries
                .iter()
                .filter(|entry| entry.stage == stage)
                .collect();
            let is_open = is_open || stage != Stage::Settled;
            (!of_stage.is_empty()).then(|| self.section(stage, &of_stage, is_open, cx))
        });
        sections.into_iter().flatten().collect()
    }

    /// The name of the group that is chosen, and all that can be.
    pub(crate) fn groups(
        &self,
        this: &Entity<Self>,
        cx: &App,
    ) -> (SharedString, Rc<dyn Fn() -> Vec<Choice>>) {
        let groups = self.network(cx).map(Network::groups).unwrap_or_default();
        let groups = groups
            .iter()
            .map(|(id, group)| (Some(*id), group.name.clone().into()));
        let all = std::iter::once((None, SharedString::from("All groups")));
        let groups: Vec<(Option<Option<GroupId>>, SharedString)> = all.chain(groups).collect();
        let chosen = self.only_group;
        let name = groups.iter().find(|(only, _)| *only == chosen);
        let name = name.map_or_else(|| "All groups".into(), |(_, name)| name.clone());
        let this = this.clone();
        let choices = move || {
            let choices = groups.iter().map(|(only, name)| {
                let (this, only) = (this.clone(), *only);
                Choice::new(name.clone(), move |_, cx| {
                    this.update(cx, |this, cx| {
                        this.only_group = only;
                        cx.notify();
                    });
                })
                .chosen(only == chosen)
            });
            choices.collect()
        };
        (name, Rc::new(choices))
    }

    fn group_filter(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (name, choices) = self.groups(&cx.entity(), cx);
        let picture = icon(icons::ALL_GROUPS).size(px(17.));
        let button = select("group-filter", "Groups", Some(picture), name, cx);
        let menu = MenuButton::new(button, "Groups", Anchor::TopLeft, move |menu, _| {
            menu.least_width(WIDTH - px(16.))
                .scrolls()
                .choices(choices())
        });
        div().flex_none().pb(px(6.)).child(menu)
    }

    fn section(
        &self,
        stage: Stage,
        entries: &[&Entry],
        is_open: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let (picture, colour) = match stage {
            Stage::NeedsInput => (icons::NEEDS_INPUT, colours.warning),
            Stage::Failed => (icons::FAILED, colours.bad),
            Stage::ToReview => (icons::REVIEW, colours.warning),
            Stage::Working => (icons::WORKING, colours.accent),
            Stage::Settled => (icons::CHECK, colours.muted),
        };
        let name = match stage {
            Stage::Settled => format!("Settled ({})", entries.len()),
            _ => stage.name().to_owned(),
        };
        let content = |this: Div| {
            this.h_flex()
                .gap(px(9.))
                .map(|this| heading_text(this, cx))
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
                .aria_level(2)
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
        let is_touch = touch::is_on(cx);
        let is_shown = !is_touch && self.page == Page::Workspaces && chats.current() == Some(chat);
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
        let folder = entry.folder.clone().filter(|_| is_touch).map(|folder| {
            one_line(folder)
                .text_size(text(px(11.), cx))
                .line_height(px(18.))
                .text_color(colours.muted)
        });
        let place = (!is_touch && (entry.folder.is_some() || branch.is_some())).then(|| {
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
            .filter(|_| !is_touch)
            .zip(harness_name)
            .map(|(harness, name)| {
                let picture = agent_picture(harness.as_str());
                sign("harness", picture, px(15.), colours.muted, name).into_any_element()
            })
            .into_iter()
            .chain(machine.filter(|_| !is_touch).map(|(picture, name)| {
                let colour = machine_colour(&name);
                sign("machine", picture, px(15.), colour, name).into_any_element()
            }));
        list_entry(
            ElementId::Name(format!("workspace-{chat}").into()),
            label,
            is_shown,
            cx,
        )
        .gap(px(if is_touch { 14. } else { 8. }))
        .min_h(row(px(if is_touch { 60. } else { 45. }), cx))
        .pl(px(if is_touch { 8. } else { 20. }))
        .pr_2()
        .py(px(5.))
        .when(is_pending, |this| this.opacity(0.6))
        .child(symbol(
            self.group(entry.group, cx),
            px(if is_touch { 18. } else { 17. }),
            cx,
        ))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    one_line(entry.name.clone())
                        .line_height(relative(1.36))
                        .when(is_touch, |this| this.text_color(colours.text))
                        .when(is_shown, |this| this.font_medium()),
                )
                .children(place)
                .children(folder),
        )
        .child(
            div()
                .flex_none()
                .text_size(text(px(if is_touch { 11. } else { 12.5 }), cx))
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

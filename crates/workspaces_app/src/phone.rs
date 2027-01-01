//! The window on a phone: the list of workspaces, and to the right of it a workspace, its
//! parts, and what is opened from either. One of them fills the window.

use gpui_kit::{
    component::{StyledExt, WindowExt, button::Button, input::Input},
    prelude::FluentBuilder,
    *,
};
use ui_appearance::{Accent, CodeSize, Times, filled_button, palette};
use ui_chat::{
    chats::Chats,
    swipe::{Pages, Swipe, Way, pages, swiped},
    touch::{self, PRESSED, SLIDE, header, round_button, setting},
};
use workspaces_protocol::git::{Request, Side as Staging};

use crate::{
    controls::{quiet_button, text},
    git_panel::empty,
    icons::{self, icon},
    menu::{Menu, open_menu},
    widgets::{entry as item, one_line},
    window::{Main, Page, WorkspacesWindow},
};

const LIST: usize = 0;
const CHAT: usize = 1;
const PARTS: usize = 2;
/// Around what lists and boxes show.
pub(crate) const AROUND: Pixels = px(16.);
const NEW: Pixels = px(56.);
const BACK: &str = "Back to the workspaces";

pub(crate) struct Phone {
    pages: Pages,
    /// What was opened last, and the page it is.
    opened: Option<(Opened, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opened {
    /// A commit, or the walk through the changes.
    Main,
    Diff,
    File,
    Artefact,
}

impl Default for Phone {
    fn default() -> Self {
        Self {
            pages: Pages::new(LIST, LIST),
            opened: None,
        }
    }
}

impl WorkspacesWindow {
    pub(crate) fn on_phone(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let other = match self.page {
            Page::Workspaces => None,
            Page::Assistants => Some(self.all_assistants(cx)),
            Page::NewAssistant => Some(self.new_assistant(cx)),
            Page::Artefacts => Some(self.artefacts.clone().into_any_element()),
            Page::NeedsYou => Some(self.needs_you(window, cx)),
            Page::History => Some(self.history(window, cx)),
            Page::Appearance => Some(Self::appearance_page(cx)),
        };
        let shown = match other {
            Some(page) => within_edges("page", page, window).into_any_element(),
            None => self.pages(window, cx),
        };
        let raised = self.raised(window, cx);
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(colours.background)
            .text_color(colours.text)
            .text_size(ui_appearance::text(px(16.), cx))
            .line_height(relative(1.5))
            .child(self.hear_back(cx))
            .child(shown)
            .children(raised)
            .child(ShownSheet)
            .into_any_element()
    }

    /// The pages of the workspaces over one another.
    fn pages(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let last = self.last_page(cx);
        self.phone.pages.set_last(last);
        let shown = self.phone.pages.shown(window, cx);
        if self.phone.opened.is_some_and(|(_, at)| shown.front < at) {
            self.end_opened(cx);
        }

        let is_at_rest = shown.front == LIST && self.phone.pages.at() == LIST;
        if is_at_rest && self.chats.read(cx).current().is_some() {
            let chats = self.chats.clone();
            cx.defer(move |cx| chats.update(cx, Chats::write_new));
        }

        let front = self.one(shown.front, window, cx);
        let behind = shown.behind.map(|page| self.one(page, window, cx));
        let (asked, moved) = (cx.entity(), cx.entity());
        let finger = swiped(
            "pages",
            move |way, cx| asked.read(cx).leads(way, cx),
            move |swipe, window, cx| {
                moved.update(cx, |this, cx| this.swipe(swipe, window, cx));
            },
            window,
            cx,
        );
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(finger)
            .child(pages(shown, front, behind, palette(cx).background))
            .into_any_element()
    }

    fn one(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let opened = self.phone.opened.filter(|(_, at)| *at == page);
        let content = match (opened, page) {
            (Some((opened, _)), _) => self.opened_page(opened, cx),
            (None, LIST) => self.phone_list(cx).into_any_element(),
            (None, CHAT) => self.phone_chat(cx).into_any_element(),
            (None, _) => self.phone_parts(cx).into_any_element(),
        };
        within_edges(("page", page), content, window).into_any_element()
    }

    fn last_page(&self, cx: &App) -> usize {
        let at = self.phone.pages.at();
        match self.phone.opened {
            Some((_, opened)) if at >= opened => opened,
            _ if at == LIST => LIST,
            _ if self.has_parts(cx) => PARTS,
            _ => CHAT,
        }
    }

    fn has_parts(&self, cx: &App) -> bool {
        let open = self.chats.read(cx).current();
        open.is_some_and(|chat| self.side.read(cx).has(chat))
    }

    /// Whether the parts of the workspace fill the window.
    pub(crate) fn is_at_parts(&self) -> bool {
        let is_opened = self.phone.opened.is_some_and(|(_, at)| at == PARTS);
        self.phone.pages.at() == PARTS && !is_opened
    }

    /// Between its parts, the side panel hears the finger itself.
    fn leads(&self, way: Way, cx: &App) -> bool {
        let side = self.side.read(cx);
        let is_taken = side.leads(way, cx) || side.is_desktop_in_use(cx);
        let is_sides = self.is_at_parts() && is_taken;
        !is_sides && self.phone.pages.leads(way)
    }

    fn swipe(&mut self, swipe: Swipe, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.phone.pages.at();
        let width = window.viewport_size().width;
        self.phone.pages.swipe(swipe, width, cx);
        if self.phone.pages.at() != before {
            self.arrive(window, cx);
        }

        cx.notify();
    }

    fn arrive(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        self.tell_in_front(cx);
        cx.notify();
    }

    fn go_to(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.phone.pages.show(page, cx);
        self.arrive(window, cx);
    }

    /// Shows the list, or the open chat. Nothing slides if another page was in front.
    pub(crate) fn show_on_phone(&mut self, is_chat: bool, before: Page, cx: &App) {
        let page = if is_chat { CHAT } else { LIST };
        let at = self.phone.pages.at();
        if before == Page::Workspaces && (at == LIST || !is_chat) {
            self.phone.pages.show(page, cx);
        } else {
            self.phone.pages.jump(page);
        }
    }

    /// Shows something to the right of the page that it was opened from.
    pub(crate) fn open_on_phone(
        &mut self,
        opened: Opened,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self.phone.pages.at();
        let page = match self.phone.opened {
            Some((_, page)) if page == at => page,
            _ => at.max(CHAT) + 1,
        };
        self.phone.opened = Some((opened, page));
        self.go_to(page, window, cx);
    }

    fn end_opened(&mut self, cx: &mut Context<Self>) {
        let Some((opened, _)) = self.phone.opened.take() else {
            return;
        };

        match opened {
            Opened::Main => self.main = None,
            Opened::Artefact => {
                let side = self.side.clone();
                cx.defer(move |cx| side.update(cx, |side, cx| side.close_artefact(cx)));
            }
            Opened::Diff | Opened::File => {}
        }
    }

    /// The pages before the one that is open.
    pub(crate) fn go_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            window.close_dialog(cx);
        } else if touch::close_sheet(window, cx) || self.close_raised(window, cx) {
            window.blur(cx);
        } else {
            match self.page {
                Page::Workspaces => {
                    let before = self.phone.pages.at().saturating_sub(1);
                    self.go_to(before, window, cx);
                }
                Page::NewAssistant => self.show_page(Page::Assistants, cx),
                Page::Artefacts if self.artefacts.update(cx, |page, cx| page.go_back(cx)) => {}
                _ => self.show_page(Page::Workspaces, cx),
            }
        }

        cx.notify();
    }

    /// Hears Android's back gesture wherever it starts, also over a dialog.
    fn hear_back(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.entity();
        canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                window.on_mouse_event(move |back: &BackGestureEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }

                    let is_covered = is_covered(&this, window, cx);
                    if !is_covered && this.read(cx).phone.pages.at() == LIST {
                        return;
                    }

                    window.prevent_default();
                    cx.stop_propagation();
                    this.update(cx, |this, cx| {
                        let is_done = back.phase == BackGesturePhase::Committed;
                        if is_covered {
                            if is_done {
                                this.go_back(window, cx);
                            }

                            return;
                        }

                        this.phone.pages.back(back.phase, cx);
                        if is_done {
                            this.arrive(window, cx);
                        }

                        cx.notify();
                    });
                });
            },
        )
        .absolute()
        .size_0()
    }

    /// The menu of branches, while it is open.
    fn branch_menu(&self, cx: &App) -> Option<Entity<crate::branch_menu::BranchMenu>> {
        let chat = self.chats.read(cx).current()?;
        let git = self.side.read(cx).git(chat)?.read(cx);
        let menu = git.branch_menu.clone();
        menu.read(cx).is_open.then_some(menu)
    }

    fn close_raised(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.folder_menu.read(cx).is_open {
            self.folder_menu
                .update(cx, |menu, cx| menu.show(false, None, window, cx));
            return true;
        }

        let Some(menu) = self.branch_menu(cx) else {
            return false;
        };
        menu.update(cx, |menu, cx| menu.show(false, window, cx));
        true
    }

    /// The menus with a search of their own, which come from the bottom.
    fn raised(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (id, content) = if self.folder_menu.read(cx).is_open {
            let menu = self.folder_menu.clone().into_any_element();
            ("folder-sheet", menu)
        } else {
            let menu = self.branch_menu(cx)?;
            ("branch-sheet", menu.into_any_element())
        };
        let colours = *palette(cx);
        let edges = window.insets().effective();
        let close = cx.entity();
        let handle = div()
            .flex_none()
            .w(px(32.))
            .h(px(4.))
            .mx_auto()
            .mb_2()
            .rounded(px(2.))
            .bg(colours.muted);
        let sheet = div()
            .id(id)
            .occlude()
            .absolute()
            .left_0()
            .right_0()
            .v_flex()
            .pt_3()
            .pb(edges.bottom.max(px(16.)))
            .rounded_t(px(28.))
            .bg(colours.raised)
            .child(handle)
            .child(content)
            .with_animation(
                "slide",
                Animation::new(SLIDE).with_easing(ease_out_quint()),
                |this, shown| this.bottom(px(-120.) * (1. - shown)),
            );
        let layer = div()
            .absolute()
            .inset_0()
            .child(touch::scrim("raised-scrim", move |window, cx| {
                close.update(cx, |this, cx| {
                    this.close_raised(window, cx);
                    cx.notify();
                });
            }))
            .child(sheet);
        Some(layer.into_any_element())
    }

    fn back_button(label: &'static str, cx: &mut Context<Self>) -> Button {
        round_button("back", icons::LEFT, label)
            .on_click(cx.listener(|this, _, window, cx| this.go_back(window, cx)))
    }

    /// The top of a page that is not one of the workspaces.
    pub(crate) fn page_header(
        name: &'static str,
        after: Option<Button>,
        cx: &mut Context<Self>,
    ) -> Div {
        header(Some(Self::back_button("Back", cx)), name.into(), after, cx)
    }

    fn phone_list(&mut self, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let needed = self.needed(cx).len();
        let label = match needed {
            0 => "Needs you".to_owned(),
            _ => format!("Needs you, {needed}"),
        };
        let count = (needed > 0).then(|| {
            div()
                .absolute()
                .top(px(6.))
                .right(px(62.))
                .min_w(px(18.))
                .px(px(5.))
                .rounded(px(9.))
                .bg(colours.warning)
                .text_color(colours.background)
                .text_center()
                .text_size(px(11.5))
                .line_height(px(18.))
                .font_bold()
                .child(needed.to_string())
        });
        let bell = round_button("needs-you", icons::BELL, label)
            .on_click(cx.listener(|this, _, _, cx| this.show_page(Page::NeedsYou, cx)));
        let more = round_button("more", icons::MORE_UPRIGHT, "More")
            .on_click(cx.listener(|this, _, window, cx| this.open_more(window, cx)));
        let new = filled_button(
            "new-workspace",
            colours.accent,
            colours.accent_hover,
            colours.on_accent,
            cx,
        )
        .size(NEW)
        .rounded(px(16.))
        .child(icon(icons::ADD).size(px(24.)))
        .accessibility_label("New workspace")
        .on_click(cx.listener(|this, _, window, cx| {
            this.write_new(window, cx);
            this.view
                .update(cx, |view, cx| view.start_typing(window, cx));
        }));
        let wanted = self.search.read(cx).value().trim().to_lowercase();
        let sections = self.sections(&wanted, cx);
        let is_loaded = self.chats.read(cx).list().is_some();
        let nothing = (sections.is_empty() && !wanted.is_empty() && is_loaded)
            .then(|| empty("No workspace has this in its title, folder or branch", cx));
        div()
            .relative()
            .v_flex()
            .size_full()
            .child(header(None, "Workspaces".into(), [bell, more], cx))
            .child(self.search_pill(cx))
            .child(
                div()
                    .id("workspace-rows")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .pb(NEW + AROUND * 2.)
                    .when(wanted.is_empty(), |this| {
                        this.child(self.assistant_section(cx))
                    })
                    .children(sections)
                    .children(nothing),
            )
            .children(count)
            .child(div().absolute().right(AROUND).bottom(AROUND).child(new))
    }

    fn search_pill(&self, cx: &App) -> Div {
        let colours = *palette(cx);
        div()
            .h_flex()
            .flex_none()
            .h(PRESSED)
            .mx(AROUND)
            .mb_2()
            .pl(AROUND)
            .rounded(px(24.))
            .bg(colours.raised)
            .child(
                icon(icons::SEARCH)
                    .size(px(20.))
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.search)
                        .appearance(false)
                        .aria_label("Search titles, folders and branches"),
                ),
            )
    }

    fn open_more(&self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        let menu = move |menu: Menu, cx: &App| {
            let go = |page: Page| {
                let this = this.clone();
                move |_: &mut Window, cx: &mut App| {
                    this.update(cx, |this, cx| this.show_page(page, cx));
                }
            };
            let (group, choices) = this.read(cx).groups(&this, cx);
            let choose = move |window: &mut Window, cx: &mut App| {
                let choices = choices.clone();
                let draw = move |menu: Menu, _: &App| menu.choices(choices());
                open_menu("Groups", draw, window, cx);
            };
            menu.choice(item("Group", icons::ALL_GROUPS, choose).detail(group))
                .choice(item("Artefacts", icons::ARTEFACTS, go(Page::Artefacts)))
                .choice(item("History", icons::HISTORY, go(Page::History)))
                .choice(item("Appearance", icons::APPEARANCE, go(Page::Appearance)))
        };
        open_menu("More", menu, window, cx);
    }

    fn phone_chat(&mut self, cx: &mut Context<Self>) -> Div {
        let open = self.chats.read(cx).current();
        let records = self.servers.read(cx).records();
        let assistant = open.and_then(|chat| records.assistant_of(chat));
        let known = assistant.and_then(|id| {
            let (group, known) = records.assistant(id)?;
            Some((id, group, known.clone()))
        });
        let entry = open.and_then(|chat| self.entry(chat, cx));
        let (name, more) = match (known, entry) {
            (Some((id, group, known)), _) => {
                let label = format!("More for {}", known.name);
                let menu = self.assistant_menu(id, group, known.clone(), cx);
                (known.name, Some(more_button(label, menu)))
            }
            (None, Some(entry)) => {
                let menu = self.workspace_menu(&entry, cx);
                let label = "More for this workspace".to_owned();
                (entry.name, Some(more_button(label, menu)))
            }
            (None, None) => ("New workspace".to_owned(), None),
        };
        let parts = self.has_parts(cx).then(|| {
            round_button("show-panel", icons::SIDE_PANEL, "Show side panel")
                .on_click(cx.listener(|this, _, window, cx| this.go_to(PARTS, window, cx)))
        });
        let after = parts.into_iter().chain(more);
        div()
            .v_flex()
            .size_full()
            .child(header(
                Some(Self::back_button(BACK, cx)),
                name.into(),
                after,
                cx,
            ))
            .child(div().flex_1().min_h_0().child(self.view.clone()))
    }

    fn phone_parts(&self, cx: &mut Context<Self>) -> Div {
        let open = self.chats.read(cx).current();
        let records = self.servers.read(cx).records();
        let assistant = open.and_then(|chat| records.assistant(records.assistant_of(chat)?));
        let name = match assistant {
            Some((_, known)) => Some(known.name.clone()),
            None => open.and_then(|chat| Some(self.entry(chat, cx)?.name)),
        };
        let back = Self::back_button("Back to the chat", cx);
        div()
            .v_flex()
            .size_full()
            .child(header(
                Some(back),
                name.unwrap_or_default().into(),
                None,
                cx,
            ))
            .child(div().flex_1().min_h_0().child(self.side.clone()))
    }

    fn opened_page(&mut self, opened: Opened, cx: &mut Context<Self>) -> AnyElement {
        let back = Self::back_button("Back", cx);
        let chat = self.chats.read(cx).current();
        match opened {
            Opened::Main => match &self.main {
                Some(Main::Changes(page)) => page.clone().into_any_element(),
                Some(Main::Walkthrough(page)) => page.clone().into_any_element(),
                Some(Main::Desktop { .. }) | None => div().into_any_element(),
            },
            Opened::Diff => {
                let git = chat.and_then(|chat| self.side.read(cx).git(chat).cloned());
                git.map_or_else(
                    || div().into_any_element(),
                    |git| diff_page(&git, back, cx).into_any_element(),
                )
            }
            Opened::File => self
                .side
                .update(cx, |side, cx| side.file_page(back, cx))
                .into_any_element(),
            Opened::Artefact => self
                .side
                .update(cx, |side, cx| side.artefact_page(back, cx))
                .into_any_element(),
        }
    }

    /// What the phone does not decide by itself.
    fn appearance_page(cx: &mut Context<Self>) -> AnyElement {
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
        touch::page("Appearance", Self::back_button("Back", cx), rows, cx).into_any_element()
    }
}

/// What a menu has is read only once the window has been drawn, because it may ask the window.
#[derive(IntoElement)]
struct ShownSheet;

impl RenderOnce for ShownSheet {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let sheet = touch::sheet(window, cx);
        sheet.map_or_else(div, |sheet| div().absolute().inset_0().child(sheet))
    }
}

/// Whether something else is over the pages of the workspaces.
fn is_covered(this: &Entity<WorkspacesWindow>, window: &mut Window, cx: &mut App) -> bool {
    if window.has_active_dialog(cx) || touch::has_sheet(cx) {
        return true;
    }

    let this = this.read(cx);
    this.page != Page::Workspaces
        || this.folder_menu.read(cx).is_open
        || this.branch_menu(cx).is_some()
}

fn within_edges(
    id: impl Into<ElementId>,
    content: impl IntoElement,
    window: &Window,
) -> Stateful<Div> {
    let edges = window.insets().effective();
    div()
        .id(id)
        .role(Role::Main)
        .size_full()
        .pt(edges.top)
        .pb(edges.bottom)
        .pl(edges.left)
        .pr(edges.right)
        .child(content)
}

fn more_button(label: String, menu: impl Fn(Menu, &App) -> Menu + 'static) -> Button {
    let menu = std::rc::Rc::new(menu);
    round_button("more", icons::MORE_UPRIGHT, label.clone()).on_click(move |_, window, cx| {
        let menu = menu.clone();
        open_menu(label.clone(), move |shown, cx| menu(shown, cx), window, cx);
    })
}

/// The top of a page that shows one file, with its path.
pub(crate) fn file_header(back: Button, path: String, after: Option<Button>, cx: &App) -> Div {
    let label: SharedString = path.clone().into();
    div()
        .h_flex()
        .flex_none()
        .min_h(px(56.))
        .pl_1()
        .pr(px(12.))
        .gap_1()
        .child(back)
        .child(
            div()
                .id("title")
                .test_support()
                .role(Role::Heading)
                .aria_level(1)
                .aria_label(label)
                .flex_1()
                .min_w_0()
                .text_size(text(px(14.), cx))
                .font_semibold()
                .child(one_line(path)),
        )
        .children(after)
}

fn diff_page(
    git: &Entity<crate::git::Git>,
    back: Button,
    cx: &mut Context<WorkspacesWindow>,
) -> Div {
    git.update(cx, |git, cx| {
        let Some(shown) = &git.shown else {
            let nothing = empty("No changes since the last commit", cx);
            let head = file_header(back, "Changes".to_owned(), None, cx);
            return div().v_flex().size_full().child(head).child(nothing);
        };

        let (path, side) = (shown.path.clone(), shown.side);
        let name = match side {
            Staging::Staged => "Unstage",
            Staging::Unstaged => "Stage",
        };
        let paths = vec![path.clone()];
        let stage = quiet_button("stage-file", name, cx)
            .accessibility_label(format!("{name} {path}"))
            .on_click(cx.listener(move |git, _, window, cx| {
                let paths = paths.clone();
                let request = match side {
                    Staging::Staged => Request::Unstage { paths },
                    Staging::Unstaged => Request::Stage { paths },
                };
                git.change(request, window, cx);
            }));
        div()
            .v_flex()
            .size_full()
            .child(file_header(back, path, Some(stage), cx))
            .child(git.code(|_, _| None, cx))
    })
}

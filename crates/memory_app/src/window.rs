//! The window: the subjects, the page beside them, and the open memory.

use std::{
    collections::HashSet,
    ffi::OsStr,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    rc::Rc,
    thread,
    time::Duration,
};

use gpui_kit::{
    base::ObservedElement,
    component::{
        ActiveTheme, Icon, Sizable, StyledExt, TitleBar, WindowExt,
        button::Button,
        input::{InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        notification::Notification,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use jiff::{ZonedDateTime, civil::Date};
use memory_protocol::{
    draft::same,
    memory::{MemoryId, Place},
    message::{Request, Store},
};
use runtime_client::Remedy;
use runtime_protocol::id::{ChatId, Timestamp};
use ui_appearance::{
    Sizes, icon_button, list_entry, main_button, palette, quiet_button, row, text,
};

use crate::{
    form::MemoryForm,
    icons::{self, icon},
    import::{ImportForm, ReadMycelium},
    memories::{Link, Memories, Refused},
    widgets::{banner, list_heading, title},
    words::Names,
};

actions!(memory_app, [NewMemory, Search, ClosePanel]);

/// The controls of gpui-component take their sizes from `text`: their own text is
/// 7/8 of it.
pub const SIZES: Sizes = Sizes {
    text: px(16.),
    code: px(12.5),
};
const CONTEXT: &str = "Memories";
const TEXT: Pixels = px(14.);
const LIST_WIDTH: Pixels = px(270.);
pub(crate) const PANEL_WIDTH: Pixels = px(340.);
const NARROW: Pixels = px(640.);
const ONE_PAGE: Pixels = px(940.);
const MINUTE: Duration = Duration::from_secs(60);

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-n", NewMemory, None),
        KeyBinding::new("ctrl-f", Search, None),
        KeyBinding::new("escape", ClosePanel, Some(CONTEXT)),
    ]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Subject(Place, String),
    Search,
    ToCheck,
    Access,
    Forgotten,
}

/// What this app turns to: the apps that it opens, and Mycelium.
#[derive(Clone)]
pub struct Programs {
    pub chats: PathBuf,
    pub settings: PathBuf,
    pub read_mycelium: ReadMycelium,
}

pub struct MemoriesWindow {
    pub(crate) memories: Entity<Memories>,
    /// `None` until something was chosen: then it is the first subject.
    page: Option<Page>,
    pub(crate) selected: Option<MemoryId>,
    /// Opens once it has arrived.
    wanted: Option<MemoryId>,
    /// Whether the open memory shows how it changed.
    pub(crate) shows_history: bool,
    pub(crate) query: Entity<InputState>,
    /// The subjects that are listed by age.
    pub(crate) by_age: HashSet<(Place, String)>,
    /// Whether the list is in front of the page, when only one fits. `None` until
    /// the person chose: then it is, if it has a subject.
    list_in_front: Option<bool>,
    focus: FocusHandle,
    programs: Programs,
    now: Rc<dyn Fn() -> ZonedDateTime>,
    /// The day on which the points in time were last shown.
    today: Date,
}

impl MemoriesWindow {
    /// `now` is the clock and the time zone.
    pub fn new(
        memories: Entity<Memories>,
        programs: Programs,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_in(&memories, window, |this, _, window, cx| {
            let wanted = this.wanted;
            if let Some(memory) = wanted.filter(|id| this.memories.read(cx).memory(*id).is_some()) {
                this.wanted = None;
                this.open_in_subject(memory, window, cx);
            }

            cx.notify();
        })
        .detach();
        cx.subscribe_in(
            &memories,
            window,
            |this, _, refused: &Refused, window, cx| {
                this.show_refusal(refused.clone(), window, cx);
            },
        )
        .detach();
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search memories"));
        cx.subscribe(&query, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();

        let today = now().date();
        let clock = now.clone();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(MINUTE).await;
                let today = clock().date();
                let updated = this.update(cx, |this, cx| {
                    let apps = &this.memories.read(cx).everything().apps;
                    let is_asked = apps.values().any(|app| app.allowed.is_none());
                    if this.today != today || is_asked {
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

        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            memories,
            page: None,
            selected: None,
            wanted: None,
            shows_history: false,
            query,
            by_age: HashSet::new(),
            list_in_front: None,
            focus,
            programs,
            now,
            today,
        }
    }

    pub fn now(&self) -> ZonedDateTime {
        (self.now)()
    }

    /// As [`Self::now`], as the memories keep it.
    pub(crate) fn time(&self) -> Timestamp {
        let at = self.now().timestamp().as_millisecond();
        Timestamp(u64::try_from(at).unwrap_or_default())
    }

    /// The page that is shown. A subject that is gone, or that has another name
    /// now, gives way to one that is there. `None` if there is no subject.
    pub fn page(&self, cx: &App) -> Option<Page> {
        let memories = self.memories.read(cx);
        let chosen = match &self.page {
            Some(Page::Subject(place, name)) => {
                let subjects = memories.subjects(*place).into_iter();
                let known: Vec<&str> = subjects.map(|(known, _)| known).collect();
                let exact = known.iter().find(|known| **known == name);
                let known = exact.or_else(|| known.iter().find(|known| same(known, name)));
                known.map(|known| Page::Subject(*place, (*known).to_owned()))
            }
            other => other.clone(),
        };
        chosen.or_else(|| {
            let mut places = self.places(cx).into_iter();
            places.find_map(|place| {
                let (name, _) = *memories.subjects(place).first()?;
                Some(Page::Subject(place, name.to_owned()))
            })
        })
    }

    /// Every group, and each group by name.
    pub(crate) fn places(&self, cx: &App) -> Vec<Place> {
        let groups = self.memories.read(cx).groups();
        let groups = groups.map(|(id, _)| Place::Group(*id));
        [Place::EveryGroup].into_iter().chain(groups).collect()
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Search {
            self.query.update(cx, |query, cx| query.focus(window, cx));
        } else {
            self.focus.focus(window, cx);
        }

        self.page = Some(page);
        self.selected = None;
        self.list_in_front = Some(false);
        cx.notify();
    }

    /// Opens a memory beside the page that is shown.
    pub fn open(&mut self, memory: MemoryId, window: &mut Window, cx: &mut Context<Self>) {
        if window.viewport_size().width < ONE_PAGE {
            self.focus.focus(window, cx);
        }

        self.selected = Some(memory);
        self.shows_history = false;
        self.list_in_front = Some(false);
        cx.notify();
    }

    /// Opens a memory on the page of its subject.
    pub fn open_in_subject(
        &mut self,
        memory: MemoryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let known = self.memories.read(cx).memory(memory);
        if let Some(known) = known {
            let filed = &known.filed;
            self.page = Some(Page::Subject(filed.place, filed.subject.clone()));
        }

        self.open(memory, window, cx);
    }

    /// Opens a memory that the app was started for.
    pub fn open_once_known(&mut self, memory: MemoryId) {
        self.wanted = Some(memory);
    }

    pub fn close_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub fn ask(&self, request: Request, cx: &mut App) {
        self.memories
            .update(cx, |memories, cx| memories.ask(request, cx));
    }

    pub fn new_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) && self.can_save(cx) {
            MemoryForm::open(self, None, None, window, cx);
        }
    }

    fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            let read = self.programs.read_mycelium.clone();
            ImportForm::open(self, read, window, cx);
        }
    }

    fn can_save(&self, cx: &App) -> bool {
        let store = self.memories.read(cx).store();
        store.is_some_and(|store| store != Store::NoNetwork)
    }

    pub fn open_chat(&self, chat: ChatId, window: &mut Window, cx: &mut App) {
        let chat = chat.to_string();
        let arguments = [OsStr::new("--chat"), OsStr::new(&chat)];
        start(&self.programs.chats, &arguments, window, cx);
    }

    fn show_refusal(&self, refused: Refused, window: &mut Window, cx: &mut Context<Self>) {
        let title = match &refused.again {
            Request::Add { .. } | Request::Edit { .. } => "The memory was not saved",
            Request::Import { .. } => "The memories were not imported",
            Request::Forget { ids } if ids.len() > 1 => "Not all memories were forgotten",
            Request::Forget { .. } => "The memory was not forgotten",
            Request::BringBack { .. } => "The memory was not brought back",
            Request::RenameSubject { .. } => "The subject was not changed",
            Request::Answer { .. } => "The answer was not saved",
            Request::SetAccess { .. } => "Access was not changed",
            Request::AnswerApp {
                is_allowed: true, ..
            } => "The app was not allowed",
            Request::AnswerApp {
                is_allowed: false, ..
            } => "The app was not denied",
            Request::DisconnectApp { .. } => "The app was not disconnected",
        };
        let again = refused.again;
        let questions = &self.memories.read(cx).everything().questions;
        let is_settled =
            matches!(&again, Request::Answer { question, .. } if !questions.contains_key(question));
        let view = cx.entity();
        let notification = Notification::error(refused.message).title(title).border_0();
        let notification = match is_settled {
            true => notification,
            false => notification.action(move |_, _, cx| {
                let (view, again) = (view.clone(), again.clone());
                Button::new("try-again")
                    .label("Try again")
                    .on_click(cx.listener(move |notification, _, window, cx| {
                        view.update(cx, |view, cx| view.try_again(again.clone(), window, cx));
                        notification.dismiss(window, cx);
                    }))
            }),
        };
        window.push_notification(notification, cx);
    }

    /// An edit of what somebody else has changed since opens with what was typed.
    fn try_again(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        let is_refused = self.memories.read(cx).problem(&request).is_some();
        match request {
            Request::Edit { id, after, .. }
                if is_refused && self.memories.read(cx).memory(id).is_some() =>
            {
                if !window.has_active_dialog(cx) {
                    MemoryForm::open(self, Some(id), Some(after), window, cx);
                }
            }
            request => self.ask(request, cx),
        }
    }

    fn list(
        &self,
        alone: bool,
        page: Option<&Page>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let memories = self.memories.read(cx);
        let mut subjects = Vec::new();
        for place in self.places(cx) {
            let known = memories.subjects(place);
            if known.is_empty() {
                continue;
            }

            let name = memories.place(place).to_owned();
            subjects.push(
                list_heading(name, cx)
                    .px(px(8.))
                    .pt(px(14.))
                    .pb(px(6.))
                    .into_any_element(),
            );
            for (name, count) in known {
                let (picture, colour) = icons::of_subject(place, name, colours.dark);
                let target = Page::Subject(place, name.to_owned());
                let is_shown = page == Some(&target);
                let id = match place {
                    Place::EveryGroup => format!("every-group-{name}"),
                    Place::Group(group) => format!("{group}-{name}"),
                };
                let id = ElementId::Name(id.into());
                let picture = icon(picture).when_some(colour, Styled::text_color);
                let entry = self.list_entry(id, name, picture, Some(count), is_shown, cx);
                subjects.push(self.leads_to(entry, target, cx));
            }
        }

        let to_check = memories.questions().len() + memories.waiting_apps(self.time()).len();
        let foot = [
            (Page::ToCheck, "To check", icons::CHECK, Some(to_check)),
            (Page::Access, "Access", icons::KEY, None),
            (Page::Forgotten, "Forgotten", icons::BIN, None),
        ];
        let foot = foot.map(|(target, name, picture, count)| {
            let is_shown = page == Some(&target);
            let count = count.filter(|count| *count > 0);
            let entry = self.list_entry(name.into(), name, icon(picture), count, is_shown, cx);
            self.leads_to(entry, target, cx)
        });
        let search = self.list_entry(
            "search".into(),
            "Search",
            icon(icons::SEARCH),
            None,
            page == Some(&Page::Search),
            cx,
        );
        let search = self.leads_to(search, Page::Search, cx);
        let brand = TitleBar::new()
            .window_controls(alone)
            .h(px(54.))
            .pl(px(16.))
            .pr(px(8.))
            .border_b_0()
            .bg(colours.side)
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(9.))
                    .child(
                        icon(icons::MEMORIES)
                            .size(px(20.))
                            .text_color(colours.accent),
                    )
                    .child(title("Memories", px(15.), cx))
                    .when(self.can_save(cx), |this| {
                        this.child(self.new_menu(alone, cx))
                    }),
            );
        div()
            .id("list")
            .role(Role::Navigation)
            .aria_label("Memories")
            .v_flex()
            .h_full()
            .bg(colours.side)
            .map(|this| match alone {
                true => this.w_full(),
                false => this.w(LIST_WIDTH).flex_none(),
            })
            .child(brand)
            .child(div().px_2().child(search))
            .child(
                div()
                    .id("subjects")
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .children(subjects),
            )
            .child(div().v_flex().flex_none().p_2().children(foot))
    }

    fn list_entry(
        &self,
        id: ElementId,
        name: &str,
        picture: Icon,
        count: Option<usize>,
        is_shown: bool,
        cx: &App,
    ) -> ObservedElement<Stateful<Div>> {
        let label = count.map_or_else(|| name.to_owned(), |count| format!("{name}, {count}"));
        list_entry(id, label, is_shown, cx)
            .h_flex()
            .flex_none()
            .h(row(px(32.), cx))
            .px(px(8.))
            .gap(px(9.))
            .child(picture.size(px(17.)).flex_none())
            .child(div().flex_1().min_w_0().truncate().child(name.to_owned()))
            .children(count.map(|count| {
                div()
                    .flex_none()
                    .text_size(text(px(12.5), cx))
                    .text_color(palette(cx).muted)
                    .child(count.to_string())
            }))
    }

    fn leads_to(
        &self,
        entry: ObservedElement<Stateful<Div>>,
        page: Page,
        cx: &Context<Self>,
    ) -> AnyElement {
        entry
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(page.clone(), window, cx);
            }))
            .into_any_element()
    }

    /// The bar over a page, with its picture and what can be done with it.
    pub(crate) fn page_bar(
        &self,
        name: &str,
        picture: Option<Icon>,
        actions: Option<AnyElement>,
        layout: Layout,
        cx: &Context<Self>,
    ) -> TitleBar {
        let bar = div()
            .h_flex()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .gap_2()
            .when(layout.is_narrow, |this| this.child(self.back_to_list(cx)))
            .children(picture.map(|picture| picture.size(px(19.)).flex_none()))
            .child(title(name.to_owned(), px(16.), cx))
            .children(actions);
        TitleBar::new()
            .window_controls(!layout.has_panel)
            .h(px(54.))
            .pl(if layout.is_narrow { px(12.) } else { px(24.) })
            .pr(px(8.))
            .border_b_0()
            .bg(palette(cx).background)
            .child(div().relative().flex_1().h_full().child(bar))
    }

    fn back_to_list(&self, cx: &Context<Self>) -> Button {
        icon_button("show-list", icons::BACK, "Back to all memories", cx).on_click(cx.listener(
            |this, _, _, cx| {
                this.list_in_front = Some(true);
                this.selected = None;
                cx.notify();
            },
        ))
    }

    fn page_content(&self, layout: Layout, window: &Window, cx: &Context<Self>) -> AnyElement {
        match self.memories.read(cx).store() {
            None => return self.reading(layout, cx),
            Some(Store::NoNetwork) => return self.no_network(layout, cx),
            Some(Store::InReach | Store::OutOfReach) => {}
        }

        match self.page(cx) {
            None => self.empty(layout, cx),
            Some(Page::Subject(place, name)) => self.subject(place, &name, layout, cx),
            Some(Page::Search) => self.search(layout, window, cx),
            Some(Page::ToCheck) => self.to_check(layout, cx),
            Some(Page::Access) => self.access(layout, cx),
            Some(Page::Forgotten) => self.forgotten(layout, cx),
        }
    }

    fn reading(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let is_lost = matches!(self.memories.read(cx).link(), Link::Lost(_));
        let spinner = div()
            .id("reading")
            .test_support()
            .role(Role::Status)
            .aria_label("Reading memories")
            .child(Spinner::new().small());
        self.centred(layout, cx)
            .when(!is_lost, |this| this.child(spinner))
            .into_any_element()
    }

    fn new_menu(&self, alone: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let view = cx.entity();
        let can_import = self.memories.read(cx).allowed_apps().is_empty();
        let anchor = if alone {
            Anchor::TopRight
        } else {
            Anchor::TopLeft
        };
        icon_button("new", icons::ADD, "New", cx).dropdown_menu_with_anchor(
            anchor,
            move |menu, _, _| {
                let act = |act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let view = view.clone();
                    move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                        view.update(cx, |this, cx| act(this, window, cx));
                    }
                };
                let new = PopupMenuItem::new("New memory")
                    .icon(icon(icons::ADD))
                    .on_click(act(Self::new_memory));
                let import = PopupMenuItem::new("Import from Mycelium")
                    .icon(icon(icons::IMPORT))
                    .on_click(act(Self::import));
                let menu = menu.min_w(px(220.)).item(new);
                match can_import {
                    true => menu.item(import),
                    false => menu,
                }
            },
        )
    }

    fn no_network(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let settings = main_button("open-settings", "Open Runtime settings", cx);
        self.message(
            "Memories need a network",
            "Create a network or join one, also if this is your only computer.",
            layout,
            cx,
        )
        .child(settings.on_click(cx.listener(|this, _, window, cx| {
            start(
                &this.programs.settings,
                &[OsStr::new("network")],
                window,
                cx,
            );
        })))
        .into_any_element()
    }

    fn empty(&self, layout: Layout, cx: &Context<Self>) -> AnyElement {
        let can_import = self.memories.read(cx).allowed_apps().is_empty();
        let import = can_import.then(|| {
            main_button("import", "Import from Mycelium", cx)
                .on_click(cx.listener(|this, _, window, cx| this.import(window, cx)))
        });
        let new = match can_import {
            true => quiet_button("first-memory", "New memory", cx),
            false => main_button("first-memory", "New memory", cx),
        };
        let new = new.on_click(cx.listener(|this, _, window, cx| this.new_memory(window, cx)));
        self.message(
            "Nothing remembered yet",
            "Agents save what they learn here while they work.",
            layout,
            cx,
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .children(import)
                .child(new),
        )
        .into_any_element()
    }

    fn message(
        &self,
        name: &'static str,
        more: &'static str,
        layout: Layout,
        cx: &Context<Self>,
    ) -> Div {
        let colours = *palette(cx);
        self.centred(layout, cx)
            .child(
                icon(icons::MEMORIES)
                    .size(px(34.))
                    .text_color(colours.accent),
            )
            .child(
                div()
                    .id("message")
                    .test_support()
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label(name)
                    .text_size(text(px(20.), cx))
                    .font_semibold()
                    .child(name),
            )
            .child(div().max_w(px(400.)).text_color(colours.soft).child(more))
    }

    /// A page without a name, under a bar that moves the window.
    fn centred(&self, layout: Layout, cx: &Context<Self>) -> Div {
        let bar = TitleBar::new()
            .h(px(54.))
            .pl(px(12.))
            .border_b_0()
            .bg(palette(cx).background)
            .when(layout.is_narrow, |this| this.child(self.back_to_list(cx)));
        div()
            .relative()
            .v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_center()
            .gap(px(14.))
            .px(px(24.))
            .child(div().absolute().top_0().left_0().w_full().child(bar))
    }

    /// What is wrong with all that is shown.
    fn trouble(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let memories = self.memories.read(cx);
        let lost = match memories.link() {
            Link::Lost(lost) => Some(lost),
            Link::Connecting => None,
            Link::Connected => memories.other_server(),
        };
        if let Some(lost) = lost {
            let remedy = lost.remedy.map(|remedy| {
                let label = match remedy {
                    Remedy::Start => "Start Runtime",
                    Remedy::Restart => "Restart Runtime",
                };
                quiet_button("bring-back-runtime", label, cx).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.memories.update(cx, |memories, cx| {
                            memories.bring_back_runtime(remedy, cx);
                        });
                    },
                ))
            });
            let lost = banner("lost", lost.reason.clone(), remedy, cx);
            return Some(lost.into_any_element());
        }

        let reason = match (memories.unreachable(), memories.store()) {
            (Some(reason), _) => reason.to_owned(),
            (None, Some(Store::OutOfReach)) => {
                "Nothing can be saved until the network can be reached again. What you see may be old"
                    .to_owned()
            }
            _ => return None,
        };
        Some(banner("unreachable", reason, None, cx).into_any_element())
    }
}

/// What fits in the window.
#[derive(Clone, Copy)]
pub(crate) struct Layout {
    /// Only the list or the page.
    pub is_narrow: bool,
    /// The open memory is beside the page.
    pub has_panel: bool,
    /// Of the page.
    pub width: Pixels,
}

impl Render for MemoriesWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let width = window.viewport_size().width;
        let is_narrow = width < NARROW;
        let page = self.page(cx);
        let list_only = is_narrow && self.list_in_front.unwrap_or(page.is_some());
        let selected = self.selected;
        let open = selected.filter(|id| self.memories.read(cx).memory(*id).is_some());
        let covers_page = open.is_some() && width < ONE_PAGE;
        let has_panel = open.is_some() && !covers_page;
        let list = if is_narrow { px(0.) } else { LIST_WIDTH };
        let panel = if has_panel { PANEL_WIDTH } else { px(0.) };
        let layout = Layout {
            is_narrow,
            has_panel,
            width: width - list - panel,
        };

        let trouble = self.trouble(cx);
        let content = (!list_only && !covers_page).then(|| self.page_content(layout, window, cx));
        let content = content.map(|content| div().flex_1().min_h_0().child(content));
        let main = content.map(|content| {
            div()
                .id("page")
                .role(Role::Main)
                .v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(content)
        });
        let panel = open
            .filter(|_| !list_only)
            .map(|id| self.panel(id, covers_page, cx));
        let columns = div()
            .flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(!is_narrow || list_only, |this| {
                this.child(self.list(list_only, page.as_ref(), cx))
            })
            .children(main)
            .children(panel);
        div()
            .id("window")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_size(text(TEXT, cx))
            .line_height(relative(1.5))
            .on_action(cx.listener(|this, _: &NewMemory, window, cx| {
                this.new_memory(window, cx);
            }))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.show(Page::Search, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClosePanel, window, cx| {
                this.close_panel(window, cx);
            }))
            .child(columns)
            .children(trouble)
    }
}

/// Starts another app, and says so if that fails.
fn start(program: &Path, arguments: &[&OsStr], window: &mut Window, cx: &mut App) {
    let started = Command::new(program)
        .args(arguments)
        .stdin(Stdio::null())
        .process_group(0)
        .spawn();
    match started {
        Ok(mut app) => drop(thread::spawn(move || app.wait())),
        Err(error) => {
            let message = format!("{} could not start: {error}", program.display());
            let notification = Notification::error(message)
                .title("The other app did not open")
                .border_0()
                .autohide(false);
            window.push_notification(notification, cx);
        }
    }
}

//! Finds the folder or repository that a new workspace works in.

use std::{collections::HashSet, time::Duration};

use gpui_kit::{
    base::ObservedElement,
    component::{
        StyledExt,
        input::{Input, InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_client::Answer;
use runtime_protocol::{
    client::RequestError,
    command::{Command, ErrorReason, Reply as RuntimeReply},
    git::{FoundRepository, Reply as GitReply, RepositorySearch, Request as GitRequest},
    id::{GitToolId, GroupId},
};
use ui_appearance::palette;
use ui_chat::{
    chats::{Chats, Membership},
    repository, touch,
};

use crate::{
    controls::{list_entry, quiet_button, row, text},
    icons::{self, icon},
    listing::known_folders,
    place::{self, NO_FOLDER, Place, WorksIn},
    servers::Servers,
    widgets::{folder_name, heading, note, one_line},
};

/// How long typing waits before the servers are asked again.
const PAUSE: Duration = Duration::from_millis(200);
const LIST_HEIGHT: Pixels = px(420.);
/// The first and the second bar of each row of the skeleton.
const SKELETON: [(Pixels, Pixels); 3] = [
    (px(52.), px(108.)),
    (px(88.), px(108.)),
    (px(56.), px(122.)),
];

/// The Git servers that chats of the group may clone from, by address, and what people
/// call each.
pub(crate) fn git_tools(
    chats: &Entity<Chats>,
    group: Option<GroupId>,
    cx: &App,
) -> Vec<(GitToolId, String)> {
    let network = match chats.read(cx).network() {
        Membership::In(network) => network,
        Membership::Unknown | Membership::Alone => return Vec::new(),
    };
    let mut names = network.git_tool_names();
    let tools = network.git_tools_of(group).into_iter();
    tools
        .filter_map(|(id, _)| Some((id, names.remove(&id)?)))
        .collect()
}

/// A Git server was asked, and the person has to sign in to it.
pub struct OpenGitTool(pub GitToolId);

pub struct FolderMenu {
    place: Entity<Place>,
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    search: Entity<InputState>,
    pub(crate) is_open: bool,
    group: Option<GroupId>,
    /// What each server of the group answered, in the order of the group's servers.
    tools: Vec<Server>,
    /// How many questions were asked. An answer to an older one is dropped.
    asked: u64,
    highlighted: Option<usize>,
    /// The rows that the arrow keys reach, in the order they are drawn.
    rows: Vec<Row>,
    scroller: ScrollHandle,
    scrolled_to: Option<usize>,
    typing: Option<Task<()>>,
}

struct Server {
    tool: GitToolId,
    name: String,
    found: Vec<FoundRepository>,
    state: State,
    /// The number of the question that was asked last.
    asked: u64,
    /// The search that `found` answers.
    answered: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Asking,
    Answered,
    Failed(Failure),
}

/// Why a server did not show its repositories.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    SignInNeeded,
    Unavailable,
    /// The group may not clone from it, so it is left out.
    NotAllowed,
    Other,
}

impl Failure {
    fn of(reason: ErrorReason) -> Self {
        match reason {
            ErrorReason::SignInNeeded => Self::SignInNeeded,
            ErrorReason::Unavailable => Self::Unavailable,
            ErrorReason::NotAllowed => Self::NotAllowed,
            _ => Self::Other,
        }
    }
}

/// A row of the list that the person can pick.
#[derive(Clone, PartialEq, Eq)]
enum Row {
    OwnFolder,
    Folder { path: String, shown: String },
    Repository(FoundRepository),
}

/// What the menu draws below its search.
#[derive(Default)]
struct List {
    children: Vec<AnyElement>,
    rows: Vec<Row>,
    /// Where each row sits among the children.
    places: Vec<usize>,
}

#[derive(Clone, Copy)]
enum Deed {
    SignIn(GitToolId),
    TryAgain(GitToolId),
}

impl EventEmitter<OpenGitTool> for FolderMenu {}

impl FolderMenu {
    pub fn new(
        place: Entity<Place>,
        chats: Entity<Chats>,
        servers: Entity<Servers>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    this.highlighted = Some(0);
                    this.scrolled_to = None;
                    this.ask_later(cx);
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.choose_highlighted(window, cx),
                _ => {}
            },
        )
        .detach();
        Self {
            place,
            chats,
            servers,
            search,
            is_open: false,
            group: None,
            tools: Vec::new(),
            asked: 0,
            highlighted: None,
            rows: Vec::new(),
            scroller: ScrollHandle::new(),
            scrolled_to: None,
            typing: None,
        }
    }

    pub fn focus(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }

    pub fn show(
        &mut self,
        is_open: bool,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_open = is_open;
        self.typing = None;
        if !is_open {
            cx.notify();
            return;
        }

        let mut known = std::mem::take(&mut self.tools);
        if self.group != group {
            known.clear();
        }

        self.group = group;
        self.highlighted = None;
        self.scrolled_to = None;
        let offered = git_tools(&self.chats, group, cx).into_iter();
        self.tools = offered
            .map(|offered| {
                let server = Server::new(offered);
                let is_same =
                    |known: &Server| known.tool == server.tool && known.name == server.name;
                let same = known.iter().position(is_same);
                same.map_or(server, |index| known.swap_remove(index))
            })
            .collect();
        let placeholder = self.placeholder();
        self.search.update(cx, |search, cx| {
            search.set_value("", window, cx);
            search.set_placeholder(placeholder, window, cx);
            if !touch::is_on(cx) {
                search.focus(window, cx);
            }
        });
        self.ask_all(cx);
        cx.notify();
    }

    fn placeholder(&self) -> &'static str {
        match self.tools.is_empty() {
            true => "Find a folder",
            false => "Find a folder or repository",
        }
    }

    fn ask_all(&mut self, cx: &mut Context<Self>) {
        let tools: Vec<GitToolId> = self.tools.iter().map(|server| server.tool).collect();
        for tool in tools {
            self.ask(tool, cx);
        }
    }

    fn ask(&mut self, tool: GitToolId, cx: &mut Context<Self>) {
        let search = self.search.read(cx).value().trim().to_owned();
        let group = self.group;
        self.asked += 1;
        let number = self.asked;
        let Some(server) = self.tools.iter_mut().find(|server| server.tool == tool) else {
            return;
        };

        server.asked = number;
        server.state = State::Asking;
        let request = RepositorySearch {
            group,
            tool,
            search: search.clone(),
            after: None,
        };
        let connection = self.chats.read(cx).connection().clone();
        let answer = connection.request(Command::Git(GitRequest::ListRepositories(request)));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.answered(tool, number, search, answer, cx)
            });
        })
        .detach();
        cx.notify();
    }

    /// Asks every server again once typing has stopped.
    fn ask_later(&mut self, cx: &mut Context<Self>) {
        self.typing = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            let _ = this.update(cx, |this, cx| this.ask_all(cx));
        }));
    }

    fn answered(
        &mut self,
        tool: GitToolId,
        number: u64,
        search: String,
        answer: Answer,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.tools.iter_mut().find(|server| server.tool == tool) else {
            return;
        };
        if server.asked != number {
            return;
        }

        server.answered = search;
        server.state = match answer {
            Ok(RuntimeReply::Git(GitReply::Repositories { found, .. })) => {
                server.found = found;
                State::Answered
            }
            Ok(_) => State::Failed(Failure::Other),
            Err(RequestError::Refused(error)) => State::Failed(Failure::of(error.reason)),
            Err(RequestError::Disconnected) => State::Failed(Failure::Other),
        };
        cx.notify();
    }

    /// The folders that the menu offers, with the path of each as the person reads it.
    fn folders(&self, cx: &App) -> Vec<(String, String)> {
        let place = self.place.read(cx);
        let chats = self.chats.read(cx);
        let on = place.on(cx);
        let mut folders = known_folders(chats, on.as_ref());
        folders.truncate(8);
        if let Some(machine) = &on {
            let records = self.servers.read(cx).records();
            let projects = records.project_folders(machine);
            let mut projects: Vec<String> = projects
                .into_iter()
                .filter(|folder| !folders.contains(folder))
                .collect();
            folders.append(&mut projects);
        }

        folders
            .into_iter()
            .map(|path| {
                let shown = place.shown_path(&path, cx);
                (path, shown)
            })
            .collect()
    }

    fn choose(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        let works_in = match row {
            Row::OwnFolder => WorksIn::OwnFolder,
            Row::Folder { path, .. } => WorksIn::Folder(path),
            Row::Repository(found) => WorksIn::Repository(found.repository),
        };
        self.place
            .update(cx, |place, cx| place.choose(works_in, cx));
        self.show(false, self.group, window, cx);
    }

    fn choose_highlighted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.highlighted.and_then(|index| self.rows.get(index));
        if let Some(row) = row.cloned() {
            self.choose(row, window, cx);
        }
    }

    /// Moves the highlighted row, beginning at the first going down and at the last
    /// going up.
    fn step(&mut self, is_down: bool, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }

        let next = match (self.highlighted, is_down) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(index), true) => (index + 1).min(count - 1),
            (Some(index), false) => index.saturating_sub(1),
        };
        self.highlighted = Some(next);
        self.scrolled_to = None;
        cx.notify();
    }

    fn press(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "down" => self.step(true, cx),
            "up" => self.step(false, cx),
            "escape" => self.show(false, self.group, window, cx),
            _ => {}
        }
    }

    fn add_row(&self, list: &mut List, item: Row, is_current: bool, cx: &mut Context<Self>) {
        let is_shown = match self.highlighted {
            Some(index) => index == list.rows.len(),
            None => is_current,
        };
        let picked = item.clone();
        let entry = entry_row(&item, is_shown, is_current, cx).on_click(
            cx.listener(move |this, _, window, cx| this.choose(picked.clone(), window, cx)),
        );
        list.places.push(list.children.len());
        list.rows.push(item);
        list.children.push(entry.into_any_element());
    }

    fn failure(
        &self,
        name: String,
        failure: Failure,
        tool: GitToolId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let colours = *palette(cx);
        let (said, label, deed) = match failure {
            Failure::SignInNeeded => (
                format!("{name}: login expired"),
                "Sign in",
                Deed::SignIn(tool),
            ),
            Failure::Unavailable => (
                format!("{name} did not answer"),
                "Try again",
                Deed::TryAgain(tool),
            ),
            Failure::Other => (
                format!("Repositories of {name} did not load"),
                "Try again",
                Deed::TryAgain(tool),
            ),
            Failure::NotAllowed => return None,
        };
        let id = ElementId::Name(format!("failure-{tool}-{label}").into());
        let button = quiet_button(id, label, cx)
            .h(row(px(26.), cx))
            .px(px(10.))
            .text_size(text(px(12.5), cx))
            .flex_none()
            .on_click(cx.listener(move |this, _, window, cx| match deed {
                Deed::SignIn(tool) => {
                    this.show(false, this.group, window, cx);
                    cx.emit(OpenGitTool(tool));
                }
                Deed::TryAgain(tool) => this.ask(tool, cx),
            }));
        Some(
            div()
                .id(ElementId::Name(format!("failure-row-{tool}").into()))
                .test_support()
                .role(Role::Alert)
                .aria_label(said.clone())
                .h_flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .child(
                    icon(icons::WARNING)
                        .size_4()
                        .flex_none()
                        .text_color(colours.bad),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(text(px(13.), cx))
                        .text_color(colours.bad)
                        .child(said),
                )
                .child(button)
                .into_any_element(),
        )
    }
}

impl Server {
    fn new((tool, name): (GitToolId, String)) -> Self {
        Self {
            tool,
            name,
            found: Vec::new(),
            state: State::Asking,
            asked: 0,
            answered: String::new(),
        }
    }
}

fn entry_row(
    item: &Row,
    is_shown: bool,
    is_current: bool,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let (id, picture, name, detail, label) = match item {
        Row::OwnFolder => (
            ElementId::Name("no-folder".into()),
            icons::NO_FOLDER,
            NO_FOLDER.to_owned(),
            String::new(),
            NO_FOLDER.to_owned(),
        ),
        Row::Folder { path, shown } => {
            let name = folder_name(path).to_owned();
            let label = format!("{name}, {shown}");
            (
                ElementId::Name(format!("folder-row-{path}").into()),
                icons::FOLDER,
                name,
                shown.clone(),
                label,
            )
        }
        Row::Repository(found) => {
            let name = repository::name(&found.repository).to_owned();
            let place = repository::place(&found.repository).to_owned();
            let label = format!("{name}, {place}");
            let address = &found.repository.address;
            (
                ElementId::Name(format!("repository-row-{address}").into()),
                icons::BRANCH,
                name,
                place,
                label,
            )
        }
    };
    let check = is_current.then(|| {
        icon(icons::CHECK)
            .size(px(15.))
            .flex_none()
            .text_color(colours.text)
    });
    if touch::is_on(cx) {
        let detail = (!detail.is_empty()).then(|| {
            one_line(detail)
                .text_size(text(px(11.), cx))
                .line_height(px(18.))
                .text_color(colours.muted)
        });
        let names = div().v_flex().flex_1().min_w_0().line_height(px(22.));
        return list_entry(id, label, false, cx)
            .aria_selected(is_current)
            .min_h(px(60.))
            .gap(px(14.))
            .text_color(colours.text)
            .child(
                icon(picture)
                    .size(px(20.))
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(names.child(one_line(name)).children(detail))
            .children(check);
    }

    list_entry(id, label, is_shown, cx)
        .aria_selected(is_current)
        .h(row(px(34.), cx))
        .gap(px(10.))
        .child(icon(picture).size_4().flex_none().text_color(colours.muted))
        .child(one_line(name).flex_none().max_w(relative(0.7)))
        .child(div().flex_1())
        .child(
            one_line(detail)
                .text_size(text(px(13.), cx))
                .text_color(colours.muted),
        )
        .children(check)
}

fn other_folder_row(cx: &mut Context<FolderMenu>) -> AnyElement {
    let colours = *palette(cx);
    let is_touch = touch::is_on(cx);
    list_entry(
        ElementId::Name("choose-another-folder".into()),
        "Choose another folder",
        false,
        cx,
    )
    .h(row(px(34.), cx))
    .gap(px(if is_touch { 14. } else { 10. }))
    .when(is_touch, |this| this.text_color(colours.text))
    .child(
        icon(icons::FOLDER)
            .size(px(if is_touch { 20. } else { 16. }))
            .flex_none()
            .text_color(colours.muted),
    )
    .child(one_line("Choose another folder"))
    .on_click(cx.listener(|this, _, window, cx| {
        this.show(false, this.group, window, cx);
        place::open_folders(&this.place, window, cx);
    }))
    .into_any_element()
}

fn repositories_heading(is_loading: bool, cx: &App) -> AnyElement {
    let colours = *palette(cx);
    match is_loading {
        true => div()
            .id("repositories-loading")
            .test_support()
            .role(Role::Status)
            .aria_label("Loading repositories")
            .px(px(10.))
            .pt(px(8.))
            .pb(px(3.))
            .text_size(text(px(12.5), cx))
            .font_medium()
            .text_color(colours.muted)
            .child("Repositories")
            .into_any_element(),
        false => heading("Repositories", cx)
            .px(px(10.))
            .pt(px(8.))
            .pb(px(3.))
            .into_any_element(),
    }
}

fn skeleton(cx: &App) -> AnyElement {
    let colours = *palette(cx);
    let bar = |width: Pixels| {
        div()
            .w(width)
            .h(px(10.))
            .rounded(px(5.))
            .flex_none()
            .bg(colours.hover)
    };
    let rows = SKELETON.iter().map(|(first, second)| {
        div()
            .h_flex()
            .items_center()
            .gap(px(10.))
            .h(row(px(34.), cx))
            .px(px(10.))
            .child(
                div()
                    .size(px(16.))
                    .rounded(px(4.))
                    .flex_none()
                    .bg(colours.hover),
            )
            .child(bar(*first))
            .child(div().flex_1())
            .child(bar(*second))
    });
    div().v_flex().children(rows).into_any_element()
}

impl Render for FolderMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let typed = self.search.read(cx).value().trim().to_owned();
        let wanted = typed.to_lowercase();
        let is_search = !typed.is_empty();
        let current = self.place.read(cx).works_in(self.group, cx);
        let mut list = List::default();
        let is_touch = touch::is_on(cx);

        if !is_search {
            let is_current = current == WorksIn::OwnFolder;
            self.add_row(&mut list, Row::OwnFolder, is_current, cx);
        }

        let folders = self.folders(cx);
        let folders: Vec<(String, String)> = folders
            .into_iter()
            .filter(|(_, shown)| !is_search || shown.to_lowercase().contains(&wanted))
            .collect();
        if !folders.is_empty() {
            let machine = self.place.read(cx).machine_name(cx);
            list.children.push(
                heading(format!("Folders on {machine}"), cx)
                    .px(px(10.))
                    .pt(px(8.))
                    .pb(px(3.))
                    .into_any_element(),
            );
            for (path, shown) in folders {
                let is_current = current == WorksIn::Folder(path.clone());
                self.add_row(&mut list, Row::Folder { path, shown }, is_current, cx);
            }
        }

        let is_loading = self
            .tools
            .iter()
            .any(|server| server.state == State::Asking);
        let mut addresses = HashSet::new();
        let found: Vec<FoundRepository> = self
            .tools
            .iter()
            .flat_map(|server| match server.state {
                State::Failed(_) => Vec::new(),
                State::Asking | State::Answered if server.answered == typed => server.found.clone(),
                State::Asking | State::Answered => {
                    let wanted = wanted.clone();
                    server
                        .found
                        .iter()
                        .filter(|found| found.name.to_lowercase().contains(&wanted))
                        .cloned()
                        .collect()
                }
            })
            .filter(|found| addresses.insert(found.repository.address.to_lowercase()))
            .collect();
        let is_skeleton = is_loading && found.is_empty();
        if !found.is_empty() || is_skeleton {
            list.children.push(repositories_heading(is_skeleton, cx));
            if is_skeleton {
                list.children.push(skeleton(cx));
            }

            for found in found {
                let address = &found.repository.address;
                let is_current =
                    matches!(&current, WorksIn::Repository(it) if it.address == *address);
                self.add_row(&mut list, Row::Repository(found), is_current, cx);
            }
        }

        let failures: Vec<(String, Failure, GitToolId)> = self
            .tools
            .iter()
            .filter_map(|server| match server.state {
                State::Failed(failure) => Some((server.name.clone(), failure, server.tool)),
                State::Asking | State::Answered => None,
            })
            .collect();
        let mut is_failed = false;
        for (name, failure, tool) in failures {
            let row = self.failure(name, failure, tool, cx);
            is_failed |= row.is_some();
            list.children.extend(row);
        }

        let is_nothing = is_search && list.rows.is_empty() && !is_loading && !is_failed;
        if is_nothing {
            list.children.push(
                note("nothing-found", "Nothing found")
                    .p(px(10.))
                    .text_size(text(px(13.), cx))
                    .text_color(colours.muted)
                    .into_any_element(),
            );
        }

        let other_folder = (!is_search).then(|| {
            div()
                .flex_none()
                .p(px(6.))
                .when(is_touch, |this| this.px(px(12.)))
                .when(!is_touch, |this| {
                    this.border_t_1().border_color(colours.line)
                })
                .child(other_folder_row(cx))
        });

        self.rows = list.rows;
        if let Some(index) = self.highlighted
            && let Some(child) = list.places.get(index)
            && self.scrolled_to != Some(index)
        {
            self.scroller.scroll_to_item(*child);
            self.scrolled_to = Some(index);
        }

        let search = div()
            .h_flex()
            .flex_none()
            .h(row(px(48.), cx))
            .pl(px(16.))
            .map(|this| {
                if is_touch {
                    this.mx(px(16.)).rounded(px(24.)).bg(colours.background)
                } else {
                    this.border_b_1().border_color(colours.line)
                }
            })
            .child(
                icon(icons::SEARCH)
                    .size(px(15.))
                    .flex_none()
                    .text_color(colours.muted),
            )
            .child(
                Input::new(&self.search)
                    .appearance(false)
                    .aria_label(self.placeholder()),
            );
        div()
            .id("folder-menu")
            .test_support()
            .role(Role::Dialog)
            .aria_label("Folder or repository")
            .v_flex()
            .w_full()
            .text_size(text(px(14.), cx))
            .on_key_down(cx.listener(|this, event, window, cx| this.press(event, window, cx)))
            .child(search)
            .child(
                div()
                    .id("folder-menu-rows")
                    .v_flex()
                    .p(px(6.))
                    .when(is_touch, |this| this.px(px(12.)))
                    .max_h(
                        (window.viewport_size().height * if is_touch { 0.5 } else { 0.35 })
                            .min(LIST_HEIGHT),
                    )
                    .overflow_y_scroll()
                    .track_scroll(&self.scroller)
                    .children(list.children),
            )
            .children(other_folder)
    }
}

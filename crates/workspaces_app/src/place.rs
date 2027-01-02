//! Where a new workspace works.

use std::collections::{HashMap, HashSet};

use gpui_kit::{
    component::{
        Icon, Sizable, StyledExt, WindowExt,
        input::{InputEvent, InputState},
        popover::Popover,
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::MachineSummary,
    git::Repository,
    id::{GroupId, MachineId},
    log::ChatFolder,
};
use ui_appearance::{FormDialog, dialog_footer, palette, problem, unavailable};
use ui_chat::{
    chats::{Chats, Membership, NewPlace},
    repository, touch,
};
use workspaces_protocol::message::{Reply, Request};

use crate::{
    controls::{TextBox, icon_button, list_entry, main_button, text},
    folder_menu::{self, FolderMenu},
    icons::{self, icon},
    menu::pick_pictured,
    servers::{On, Servers, default_machine, running_machines},
    widgets::{choice, folder_name, one_line},
};

pub(crate) const NO_FOLDER: &str = "No folder";

/// What a new workspace works in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum WorksIn {
    /// A folder that Runtime makes for the chat alone.
    #[default]
    OwnFolder,
    Folder(String),
    Repository(Repository),
}

pub struct Place {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    /// `None` is the default machine.
    machine: Option<MachineId>,
    works_in: WorksIn,
    homes: HashMap<On, String>,
    asked: HashSet<On>,
}

impl Place {
    pub fn new(chats: Entity<Chats>, servers: Entity<Servers>, cx: &mut Context<Self>) -> Self {
        cx.observe(&servers, |this, _, cx| this.find_home(cx))
            .detach();
        Self {
            chats,
            servers,
            machine: None,
            works_in: WorksIn::OwnFolder,
            homes: HashMap::new(),
            asked: HashSet::new(),
        }
    }

    pub fn chosen(&self, group: Option<GroupId>, cx: &App) -> NewPlace {
        let (folder, repository) = match self.works_in(group, cx) {
            WorksIn::OwnFolder => (ChatFolder::Throwaway, None),
            WorksIn::Folder(path) => (ChatFolder::Chosen(path), None),
            WorksIn::Repository(repository) => (ChatFolder::Throwaway, Some(repository)),
        };
        NewPlace {
            folder,
            machine: self.on(cx),
            tags: [].into(),
            repository,
        }
    }

    /// What was chosen, but a folder of the chat alone for a repository whose server
    /// the group may not use. Another tool at the same address does as well.
    pub fn works_in(&self, group: Option<GroupId>, cx: &App) -> WorksIn {
        let WorksIn::Repository(repository) = &self.works_in else {
            return self.works_in.clone();
        };
        let tools = folder_menu::git_tools(&self.chats, group, cx);
        if tools.iter().any(|(id, _)| *id == repository.tool) {
            return self.works_in.clone();
        }

        let Membership::In(network) = self.chats.read(cx).network() else {
            return WorksIn::OwnFolder;
        };
        let other = network.repository_at(group, &repository.address);
        other.map_or(WorksIn::OwnFolder, WorksIn::Repository)
    }

    pub fn choose(&mut self, works_in: WorksIn, cx: &mut Context<Self>) {
        self.works_in = works_in;
        cx.notify();
    }

    fn choose_machine(&mut self, machine: MachineId, cx: &mut Context<Self>) {
        if self.on(cx).as_ref() != Some(&machine) {
            if !matches!(self.works_in, WorksIn::Repository(_)) {
                self.works_in = WorksIn::OwnFolder;
            }

            self.machine = Some(machine);
            self.find_home(cx);
            cx.notify();
        }
    }

    pub(crate) fn on(&self, cx: &App) -> On {
        let default = default_machine(self.chats.read(cx));
        let default = default.map(|machine| machine.machine.clone());
        self.machine.clone().or(default)
    }

    fn find_home(&mut self, cx: &mut Context<Self>) {
        let on = self.on(cx);
        let is_ready = self.servers.read(cx).is_in_reach() && !self.homes.contains_key(&on);
        if !is_ready || !self.asked.insert(on.clone()) {
            return;
        }

        let request = Request::Folders { path: None };
        let answer = self
            .servers
            .update(cx, |servers, cx| servers.ask(on.clone(), request, cx));
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.asked.remove(&on);
                if let Ok(Reply::Folders { path, .. }) = answer {
                    this.homes.insert(on, path);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// With `~` for the person's home folder there.
    pub(crate) fn shown_path(&self, path: &str, cx: &App) -> String {
        let home = self.homes.get(&self.on(cx));
        let inside = home.and_then(|home| path.strip_prefix(home.as_str()));
        match inside {
            Some(inside) if inside.is_empty() || inside.starts_with('/') => format!("~{inside}"),
            _ => path.to_owned(),
        }
    }

    pub(crate) fn machine_name(&self, cx: &App) -> String {
        let chats = self.chats.read(cx);
        let machine = self.on(cx);
        let name = machine.and_then(|machine| chats.machine_name(&machine).map(str::to_owned));
        name.unwrap_or_else(|| "this machine".to_owned())
    }
}

/// The controls for it, for the row under the message box.
pub fn choices(
    place: &Entity<Place>,
    menu: &Entity<FolderMenu>,
    group: Option<GroupId>,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    let this = place.read(cx);
    let chats = this.chats.read(cx);
    let on = this.on(cx);
    let (picture, label, name) = match this.works_in(group, cx) {
        WorksIn::OwnFolder => (icons::NO_FOLDER, "Folder", NO_FOLDER.to_owned()),
        WorksIn::Folder(path) => (icons::FOLDER, "Folder", folder_name(&path).to_owned()),
        WorksIn::Repository(repository) => (
            icons::BRANCH,
            "Repository",
            repository::name(&repository).to_owned(),
        ),
    };

    let width = (window.viewport_size().width - px(88.)).min(px(380.));
    let (is_open, focus) = (menu.read(cx).is_open, menu.read(cx).focus(cx));
    let shown = menu.clone();
    let opened = menu.clone();
    let pressed = menu.clone();
    let trigger = choice("folder", icon(picture), label, name, cx);
    let folder = if touch::is_on(cx) {
        let open = move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
            pressed.update(cx, |menu, cx| menu.show(true, group, window, cx));
        };
        trigger.on_click(open).into_any_element()
    } else {
        Popover::new("folder-menu")
            .anchor(Anchor::TopLeft)
            .w(width)
            .p_0()
            .open(is_open)
            .track_focus(&focus)
            .on_open_change(move |is_open, window, cx| {
                opened.update(cx, |menu, cx| menu.show(*is_open, group, window, cx));
            })
            .trigger(trigger)
            .content(move |_, _, _| shown.clone())
            .into_any_element()
    };

    let mut machines: Vec<MachineSummary> = running_machines(chats).cloned().collect();
    machines.sort_by_key(|machine| machine.name.to_lowercase());
    let machine = on.map(|on| {
        let place = place.clone();
        let name = this.machine_name(cx);
        let options: Vec<(Option<Icon>, SharedString, MachineId, bool)> = machines
            .into_iter()
            .map(|machine| {
                let is_chosen = machine.machine == on;
                let picture = chats.machine_symbol(&machine.machine, cx);
                (
                    Some(picture),
                    machine.name.into(),
                    machine.machine,
                    is_chosen,
                )
            })
            .collect();
        let picture = chats.machine_symbol(&on, cx);
        let button = choice("machine", picture, "Machine", name, cx);
        pick_pictured("Machine", button, options, move |machine, _, cx| {
            place.update(cx, |this, cx| this.choose_machine(machine, cx));
        })
        .into_any_element()
    });
    [Some(folder), machine].into_iter().flatten().collect()
}

/// Lets the person look for a folder on the machine of the new workspace.
pub(crate) fn open_folders(place: &Entity<Place>, window: &mut Window, cx: &mut App) {
    let title = format!("Folder on {}", place.read(cx).machine_name(cx));
    let place = place.clone();
    let view = cx.new(|cx| Folders::new(place, window, cx));
    let submit = view.clone();
    FormDialog::new(title).open(
        view,
        move |_, cx| submit.update(cx, Folders::go_to_typed),
        window,
        cx,
    );
}

/// The folders inside the one that is shown.
struct Folders {
    place: Entity<Place>,
    path: Entity<InputState>,
    shown: Option<(String, Vec<String>)>,
    /// What was asked for last. Answers to anything before it are late.
    asked: u64,
    is_reading: bool,
    problem: Option<SharedString>,
}

impl Folders {
    fn new(place: Entity<Place>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let path = cx.new(|cx| InputState::new(window, cx));
        path.update(cx, |input, cx| input.focus(window, cx));
        cx.subscribe(&path, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.problem = None;
                cx.notify();
            }
        })
        .detach();
        let mut this = Self {
            place,
            path,
            shown: None,
            asked: 0,
            is_reading: false,
            problem: None,
        };
        let start = match this.place.read(cx).works_in.clone() {
            WorksIn::Folder(path) => Some(path),
            WorksIn::OwnFolder | WorksIn::Repository(_) => None,
        };
        this.read(start, window, cx);
        this
    }

    fn go_to_typed(&mut self, cx: &mut Context<Self>) {
        let typed = self.path.read(cx).value().trim().to_owned();
        let shown = self.shown.as_ref().map(|(path, _)| path.as_str());
        if Some(typed.as_str()) != shown {
            let path = (!typed.is_empty()).then_some(typed);
            self.ask(path, cx);
        }
    }

    fn read(&mut self, path: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = &path {
            let path = path.clone();
            self.path
                .update(cx, |input, cx| input.set_value(path, window, cx));
        }

        self.ask(path, cx);
    }

    fn ask(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.asked += 1;
        self.is_reading = true;
        self.problem = None;
        let asked = self.asked;
        let place = self.place.read(cx);
        let (servers, on) = (place.servers.clone(), place.on(cx));
        let answer = servers.update(cx, |servers, cx| {
            servers.ask(on, Request::Folders { path }, cx)
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.asked != asked {
                    return;
                }

                this.is_reading = false;
                match answer {
                    Ok(Reply::Folders { path, folders }) => this.shown = Some((path, folders)),
                    Ok(_) => {}
                    Err(problem) => this.problem = Some(problem.into()),
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((path, _)) = &self.shown {
            let path = path.clone();
            self.place
                .update(cx, |place, cx| place.choose(WorksIn::Folder(path), cx));
            window.close_dialog(cx);
        }
    }
}

impl Render for Folders {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        if let Some((path, _)) = &self.shown
            && !self.is_reading
            && self.path.read(cx).value().is_empty()
        {
            let path = path.clone();
            self.path
                .update(cx, |input, cx| input.set_value(path, window, cx));
        }

        let above = self.shown.as_ref().and_then(|(path, _)| {
            let (above, name) = path.trim_end_matches('/').rsplit_once('/')?;
            let above = if above.is_empty() { "/" } else { above };
            (!name.is_empty()).then(|| above.to_owned())
        });
        let rows = self.shown.iter().flat_map(|(path, folders)| {
            let path = path.trim_end_matches('/').to_owned();
            folders
                .iter()
                .map(move |name| (format!("{path}/{name}"), name.clone()))
        });
        let rows: Vec<_> = rows
            .map(|(path, name)| {
                list_entry(
                    ElementId::Name(path.clone().into()),
                    name.clone(),
                    false,
                    cx,
                )
                .gap(px(9.))
                .child(icon(icons::FOLDER).size_4().text_color(colours.muted))
                .child(one_line(name))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.read(Some(path.clone()), window, cx);
                }))
            })
            .collect();
        let is_empty = rows.is_empty() && self.shown.is_some();
        div()
            .v_flex()
            .gap(px(14.))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        unavailable(
                            icon_button("folder-above", icons::UP, "Folder above", cx),
                            above.is_none(),
                        )
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.read(above.clone(), window, cx);
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(TextBox::new("Path", &self.path)),
                    )
                    .children(self.is_reading.then(|| Spinner::new().small())),
            )
            .children(self.problem.clone().map(|text| problem("folder", text, cx)))
            .child(
                div()
                    .id("folders")
                    .role(Role::List)
                    .aria_label("Folders")
                    .v_flex()
                    .h(px(280.))
                    .overflow_y_scroll()
                    .children(rows)
                    .when(is_empty, |this| {
                        this.child(
                            div()
                                .p(px(10.))
                                .text_size(text(px(13.), cx))
                                .text_color(colours.muted)
                                .child("No folders in it"),
                        )
                    }),
            )
            .child(dialog_footer(
                unavailable(
                    main_button("choose-folder", "Choose this folder", cx),
                    self.shown.is_none(),
                )
                .on_click(cx.listener(|this, _, window, cx| this.choose(window, cx))),
                cx,
            ))
    }
}

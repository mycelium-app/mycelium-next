//! Where a new workspace works.

use std::collections::{HashMap, HashSet};

use gpui_kit::{
    component::{
        Sizable, StyledExt, WindowExt,
        input::{InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        spinner::Spinner,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{command::MachineSummary, id::MachineId, log::ChatFolder};
use ui_appearance::{
    FormDialog, TextBox, dialog_footer, icon_button, list_entry, main_button, palette, pick,
    problem, text, unavailable,
};
use ui_chat::chats::{Chats, NewPlace};
use workspaces_protocol::message::{Reply, Request};

use crate::{
    icons::{self, icon},
    listing::known_folders,
    servers::{On, Servers, default_machine, running_machines},
    widgets::{choice, entry, folder_name, one_line},
};

const NO_FOLDER: &str = "No folder";

pub struct Place {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    /// `None` is the default machine.
    machine: Option<MachineId>,
    /// `None` lets Runtime make one for the chat alone.
    folder: Option<String>,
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
            folder: None,
            homes: HashMap::new(),
            asked: HashSet::new(),
        }
    }

    pub fn chosen(&self, cx: &App) -> NewPlace {
        let folder = self.folder.clone();
        NewPlace {
            folder: folder.map_or(ChatFolder::Throwaway, ChatFolder::Chosen),
            machine: self.on(cx),
            tags: [].into(),
        }
    }

    fn choose_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        self.folder = folder;
        cx.notify();
    }

    fn choose_machine(&mut self, machine: MachineId, cx: &mut Context<Self>) {
        if self.on(cx).as_ref() != Some(&machine) {
            self.folder = None;
            self.machine = Some(machine);
            self.find_home(cx);
            cx.notify();
        }
    }

    fn on(&self, cx: &App) -> On {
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
    fn shown_path(&self, path: &str, cx: &App) -> String {
        let home = self.homes.get(&self.on(cx));
        let inside = home.and_then(|home| path.strip_prefix(home.as_str()));
        match inside {
            Some(inside) if inside.is_empty() || inside.starts_with('/') => format!("~{inside}"),
            _ => path.to_owned(),
        }
    }

    fn machine_name(&self, cx: &App) -> String {
        let chats = self.chats.read(cx);
        let machine = self.on(cx);
        let name = machine.and_then(|machine| chats.machine_name(&machine).map(str::to_owned));
        name.unwrap_or_else(|| "this machine".to_owned())
    }
}

/// The controls for it, for the row under the message box.
pub fn choices(place: &Entity<Place>, cx: &mut App) -> Vec<AnyElement> {
    let this = place.read(cx);
    let chats = this.chats.read(cx);
    let on = this.on(cx);
    let chosen = this.folder.clone();
    let (picture, name) = match chosen.as_deref() {
        Some(path) => (icons::FOLDER, folder_name(path)),
        None => (icons::NO_FOLDER, NO_FOLDER),
    };
    let name = name.to_owned();
    let mut folders = known_folders(chats, on.as_ref());
    folders.truncate(8);
    if let Some(machine) = &on {
        let records = this.servers.read(cx).records();
        let mut projects = records.project_folders(machine);
        projects.retain(|folder| !folders.contains(folder));
        folders.extend(projects);
    }

    let known: Vec<_> = folders
        .into_iter()
        .map(|path| (this.shown_path(&path, cx), path))
        .collect();
    let menu_name = format!("Folder on {}", this.machine_name(cx));

    let opened = place.clone();
    let folder =
        choice("folder", icon(picture), "Folder", name, cx).dropdown_menu(move |menu, _, _| {
            let place = opened.clone();
            let menu = menu
                .accessibility_label(menu_name.clone())
                .min_w(px(330.))
                .scrollable(true)
                .item(
                    no_folder_item()
                        .checked(chosen.is_none())
                        .on_click(move |_, _, cx| {
                            place.update(cx, |this, cx| this.choose_folder(None, cx));
                        }),
                );
            let menu = known.iter().fold(menu, |menu, (shown, path)| {
                let (place, chosen_path) = (opened.clone(), path.clone());
                menu.item(
                    folder_item(path, shown.clone())
                        .checked(Some(path) == chosen.as_ref())
                        .on_click(move |_, _, cx| {
                            let path = Some(chosen_path.clone());
                            place.update(cx, |this, cx| this.choose_folder(path, cx));
                        }),
                )
            });
            let place = opened.clone();
            menu.separator().item(entry(
                "Choose another folder",
                icons::FOLDER,
                move |window, cx| open_folders(&place, window, cx),
            ))
        });

    let mut machines: Vec<MachineSummary> = running_machines(chats).cloned().collect();
    machines.sort_by_key(|machine| machine.name.to_lowercase());
    let machine = on.map(|on| {
        let place = place.clone();
        let name = this.machine_name(cx);
        let options: Vec<(SharedString, MachineId, bool)> = machines
            .into_iter()
            .map(|machine| {
                let is_chosen = machine.machine == on;
                (machine.name.into(), machine.machine, is_chosen)
            })
            .collect();
        let button = choice("machine", icon(icons::LAPTOP), "Machine", name, cx);
        pick(button, options, move |machine, _, cx| {
            place.update(cx, |this, cx| this.choose_machine(machine, cx));
        })
        .into_any_element()
    });
    [Some(folder.into_any_element()), machine]
        .into_iter()
        .flatten()
        .collect()
}

fn no_folder_item() -> PopupMenuItem {
    PopupMenuItem::element(|_, _| {
        div()
            .h_flex()
            .gap_2()
            .child(icon(icons::NO_FOLDER).size_4().flex_none())
            .child(NO_FOLDER)
    })
    .accessibility_label(NO_FOLDER)
}

fn folder_item(path: &str, shown: String) -> PopupMenuItem {
    let name = folder_name(path).to_owned();
    let label = format!("{name}, {shown}");
    PopupMenuItem::element(move |_, cx| {
        div()
            .h_flex()
            .w_full()
            .gap_4()
            .child(div().flex_none().child(name.clone()))
            .child(div().flex_1())
            .child(one_line(shown.clone()).text_color(palette(cx).muted))
    })
    .accessibility_label(label)
}

/// Lets the person look for a folder on the machine of the new workspace.
fn open_folders(place: &Entity<Place>, window: &mut Window, cx: &mut App) {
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
        let start = this.place.read(cx).folder.clone();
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
                .update(cx, |place, cx| place.choose_folder(Some(path), cx));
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

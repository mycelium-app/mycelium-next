//! The page of a workspace: its name, what can be done with it, and its chat.

use std::{path::Path, rc::Rc};

use gpui_kit::{
    component::{
        Icon, StyledExt, WindowExt,
        button::Button,
        input::InputState,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
        notification::Notification,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    client::RequestError,
    command::Command,
    id::{ChatId, GroupId, MachineId},
};
use ui_appearance::{palette, text};
use ui_chat::{chats::Action, menus::with_submenu, rows};
use uuid::Uuid;
use workspaces_protocol::message::What;

use crate::{
    editors::{self, Editor},
    goal::open_goal,
    icons::{self, icon},
    listing::Entry,
    servers::{Servers, running_machines},
    shelf::NotDone,
    sidebar::machine_colour,
    widgets::{
        DIALOG_WIDTH, cancel, dialog_footer, entry as item, main_button, one_line, open_dialog,
        picture_button, text_field, title, with_items,
    },
    window::{Main, WorkspacesWindow},
};

/// The page is wide enough for more than the name.
pub const FITS_DETAILS: Pixels = px(760.);

impl WorkspacesWindow {
    pub(crate) fn workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match &self.main {
            Some(Main::Changes(page)) => return page.clone().into_any_element(),
            Some(Main::Walkthrough(page)) => return page.clone().into_any_element(),
            Some(Main::Desktop { shown, .. }) => return self.desktop_page(shown, window, cx),
            None => {}
        }

        let open = self.chats.read(cx).current();
        let has_panel = open.is_some_and(|chat| self.side.read(cx).has(chat));
        let fits = Self::fits_panel(window);
        let shows_panel = has_panel && self.panel.is_shown(fits);
        if shows_panel && !fits {
            return self.side.clone().into_any_element();
        }

        let can_show_panel = has_panel && !shows_panel;
        let assistant = open.and_then(|chat| {
            let records = self.servers.read(cx).records();
            records.assistant_of(chat)
        });
        let header = match assistant {
            Some(assistant) => self.assistant_header(assistant, can_show_panel, cx),
            None => {
                let entry = open.and_then(|chat| self.entry(chat, cx));
                self.workspace_header(entry, can_show_panel, window, cx)
            }
        };
        let chat = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(Self::title_bar(header, cx).window_controls(!shows_panel))
            .child(div().flex_1().min_h_0().child(self.view.clone()));
        let panel = shows_panel.then(|| {
            div()
                .flex_none()
                .w(self.side.read(cx).width(window, cx))
                .h_full()
                .child(self.side.clone())
        });
        div()
            .flex()
            .size_full()
            .child(chat)
            .children(panel)
            .into_any_element()
    }

    fn workspace_header(
        &self,
        entry: Option<Entry>,
        can_show_panel: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let bar = div().h_flex().w_full().min_w_0().gap(px(16.));
        let Some(entry) = entry else {
            return bar;
        };

        let fits = window.viewport_size().width >= FITS_DETAILS;
        let menu = self.workspace_menu(&entry, cx);
        let details = fits.then(|| self.details(&entry, cx));
        bar.child(title(entry.name, px(16.), cx).flex_shrink_1())
            .children(details)
            .child(div().flex_1())
            .when(can_show_panel, |this| this.child(Self::show_panel(cx)))
            .child(
                picture_button("workspace-menu", icons::MORE, "More for this workspace")
                    .dropdown_menu_with_anchor(Anchor::TopRight, menu),
            )
    }

    /// The branch of a workspace, and the machine it is on.
    pub(crate) fn details(&self, entry: &Entry, cx: &App) -> Div {
        let detail = |id: &'static str, picture: Icon, text_: String| {
            div()
                .id(id)
                .test_support()
                .role(Role::Label)
                .aria_label(SharedString::from(text_.clone()))
                .h_flex()
                .min_w_0()
                .gap(px(6.))
                .child(picture.size(px(15.)).flex_none())
                .child(one_line(text_))
        };
        let branch = self.branches.read(cx).of(entry.chat).map(str::to_owned);
        let branch = branch.map(|branch| detail("branch", icon(icons::BRANCH), branch));
        let machine = self.machine(entry, cx).map(|(picture, name)| {
            let picture = icon(picture).text_color(machine_colour(&name));
            detail("machine", picture, name)
        });
        div()
            .h_flex()
            .min_w_0()
            .gap(px(14.))
            .text_size(text(px(13.), cx))
            .text_color(palette(cx).muted)
            .children(branch)
            .children(machine)
    }

    pub(crate) fn show_panel(cx: &mut Context<Self>) -> Button {
        picture_button("show-panel", icons::SIDE_PANEL, "Show side panel").on_click(cx.listener(
            |this, _, window, cx| {
                this.panel.show(Self::fits_panel(window), true);
                cx.notify();
            },
        ))
    }

    /// The picture and name of the machine a chat is on.
    pub(crate) fn machine(&self, entry: &Entry, cx: &App) -> Option<(&'static [u8], String)> {
        let chats = self.chats.read(cx);
        let mut machines = chats.machines().iter();
        let machine = machines.find(|known| Some(&known.machine) == entry.machine.as_ref())?;
        let picture = if machine.is_this_machine {
            icons::LAPTOP
        } else {
            icons::SERVER
        };
        Some((picture, machine.name.clone()))
    }

    fn workspace_menu(
        &self,
        entry: &Entry,
        cx: &mut Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static + use<>
    {
        let (chat, group, archived) = (entry.chat, entry.group, entry.archived);
        let name = entry.name.clone();
        let folder = self.chats.read(cx).local_folder(chat);
        let goal = self.servers.read(cx).records().goal(group, chat).cloned();
        let machines = self.other_machines(entry, cx);
        let servers = self.servers.clone();
        let this = cx.entity();
        move |menu, window, cx| {
            let menu = menu.min_w(px(230.));
            let menu = match &folder {
                Some(folder) => {
                    let opened = folder.clone();
                    let menu = open_in_editor(menu, folder, window, cx);
                    menu.item(item("Open folder", icons::FOLDER, move |_, cx| {
                        cx.open_with_system(&opened);
                    }))
                }
                None => menu,
            };
            let (servers, goal) = (servers.clone(), goal.clone());
            let goal_name = if goal.is_some() {
                "Edit goal"
            } else {
                "Set a goal"
            };
            let menu = menu.item(item(goal_name, icons::GOAL, move |window, cx| {
                open_goal(group, chat, goal.as_ref(), &servers, window, cx);
            }));
            let (window_, name) = (this.clone(), name.clone());
            let menu = menu
                .separator()
                .item(item("Rename", icons::EDIT, move |window, cx| {
                    let servers = window_.read(cx).servers.clone();
                    open_rename(group, chat, &name, servers, window, cx);
                }));
            let menu = if machines.is_empty() {
                menu
            } else {
                let (machines, window_) = (machines.clone(), this.clone());
                let picture = Some(icon(icons::MOVE));
                with_submenu(
                    menu,
                    picture,
                    "Move to another machine",
                    None,
                    window,
                    cx,
                    move |menu, _, _| {
                        let items = machines.iter().map(|(machine, name)| {
                            let (window_, machine) = (window_.clone(), machine.clone());
                            PopupMenuItem::new(name.clone()).on_click(move |_, window, cx| {
                                let machine = machine.clone();
                                window_.update(cx, |this, cx| {
                                    this.move_to(chat, machine, window, cx);
                                });
                            })
                        });
                        with_items(menu, items.collect::<Vec<_>>())
                    },
                )
            };
            let archive = archived.map(|archived| {
                let (name, picture) = if archived {
                    ("Restore", rows::RESTORE)
                } else {
                    ("Archive", icons::ARCHIVE)
                };
                let window_ = this.clone();
                item(name, picture, move |window, cx| {
                    let action = Action::SetArchived(chat, !archived);
                    window_.update(cx, |this, cx| {
                        this.view
                            .update(cx, |view, cx| view.act(action, window, cx));
                    });
                })
            });
            let window_ = this.clone();
            let delete = item("Delete", icons::DELETE, move |window, cx| {
                window_.update(cx, |this, cx| this.delete(chat, window, cx));
            });
            with_items(menu, archive).separator().item(delete.danger())
        }
    }

    /// The machines that the chat could go on, by name.
    fn other_machines(&self, entry: &Entry, cx: &App) -> Vec<(MachineId, SharedString)> {
        let group = self.group(entry.group, cx);
        let chats = self.chats.read(cx);
        let mut machines: Vec<(MachineId, SharedString)> = running_machines(chats)
            .filter(|machine| Some(&machine.machine) != entry.machine.as_ref())
            .filter(|machine| {
                group.is_none_or(|(_, group)| group.machines.contains(&machine.machine))
            })
            .map(|machine| (machine.machine.clone(), machine.name.clone().into()))
            .collect();
        machines.sort_by_key(|(_, name)| name.to_lowercase());
        machines
    }

    fn move_to(
        &mut self,
        chat: ChatId,
        machine: MachineId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = self.chats.read(cx).connection();
        let moved = connection.request(Command::MoveChat {
            chat,
            to: Some(machine),
        });
        cx.spawn_in(window, async move |this, cx| {
            let message = match moved.await {
                Ok(_) => return,
                Err(RequestError::Refused(error)) => error.message,
                Err(RequestError::Disconnected) => {
                    "Mycelium Runtime is not connected. Try again when it is".to_owned()
                }
            };
            let _ = this.update_in(cx, |_, window, cx| {
                show_error("The workspace was not moved", message, window, cx);
            });
        })
        .detach();
    }
}

fn failure(
    title: &'static str,
    message: impl Into<SharedString>,
    again: impl Fn(&mut Window, &mut App) + 'static,
) -> Notification {
    let again = Rc::new(again);
    Notification::error(message)
        .title(title)
        .border_0()
        .action(move |_, _, cx| {
            let again = again.clone();
            Button::new("try-again")
                .label("Try again")
                .on_click(cx.listener(move |notification, _, window, cx| {
                    again(window, cx);
                    notification.dismiss(window, cx);
                }))
        })
}

/// Offers to try again what did not work.
pub fn show_failure(
    title: &'static str,
    message: impl Into<SharedString>,
    again: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    window.push_notification(failure(title, message, again), cx);
}

/// Like [`show_failure`], for what a person did in Artefacts. It goes with all
/// notifications of [`NotDone`].
pub fn show_artefacts_failure(
    title: &'static str,
    message: impl Into<SharedString>,
    again: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let id = ElementId::Name(Uuid::new_v4().to_string().into());
    let failure = failure(title, message, again).id1::<NotDone>(id);
    window.push_notification(failure, cx);
}

pub fn show_error(
    title: &'static str,
    message: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    let notification = Notification::error(message)
        .title(title)
        .border_0()
        .autohide(false);
    window.push_notification(notification, cx);
}

/// Nothing is added if no editor is installed.
fn open_in_editor(
    menu: PopupMenu,
    folder: &Path,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    const NAME: &str = "Open in IDE";
    let installed = editors::installed();
    match installed.as_slice() {
        [] => menu,
        [only] => menu.item(item(NAME, icons::OPEN_IN, open_in(only, folder))),
        several => {
            let several: Vec<_> = several
                .iter()
                .map(|editor| (editor.name, Rc::new(open_in(editor, folder))))
                .collect();
            let picture = Some(icon(icons::OPEN_IN));
            with_submenu(menu, picture, NAME, None, window, cx, move |menu, _, _| {
                let items = several.iter().map(|(name, open)| {
                    let open = open.clone();
                    PopupMenuItem::new(*name).on_click(move |_, window, cx| open(window, cx))
                });
                with_items(menu, items.collect::<Vec<_>>())
            })
        }
    }
}

/// Opens the path in an editor, which the person picks if there are several.
pub fn editor_menu(button: Button, editors: &[Editor], path: &Path) -> AnyElement {
    if let [only] = editors {
        let open = open_in(only, path);
        return button
            .on_click(move |_, window, cx| open(window, cx))
            .into_any_element();
    }

    let (editors, path) = (editors.to_vec(), path.to_owned());
    let menu = button.dropdown_menu(move |menu, _, _| {
        let items = editors.iter().map(|editor| {
            let open = open_in(editor, &path);
            PopupMenuItem::new(editor.name).on_click(move |_, window, cx| open(window, cx))
        });
        with_items(menu, items.collect::<Vec<_>>())
    });
    menu.into_any_element()
}

fn open_in(editor: &Editor, path: &Path) -> impl Fn(&mut Window, &mut App) + 'static + use<> {
    let (editor, path) = (editor.clone(), path.to_owned());
    move |window, cx| {
        if let Err(error) = editor.open(&path) {
            let message = format!("{}: {error}", editor.name);
            show_error("The editor did not start", message, window, cx);
        }
    }
}

struct Rename {
    group: Option<GroupId>,
    chat: ChatId,
    servers: Entity<Servers>,
    name: Entity<InputState>,
}

fn open_rename(
    group: Option<GroupId>,
    chat: ChatId,
    name: &str,
    servers: Entity<Servers>,
    window: &mut Window,
    cx: &mut App,
) {
    let name = name.to_owned();
    let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
    name.update(cx, |input, cx| input.focus(window, cx));
    let view = cx.new(|_| Rename {
        group,
        chat,
        servers,
        name,
    });
    let submit = view.clone();
    open_dialog(
        "Rename",
        DIALOG_WIDTH,
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

impl Rename {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let name = self.name.read(cx).value().trim().to_owned();
        let what = What::Rename {
            chat: self.chat,
            name: (!name.is_empty()).then_some(name),
        };
        let group = self.group;
        self.servers
            .update(cx, |servers, cx| servers.change(group, what, cx));
        window.close_dialog(cx);
    }
}

impl Render for Rename {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .v_flex()
            .gap_4()
            .child(text_field("Name", &self.name, None, cx))
            .child(
                dialog_footer().child(cancel(cx)).child(
                    main_button("rename", "Rename")
                        .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                ),
            )
    }
}

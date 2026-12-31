//! The machines of the network, how they reach each other, and a page for each.

use gpui_kit::{
    component::{
        Disableable, StyledExt,
        button::Button,
        input::{InputEvent, InputState},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{MachineChat, MachineSummary},
    id::MachineId,
    log::Status,
    settings::{Machine, Role as NodeRole, SettingId},
    updates::{Installed, UpdateState, UpdateStatus, Updates},
};

use ui_appearance::{
    TextBox, Times, agent_icon, appearance, confirm, field, focus_line_inside, icon_button,
    main_button, palette, pick, problem, quiet_button, spoken,
    times::{absolute, date_and_time, distance, has_passed},
};

use crate::{
    accounts::{Signed, only, signed},
    add_node::{AddNode, role_name},
    change_role::ChangeRole,
    groups::picture,
    icons::{self, icon},
    logins::Logins,
    map::{Layer, Line, arrange, lines},
    network::{Network, set, subscription, without_machine},
    relays::{ConnectionOrder, confirm_remove, host, relay_state},
    storage_form::typed,
    theme,
    widgets::{
        after_menu, banner, banner_button, cell, header, now, page_title, row, section, state,
        switch,
    },
    window::side_width,
};

const BOX_HEIGHT: Pixels = px(108.);
const LABEL_WIDTH: Pixels = px(140.);

/// Two machines that are connected, both online.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Connected {
    pub ends: [MachineId; 2],
    /// The address of the relay between them.
    pub relay: Option<String>,
    pub took_ms: Option<u64>,
}

impl Connected {
    fn other_than(&self, machine: &MachineId) -> Option<&MachineId> {
        match &self.ends {
            [one, other] if one == machine => Some(other),
            [one, other] if other == machine => Some(one),
            _ => None,
        }
    }

    /// Direct ones first, then quick ones.
    fn worth(&self) -> (bool, u64) {
        (self.relay.is_some(), self.took_ms.unwrap_or(u64::MAX))
    }
}

/// Both ends tell of a connection. The better of the two is kept.
pub fn connections(machines: &[MachineSummary]) -> Vec<Connected> {
    let place = |id: &MachineId| {
        let mut online = machines.iter();
        online.position(|machine| machine.is_online && machine.machine == *id)
    };
    let mut known: Vec<([usize; 2], Connected)> = Vec::new();
    for machine in machines {
        for link in &machine.links {
            let (Some(from), Some(to)) = (place(&machine.machine), place(&link.to)) else {
                continue;
            };

            let places = [from.min(to), from.max(to)];
            let connected = Connected {
                ends: places.map(|place| machines[place].machine.clone()),
                relay: link.relay.clone(),
                took_ms: link.took_ms,
            };
            match known.iter_mut().find(|(ends, _)| *ends == places) {
                Some((_, better)) if connected.worth() < better.worth() => *better = connected,
                Some(_) => {}
                None => known.push((places, connected)),
            }
        }
    }

    known.into_iter().map(|(_, connected)| connected).collect()
}

#[derive(Clone, PartialEq, Eq)]
enum Shown {
    Machine(MachineId),
    Relay(String),
}

pub struct MachinesPage {
    network: Entity<Network>,
    /// `None` is the map.
    shown: Option<Shown>,
    /// Set while the name of the shown machine is a field.
    renaming: Option<Renaming>,
    rename: FocusHandle,
}

struct Renaming {
    name: Entity<InputState>,
    error: Option<SharedString>,
}

/// A box of the map.
struct Node {
    shown: Shown,
    name: String,
    kind: &'static str,
    state: Option<(&'static [u8], Hsla, String)>,
    last: Option<String>,
    layer: Layer,
}

impl MachinesPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            shown: None,
            renaming: None,
            rename: cx.focus_handle(),
        }
    }

    fn show(&mut self, shown: Option<Shown>, cx: &mut Context<Self>) {
        self.shown = shown;
        self.renaming = None;
        cx.notify();
    }

    fn start_renaming(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name));
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save_name(window, cx);
            }
        })
        .detach();
        name.update(cx, |name, cx| name.focus(window, cx));
        self.renaming = Some(Renaming { name, error: None });
        cx.notify();
    }

    fn save_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Shown::Machine(id)), Some(renaming)) = (&self.shown, &mut self.renaming) else {
            return;
        };

        let name = typed(&renaming.name, cx);
        if name.is_empty() {
            renaming.error = Some("Enter a name for the machine".into());
            cx.notify();
            return;
        }

        let setting = SettingId::Machine(id.clone());
        let change = move |machine: &mut Machine| machine.name.clone_from(&name);
        self.network
            .update(cx, |network, cx| network.change(setting, change, cx));
        self.stop_renaming(window, cx);
    }

    fn stop_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.renaming = None;
        self.rename.focus(window, cx);
        cx.notify();
    }

    fn map(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let machines = network.machines().unwrap_or_default();
        let connections = connections(machines);
        let nodes = nodes(network, machines, &connections, cx);
        let layers: Vec<Layer> = nodes.iter().map(|node| node.layer).collect();
        let width = window.viewport_size().width - side_width(window);
        let box_height = ui_appearance::text(BOX_HEIGHT, cx);
        let map = arrange(&layers, width, box_height);
        let middle = |shown: &Shown| {
            let place = nodes.iter().position(|node| match (&node.shown, shown) {
                (Shown::Relay(one), Shown::Relay(other)) => host(one) == host(other),
                (one, other) => one == other,
            })?;
            let half = point(map.box_width / 2., box_height / 2.);
            Some(map.places[place] + half)
        };
        let (drawn, labels) = draw(&connections, middle, cx);
        let boxes: Vec<_> = nodes
            .iter()
            .zip(&map.places)
            .map(|(node, place)| {
                let shown = node.shown.clone();
                node_box(node, cx)
                    .left(place.x)
                    .top(place.y)
                    .w(map.box_width)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show(Some(shown.clone()), cx);
                    }))
            })
            .collect();
        div()
            .v_flex()
            .size_full()
            .child(header("Network", cx).when(can_change, |this| {
                this.child(
                    quiet_button("connection-order", "Connection order", cx).on_click(cx.listener(
                        |this, _, window, cx| {
                            ConnectionOrder::open(this.network.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    main_button("add-node", "Add node", cx)
                        .icon(icon(icons::ADD))
                        .on_click(cx.listener(|this, _, window, cx| {
                            AddNode::open(this.network.clone(), window, cx);
                        })),
                )
            }))
            .child(
                div()
                    .id("map")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .h(map.height)
                            .child(lines(drawn))
                            .children(labels)
                            .children(boxes),
                    ),
            )
            .into_any_element()
    }

    /// The top of a page about one thing in the network.
    fn heading(
        &self,
        name: impl IntoElement,
        state: Option<AnyElement>,
        actions: impl IntoIterator<Item = Button>,
        cx: &mut Context<Self>,
    ) -> Div {
        let back = icon_button("back", icons::BACK, "Back to Network", cx)
            .on_click(cx.listener(|this, _, _, cx| this.show(None, cx)));
        div()
            .h_flex()
            .flex_wrap()
            .flex_none()
            .gap_2()
            .min_h(px(56.))
            .py_2()
            .px(px(20.))
            .child(
                div()
                    .h_flex()
                    .when(self.renaming.is_some(), |this| this.items_start())
                    .min_w_0()
                    .gap(px(10.))
                    .child(back)
                    .child(name),
            )
            .child(div().flex_1())
            .children(state)
            .children(actions)
    }

    /// The name of a machine with a way to change it, or the field that does.
    fn machine_name(&self, name: &str, can_change: bool, cx: &mut Context<Self>) -> Div {
        let Some(renaming) = self.renaming.as_ref().filter(|_| can_change) else {
            let shown = name.to_owned();
            let rename = icon_button("rename", icons::EDIT, format!("Rename {name}"), cx)
                .flex_none()
                .track_focus(&self.rename)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.start_renaming(shown.clone(), window, cx);
                }));
            return div()
                .h_flex()
                .min_w_0()
                .gap(px(10.))
                .child(page_title(name.to_owned(), cx).truncate())
                .children(can_change.then_some(rename));
        };

        let error = renaming.error.clone();
        let field = div()
            .v_flex()
            .w(px(260.))
            .min_w_0()
            .gap(px(5.))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    this.stop_renaming(window, cx);
                }
            }))
            .child(TextBox::new("Name", &renaming.name).wrong(error.is_some()))
            .children(error.map(|error| problem("name", error, cx)));
        let save = main_button("save-name", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.save_name(window, cx)));
        let cancel = quiet_button("cancel-name", "Cancel", cx)
            .on_click(cx.listener(|this, _, window, cx| this.stop_renaming(window, cx)));
        div()
            .flex()
            .flex_wrap()
            .items_start()
            .min_w_0()
            .gap(px(10.))
            .child(field)
            .child(save)
            .child(cancel)
    }

    /// The role of a machine as a menu of the two that it can change between.
    fn role_menu(&self, id: &MachineId, role: NodeRole, cx: &App) -> AnyElement {
        let name = role_name(role);
        let button = quiet_button("role", name, cx)
            .px(px(12.))
            .accessibility_label(format!("Role: {name}"))
            .child(icon(icons::DOWN).size_4().flex_none());
        let options = [NodeRole::ControlPlane, NodeRole::Worker];
        let options = options.map(|option| (role_name(option).into(), option, option == role));
        let (network, id) = (self.network.clone(), id.clone());
        let menu = pick(button, options.to_vec(), move |chosen, window, cx| {
            if chosen == role {
                return;
            }

            let (network, id) = (network.clone(), id.clone());
            let ask = after_menu(move |window, cx| {
                ChangeRole::open(network.clone(), id.clone(), chosen, window, cx);
            });
            ask(&ClickEvent::default(), window, cx);
        });
        let menu = div().flex().ml(px(-10.)).child(menu);
        field("Role", menu, cx).into_any_element()
    }

    fn relay_page(&self, address: &str, cx: &mut Context<Self>) -> AnyElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let relays = network.relays().addresses;
        let place = relays.iter().position(|known| known == address);
        let place = place.unwrap_or_default();
        let before = match place.checked_sub(1) {
            Some(before) => host(&relays[before]).to_owned(),
            None => "direct".to_owned(),
        };
        let state = relay_state(network, address, cx).map(IntoElement::into_any_element);
        let remove = can_change.then(|| {
            let address = address.to_owned();
            quiet_button("remove", "Remove relay", cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    let page = cx.entity();
                    let network = this.network.clone();
                    let address = address.clone();
                    confirm_remove(network, address, window, cx, move |cx| {
                        page.update(cx, |page, cx| page.show(None, cx));
                    });
                },
            ))
        });
        div()
            .v_flex()
            .size_full()
            .child(self.heading(
                page_title(host(address).to_owned(), cx).truncate(),
                state,
                remove,
                cx,
            ))
            .child(facts([
                Some(fact("Role", "Relay".to_owned(), cx)),
                Some(fact(
                    "Position",
                    format!("{}, after {before}", place + 2),
                    cx,
                )),
                None,
                None,
            ]))
            .into_any_element()
    }

    fn machine_page(
        &self,
        summary: &MachineSummary,
        settings: &Machine,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let id = &summary.machine;
        let role = settings.role;
        let all = connections(network.machines().unwrap_or_default());
        let own: Vec<Connected> = all
            .into_iter()
            .filter(|connected| connected.other_than(id).is_some())
            .collect();
        let connected = match role {
            NodeRole::ControlPlane => {
                let others = own.iter().filter_map(|connected| connected.other_than(id));
                let names: Vec<_> = others
                    .filter_map(|other| network.machine_name(other))
                    .collect();
                (!names.is_empty()).then(|| ("Connected to", names.join(", ")))
            }
            NodeRole::Worker | NodeRole::Viewer => through(network, id, &own),
            NodeRole::Arbiter => None,
        };
        let shown_role = match role {
            NodeRole::ControlPlane | NodeRole::Worker if can_change => self.role_menu(id, role, cx),
            _ => fact("Role", role_name(role).to_owned(), cx),
        };
        let version = summary.version.clone();
        let joined = summary.joined_at.map(|at| date_and_time(at.0, &now()));
        let facts = facts([
            Some(shown_role),
            version.map(|version| fact("Version", version, cx)),
            connected.map(|(name, others)| fact(name, others, cx)),
            joined.map(|joined| fact("Joined", joined, cx)),
        ]);
        let (picture, colour, text) = doing(network, summary, cx);
        let state = state(picture, colour, text.clone());
        let state = spoken(state, "state", Role::Status, text).into_any_element();
        let remove = (can_change && !summary.is_this_machine).then(|| {
            let summary = summary.clone();
            quiet_button("remove", "Remove node", cx).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.remove(&summary, role, window, cx);
                },
            ))
        });
        let news = network.updates_of(summary);
        let to_install = news
            .as_ref()
            .and_then(|updates| installable(summary, updates));
        let to_install = to_install.filter(|_| can_change);
        let failed = news
            .as_ref()
            .and_then(|updates| went_wrong(summary, &updates.state, cx));
        let is_same_again = failed.as_ref().map(|(version, _)| *version) == to_install;
        let failed = failed.map(|(_, text)| {
            let again = to_install.filter(|_| is_same_again);
            let again = again.map(|_| {
                let button = banner_button("try-again", "Try again", cx);
                Self::that_updates(id, button, cx)
            });
            banner("update-failed", text, cx).children(again)
        });
        let update = to_install.filter(|_| !is_same_again);
        let update = update.map(|version| {
            let button = main_button("update", format!("Update to {version}"), cx);
            Self::that_updates(id, button, cx)
        });
        let updates = news.and_then(|updates| self.updates(id, &updates, can_change, cx));
        let runs_chats = matches!(role, NodeRole::ControlPlane | NodeRole::Worker);
        let running = runs_chats.then(|| self.running(summary, cx));
        let logins = runs_chats.then(|| self.logins(summary, cx)).flatten();
        let permissions = (role != NodeRole::Arbiter).then(|| {
            let id = id.clone();
            let network = self.network.clone();
            let change = move |can_change: bool, cx: &mut App| {
                let change = move |machine: &mut Machine| {
                    machine.can_change_settings = can_change;
                };
                network.update(cx, |network, cx| {
                    network.change(SettingId::Machine(id.clone()), change, cx);
                });
            };
            let label = "Can change settings";
            let is_on = settings.can_change_settings;
            let row = switch_row("can-change-settings", label, is_on, can_change, change, cx);
            div().child(section("Permissions", cx)).child(row)
        });
        let connections = (role == NodeRole::Arbiter && !own.is_empty())
            .then(|| connection_rows(self.network.read(cx), id, &own, cx));
        div()
            .v_flex()
            .size_full()
            .children(failed)
            .child(self.heading(
                self.machine_name(&summary.name, can_change, cx),
                Some(state),
                update.into_iter().chain(remove),
                cx,
            ))
            .child(
                div()
                    .id("machine")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pb(px(20.))
                    .child(facts)
                    .children(running)
                    .children(logins)
                    .children(updates)
                    .children(permissions)
                    .children(connections),
            )
            .into_any_element()
    }

    /// The button has the machine install the newest version.
    fn that_updates(id: &MachineId, button: Button, cx: &mut Context<Self>) -> Button {
        let id = id.clone();
        button.on_click(cx.listener(move |this, _, _, cx| {
            this.network.update(cx, |network, cx| {
                network.update_machine(id.clone(), cx);
            });
        }))
    }

    /// How the machine gets new versions, if there is something to say or to choose.
    fn updates(
        &self,
        id: &MachineId,
        updates: &UpdateStatus,
        can_change: bool,
        cx: &App,
    ) -> Option<Div> {
        let row = match updates.installed {
            Installed::Nix => {
                let newer = updates.newer.as_ref()?;
                let text =
                    format!("{newer} is out. Update it in the Nix configuration of this machine.");
                let row = last_row(true, cx)
                    .py_2()
                    .child(div().min_w_0().child(text.clone()));
                spoken(row, "updates", Role::Note, text).into_any_element()
            }
            Installed::Download => {
                let id = id.clone();
                let network = self.network.clone();
                let is_on = network.read(cx).updates_by_itself(&id);
                let change = move |by_itself: bool, cx: &mut App| {
                    let id = id.clone();
                    let edit = move |network: &Network| {
                        let setting = Updates::setting_id();
                        let mut updates: Updates = network.setting(&setting).unwrap_or_default();
                        if by_itself {
                            updates.by_hand.remove(&id);
                        } else {
                            updates.by_hand.insert(id.clone());
                        }

                        Some(vec![set(setting, &updates)])
                    };
                    network.update(cx, |network, cx| network.save(edit, cx));
                };
                let label = "Update automatically";
                let row = switch_row("updates", label, is_on, can_change, change, cx);
                row.into_any_element()
            }
        };
        Some(div().child(section("Updates", cx)).child(row))
    }

    fn running(&self, summary: &MachineSummary, cx: &App) -> Div {
        let colours = *palette(cx);
        let part = div().child(section("Running", cx));
        let quiet = |text: &'static str| div().px(px(20.)).text_color(colours.muted).child(text);
        let chats = match &summary.chats {
            None => return part.child(quiet("Its chats are not known while it is offline")),
            Some(chats) if chats.is_empty() => return part.child(quiet("No chats")),
            Some(chats) => chats,
        };

        let titles = ["Group", "Harness", "Account", "State"].into_iter();
        let titles = titles.zip(CHAT_COLUMNS);
        let titles = titles.map(|(title, share)| cell(share).child(title));
        let network = self.network.read(cx);
        let rows = chats.iter().enumerate();
        let rows = rows.map(|(place, chat)| chat_row(network, chat, place, chats.len(), cx));
        part.child(
            div()
                .h_flex()
                .gap_4()
                .h(ui_appearance::row(px(30.), cx))
                .px(px(20.))
                .text_size(theme::small_text(cx))
                .text_color(colours.muted)
                .children(titles),
        )
        .children(rows)
    }

    fn logins(&self, summary: &MachineSummary, cx: &mut Context<Self>) -> Option<Div> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let accounts = network.accounts().into_iter();
        let accounts: Vec<_> = accounts
            .filter_map(|(id, account)| {
                let harness = subscription(&account)?.clone();
                let signed = signed(network, id, &harness, summary);
                let name = network.harness_name(&harness);
                Some((id, account.name, harness, name, signed))
            })
            .collect();
        if accounts.is_empty() {
            return None;
        }

        let count = accounts.len();
        let rows = accounts.into_iter().enumerate();
        let rows = rows.map(|(place, (id, account, harness, harness_name, signed))| {
            let (picture, colour, text) = match &signed {
                Signed::In(_) => (Some(icons::CHECK), colours.good, "Signed in".to_owned()),
                Signed::Only(login) => {
                    let text = format!("Signed in: {}", only(login));
                    (Some(icons::CHECK), colours.good, text)
                }
                Signed::Expired => {
                    let text = "Expired".to_owned();
                    (Some(icons::WARNING), colours.bad, text)
                }
                Signed::HarnessLogin => {
                    let text = format!("Uses {}'s {harness_name} login", summary.name);
                    (None, colours.muted, text)
                }
                Signed::Out => (None, colours.muted, "Signed out".to_owned()),
                Signed::SigningIn => (None, colours.muted, "Signing in".to_owned()),
                Signed::NotInstalled => (None, colours.muted, "Not installed".to_owned()),
            };
            let version = summary.harness_versions.get(&harness);
            let agent = match version {
                Some(version) => format!("{harness_name} {version}"),
                None => harness_name.clone(),
            };
            let label = format!("{agent}, {account}, {text}");
            let state = match picture {
                Some(picture) => state(picture, colour, text),
                None => div().text_color(colour).child(text),
            };
            let button = |label: &'static str| {
                quiet_button(ElementId::Name(format!("sign-{id}").into()), label, cx)
                    .min_w(ui_appearance::text(px(78.), cx))
                    .accessibility_label(format!("{label}: {harness_name}, {account}"))
            };
            let action = match signed {
                _ if !summary.is_online => None,
                Signed::In(logins) => Some(button("Sign out").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.network.update(cx, |network, cx| {
                            for login in &logins {
                                network.sign_out(login.clone(), cx);
                            }
                        });
                    },
                ))),
                Signed::Only(_) | Signed::Expired | Signed::HarnessLogin | Signed::Out => {
                    let (harness, machine) = (harness.clone(), summary.clone());
                    Some(
                        button("Sign in").on_click(cx.listener(move |this, _, window, cx| {
                            let (harness, machine) = (harness.clone(), machine.clone());
                            Logins::open(this.network.clone(), id, harness, machine, window, cx);
                        })),
                    )
                }
                Signed::SigningIn | Signed::NotInstalled => None,
            };
            let row = last_row(place + 1 == count, cx)
                .child(
                    cell(1.1)
                        .child(agent_icon(harness.as_str(), cx).size_4().flex_none())
                        .child(
                            div()
                                .h_flex()
                                .flex_1()
                                .min_w_0()
                                .flex_wrap()
                                .gap_x(px(7.))
                                .child(
                                    div()
                                        .id("agent")
                                        .test_support()
                                        .flex_none()
                                        .max_w_full()
                                        .truncate()
                                        .child(harness_name),
                                )
                                .children(version.cloned().map(|version| {
                                    div()
                                        .id("version")
                                        .test_support()
                                        .max_w_full()
                                        .truncate()
                                        .text_color(colours.muted)
                                        .child(version)
                                })),
                        ),
                )
                .child(cell(1.2).child(div().truncate().child(account)))
                .child(cell(1.).child(state))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .justify_end()
                        .w(ui_appearance::text(px(84.), cx))
                        .children(action),
                );
            spoken(row, ("login", place), Role::ListItem, label)
        });
        let rows: Vec<_> = rows.collect();
        Some(div().child(section("Logins", cx)).children(rows))
    }

    fn remove(
        &self,
        summary: &MachineSummary,
        role: NodeRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = &summary.name;
        let chats = summary.chats.as_ref().map_or(0, Vec::len);
        let moves = match chats {
            0 => String::new(),
            1 => "Its running chat moves to another node. ".to_owned(),
            _ => format!("Its {chats} running chats move to another node. "),
        };
        let stays = match role {
            NodeRole::Arbiter => ".",
            NodeRole::ControlPlane | NodeRole::Worker | NodeRole::Viewer => {
                ", and anything still stored on it stays there until you delete it on the machine."
            }
        };
        let page = cx.entity();
        let network = self.network.clone();
        let machine = summary.machine.clone();
        confirm(
            format!("Remove {name}?"),
            format!("{moves}{name} can no longer connect{stays}"),
            format!("Remove {name}"),
            window,
            cx,
            move |_, cx| {
                let machine = machine.clone();
                let remove = move |network: &Network| Some(without_machine(network, &machine));
                network.update(cx, |network, cx| network.save(remove, cx));
                page.update(cx, |page, cx| page.show(None, cx));
            },
        );
    }
}

impl Render for MachinesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let network = self.network.read(cx);
        let page = match self.shown.clone() {
            Some(Shown::Machine(id)) => {
                let mut machines = network.machines().unwrap_or_default().iter();
                let summary = machines.find(|machine| machine.machine == id).cloned();
                let settings = network.machine(&id);
                let known = summary.zip(settings);
                known.map(|(summary, settings)| {
                    let name = settings.name.clone();
                    self.machine_page(&MachineSummary { name, ..summary }, &settings, cx)
                })
            }
            Some(Shown::Relay(address)) => {
                let is_known = network.relays().addresses.contains(&address);
                is_known.then(|| self.relay_page(&address, cx))
            }
            None => None,
        };
        page.unwrap_or_else(|| self.map(window, cx))
    }
}

/// Every machine, and every relay of the network's own.
fn nodes(
    network: &Network,
    machines: &[MachineSummary],
    connections: &[Connected],
    cx: &App,
) -> Vec<Node> {
    let colours = *palette(cx);
    let is_stopped = network.voting_stopped().is_some();
    let machines = machines.iter().filter_map(|machine| {
        let Machine { name, role, .. } = network.machine(&machine.machine)?;
        let state = if machine.is_online && is_stopped && role == NodeRole::Worker {
            (
                icons::BACKUP,
                colours.warning,
                "Waiting for votes".to_owned(),
            )
        } else {
            doing(network, machine, cx)
        };
        let last = match role {
            NodeRole::Arbiter => Some("Votes only".to_owned()),
            NodeRole::Viewer => None,
            NodeRole::ControlPlane | NodeRole::Worker => {
                Some(count_of_chats(machine.chats.as_deref(), is_stopped))
            }
        };
        Some(Node {
            shown: Shown::Machine(machine.machine.clone()),
            name,
            kind: role_name(role),
            state: Some(state),
            last,
            layer: match role {
                NodeRole::Arbiter => Layer::Top,
                NodeRole::ControlPlane => Layer::Middle,
                NodeRole::Worker | NodeRole::Viewer => Layer::Bottom,
            },
        })
    });
    let relays = network.relays().addresses.into_iter().map(|address| {
        let mut relays = connections.iter().filter_map(|link| link.relay.as_ref());
        let is_used = relays.any(|relay| host(relay) == host(&address));
        let state = network.reaches_relay(&address).map(|reaches| {
            if reaches {
                (icons::CHECK, colours.good, "Online".to_owned())
            } else {
                (icons::OFFLINE, colours.muted, "Can't be reached".to_owned())
            }
        });
        Node {
            name: host(&address).to_owned(),
            shown: Shown::Relay(address),
            kind: "Relay",
            state,
            last: None,
            layer: if is_used {
                Layer::BottomBetween
            } else {
                Layer::Bottom
            },
        }
    });
    let mut relays: Vec<Node> = relays.collect();
    relays.sort_by_key(|relay| relay.layer != Layer::BottomBetween);
    machines.chain(relays).collect()
}

/// Whether a machine is online or rests, and whether it updates or waits to.
fn doing(network: &Network, machine: &MachineSummary, cx: &App) -> (&'static [u8], Hsla, String) {
    let colours = *palette(cx);
    if !machine.is_online && machine.is_resting {
        let text = "In the background".to_owned();
        return (icons::BACKUP, colours.muted, text);
    }

    if !machine.is_online {
        return (icons::OFFLINE, colours.muted, offline(machine, cx));
    }

    match network.updates_of(machine).map(|updates| updates.state) {
        Some(UpdateState::Waiting { to }) => {
            let text = format!("Waiting to update to {to}");
            (icons::BACKUP, colours.warning, text)
        }
        Some(UpdateState::Updating { to }) => {
            (icons::BACKUP, colours.warning, format!("Updating to {to}"))
        }
        Some(
            UpdateState::Idle | UpdateState::NotDownloaded { .. } | UpdateState::Failed { .. },
        )
        | None => (icons::CHECK, colours.good, "Online".to_owned()),
    }
}

/// The version that a person can have the machine install now.
fn installable<'a>(machine: &MachineSummary, updates: &'a UpdateStatus) -> Option<&'a str> {
    let is_ready = machine.is_online
        && updates.installed == Installed::Download
        && !matches!(
            updates.state,
            UpdateState::Waiting { .. } | UpdateState::Updating { .. }
        );
    updates.newer.as_deref().filter(|_| is_ready)
}

/// The version that a machine did not get, and what became of that.
fn went_wrong<'a>(
    machine: &MachineSummary,
    state: &'a UpdateState,
    cx: &App,
) -> Option<(&'a str, String)> {
    let name = &machine.name;
    match state {
        UpdateState::Idle | UpdateState::Waiting { .. } | UpdateState::Updating { .. } => None,
        UpdateState::NotDownloaded { version, again_at } => {
            let now = now();
            let when = match appearance(cx).times {
                _ if has_passed(again_at.0, &now) => "soon".to_owned(),
                Times::Relative => format!("in {}", distance(again_at.0, &now)),
                Times::Absolute => format!("at {}", absolute(again_at.0, &now)),
            };
            let text = format!("{version} could not be downloaded. {name} tries again {when}.");
            Some((version, text))
        }
        UpdateState::Failed { version, reason } => {
            let own = machine.version.as_deref();
            let own = own.unwrap_or("the version it had");
            Some((version, format!("{reason}, so {name} stays on {own}.")))
        }
    }
}

fn offline(machine: &MachineSummary, cx: &App) -> String {
    let Some(since) = machine.offline_since else {
        return "Offline".to_owned();
    };

    match appearance(cx).times {
        Times::Relative => format!("Offline for {}", distance(since.0, &now())),
        Times::Absolute => format!("Offline since {}", absolute(since.0, &now())),
    }
}

fn count_of_chats(chats: Option<&[MachineChat]>, is_stopped: bool) -> String {
    let count = match chats.map(<[_]>::len) {
        None => return "Chats unknown".to_owned(),
        Some(0) => return "No chats".to_owned(),
        Some(1) => "1 chat".to_owned(),
        Some(count) => format!("{count} chats"),
    };
    if is_stopped {
        format!("{count}, paused")
    } else {
        count
    }
}

fn node_box(node: &Node, cx: &App) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let is_relay = matches!(node.shown, Shown::Relay(_));
    let id = match &node.shown {
        Shown::Machine(id) => format!("machine-{id}"),
        Shown::Relay(address) => format!("relay-{address}"),
    };
    let parts = [
        Some(node.name.as_str()),
        Some(node.kind),
        node.state.as_ref().map(|(_, _, text)| text.as_str()),
        node.last.as_deref(),
    ];
    let parts: Vec<_> = parts.into_iter().flatten().collect();
    let colour = if is_relay {
        colours.selected
    } else {
        colours.raised
    };
    let shown_state = node.state.as_ref();
    let shown_state = shown_state.map(|(picture, colour, text)| state(picture, *colour, text));
    let box_of_node = div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .role(Role::Link)
        .aria_label(SharedString::from(parts.join(", ")))
        .focusable()
        .tab_index(0)
        .absolute()
        .v_flex()
        .gap_1()
        .pl(px(14.))
        .pr(px(6.))
        .py_3()
        .line_height(ui_appearance::text(px(18.), cx))
        .rounded(px(10.))
        .bg(colour)
        .cursor_pointer()
        .hover(|style| style.bg(colours.hover))
        .child(
            div()
                .truncate()
                .text_size(ui_appearance::text(px(14.), cx))
                .font_weight(FontWeight::SEMIBOLD)
                .child(node.name.clone()),
        )
        .child(div().text_color(colours.muted).child(node.kind))
        .children(shown_state)
        .children(node.last.clone());
    focus_line_inside(box_of_node, cx)
}

/// The lines between the boxes, and what stands on them.
fn draw(
    connections: &[Connected],
    middle: impl Fn(&Shown) -> Option<Point<Pixels>>,
    cx: &App,
) -> (Vec<Line>, Vec<Div>) {
    let colours = *palette(cx);
    let mut lines = Vec::new();
    let mut labels = Vec::new();
    for connected in connections {
        let ends = connected.ends.clone().map(Shown::Machine);
        let [Some(from), Some(to)] = ends.map(|end| middle(&end)) else {
            continue;
        };

        let took = connected.took_ms.map(|took| format!("{took} ms"));
        let described = |how: &str| match &took {
            Some(took) => format!("{how}, {took}"),
            None => how.to_owned(),
        };
        let through = |from, to| Line {
            from,
            to,
            colour: colours.accent,
            width: px(2.),
        };
        let relay = connected.relay.as_ref();
        let relay = relay.map(|relay| middle(&Shown::Relay(relay.clone())));
        let (from, text) = match relay {
            None => {
                lines.push(Line {
                    from,
                    to,
                    colour: colours.control,
                    width: px(1.5),
                });
                (from, Some(described("Direct")))
            }
            Some(None) => {
                lines.push(through(from, to));
                (from, Some(described("Public relay")))
            }
            Some(Some(relay)) => {
                lines.push(through(from, relay));
                lines.push(through(relay, to));
                (relay, took)
            }
        };
        let at = point((from.x + to.x) / 2., (from.y + to.y) / 2.);
        labels.extend(text.map(|text| label(at, text, cx)));
    }

    (lines, labels)
}

fn label(at: Point<Pixels>, text: String, cx: &App) -> Div {
    let colours = *palette(cx);
    div()
        .absolute()
        .left(at.x - LABEL_WIDTH / 2.)
        .top(at.y - px(9.))
        .w(LABEL_WIDTH)
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(6.))
                .line_height(ui_appearance::text(px(18.), cx))
                .bg(colours.background)
                .text_size(theme::small_text(cx))
                .text_color(colours.muted)
                .child(text),
        )
}

fn fact(name: &'static str, value: String, cx: &App) -> AnyElement {
    let label = format!("{name}: {value}");
    let value = div()
        .h_flex()
        .min_h(ui_appearance::row(px(32.), cx))
        .child(div().min_w_0().child(value));
    let fact = field(name, value, cx);
    spoken(fact, name, Role::Label, label).into_any_element()
}

/// What is known about something, in four columns, or in fewer if they do not fit.
fn facts(facts: [Option<AnyElement>; 4]) -> Div {
    let facts = facts.map(|fact| div().flex_1().min_w(px(110.)).children(fact));
    div()
        .flex()
        .flex_wrap()
        .flex_none()
        .gap_4()
        .px(px(20.))
        .pt_1()
        .pb(px(6.))
        .children(facts)
}

/// The best way from a machine to the control plane.
fn through(
    network: &Network,
    machine: &MachineId,
    own: &[Connected],
) -> Option<(&'static str, String)> {
    let to_control_plane = own.iter().filter_map(|connected| {
        let other = connected.other_than(machine)?;
        let settings = network.machine(other)?;
        (settings.role == NodeRole::ControlPlane).then_some((connected, settings.name))
    });
    let best = to_control_plane.min_by_key(|(connected, _)| connected.worth());
    let (connected, name) = best?;
    let how = match &connected.relay {
        Some(relay) => format!("{name}, through {}", host(relay)),
        None => format!("{name}, direct"),
    };
    Some(("Connected through", how))
}

const CHAT_COLUMNS: [f32; 4] = [1., 1.1, 1.5, 1.];

fn chat_row(
    network: &Network,
    chat: &MachineChat,
    place: usize,
    count: usize,
    cx: &App,
) -> impl IntoElement + use<> {
    let colours = *palette(cx);
    let mut groups = network.groups().into_iter();
    let group = groups.find(|(id, _)| *id == chat.group);
    let group = group.map(|(id, group)| (picture(id, &group, px(20.), cx), group.name));
    let (group_picture, group) = group.unzip();
    let mut accounts = network.accounts().into_iter();
    let account = match chat.account {
        None => "The harness's own login".to_owned(),
        Some(id) => accounts
            .find(|(known, _)| *known == id)
            .map_or("Deleted account".to_owned(), |(_, account)| account.name),
    };
    let (picture, colour, text) = match chat.status {
        Status::Starting => (icons::BACKUP, colours.muted, "Starting"),
        Status::Working => (icons::CHECK, colours.good, "Working"),
        Status::Waiting => (icons::SPEECH, colours.warning, "Waiting for you"),
        Status::Idle => (icons::BACKUP, colours.muted, "Idle"),
        Status::Paused => (icons::WARNING, colours.warning, "Paused"),
        Status::Failed => (icons::WARNING, colours.bad, "Failed"),
    };
    let [first, second, third, fourth] = CHAT_COLUMNS.map(cell);
    let words = |text: String| div().truncate().child(text);
    let group = group.unwrap_or("Deleted group".to_owned());
    let harness = network.harness_name(&chat.harness);
    let label = format!("{group}, {harness}, {account}, {text}");
    let row = last_row(place + 1 == count, cx)
        .child(first.children(group_picture).child(words(group)))
        .child(
            second
                .child(agent_icon(chat.harness.as_str(), cx).size_4().flex_none())
                .child(words(harness)),
        )
        .child(third.child(words(account)))
        .child(fourth.child(state(picture, colour, text)));
    spoken(row, ("chat", place), Role::ListItem, label)
}

fn connection_rows(network: &Network, machine: &MachineId, own: &[Connected], cx: &App) -> Div {
    let rows = own.iter().enumerate().map(|(place, connected)| {
        let other = connected.other_than(machine);
        let name = other.and_then(|other| network.machine_name(other));
        let how = match &connected.relay {
            Some(relay) => format!("Through {}", host(relay)),
            None => "Direct".to_owned(),
        };
        let took = connected.took_ms.map(|took| format!("{took} ms"));
        let name = name.unwrap_or_default().to_owned();
        let label = [Some(name.clone()), Some(how.clone()), took.clone()];
        let label = label.into_iter().flatten().collect::<Vec<_>>().join(", ");
        let row = last_row(place + 1 == own.len(), cx)
            .child(cell(1.).child(name))
            .child(cell(1.).child(how))
            .child(cell(1.).children(took));
        spoken(row, ("connection", place), Role::ListItem, label)
    });
    div().child(section("Connections", cx)).children(rows)
}

/// The last row of a table has a line under it too.
fn last_row(is_last: bool, cx: &App) -> Div {
    row(cx).when(is_last, |row| row.border_b_1())
}

/// One thing about a machine that is on or off.
fn switch_row(
    id: &'static str,
    label: &'static str,
    is_on: bool,
    can_change: bool,
    change: impl Fn(bool, &mut App) + 'static,
    cx: &App,
) -> Div {
    last_row(true, cx).child(div().flex_1().child(label)).child(
        switch(id, label, is_on)
            .disabled(!can_change)
            .on_change(move |is_on, _, cx| change(*is_on, cx)),
    )
}

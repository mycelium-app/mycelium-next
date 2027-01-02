//! The machines of the network, how they reach each other, and a page for each.

use std::collections::HashMap;

use gpui_kit::{
    component::{Disableable, StyledExt, button::Button},
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    command::{MachineChat, MachineSummary},
    id::MachineId,
    log::Status,
    node_looks::NodeLook,
    settings::{Machine, Role as NodeRole, SettingId},
    updates::{Installed, UpdateState, UpdateStatus, Updates},
};

use ui_appearance::{
    Times, agent_icon, appearance, confirm, field, focus_line_inside, icon_button, main_button,
    node_tile, palette, pick, quiet_button, spoken,
    times::{absolute, date_and_time, distance, has_passed},
};

use crate::{
    accounts::{Signed, only, signed},
    add_node::{AddNode, role_name},
    arrange::{self, Arrangement, Layer, Link, Plan, Pointed, Route, arrange},
    change_role::ChangeRole,
    edit_node::EditNode,
    groups::picture,
    icons::{self, icon},
    logins::Logins,
    map::{Line, lines},
    network::{Network, set, subscription, without_machine},
    relays::{ConnectionOrder, confirm_remove, host, relay_state},
    theme,
    widgets::{
        after_menu, banner, banner_button, cell, header, now, page_title, row, section, state,
        switch,
    },
    window::side_width,
};

const BOX_HEIGHT: Pixels = px(108.);
const LABEL_HEIGHT: Pixels = px(18.);
const BESIDE_LABEL: Pixels = px(6.);
/// How wide a character is on average, as a share of the size of the text.
const CHARACTER: f32 = 0.56;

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

/// Both ends tell of a connection. The better of the two is kept, and its ends are in the
/// order of their IDs.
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
            let mut ends = places.map(|place| machines[place].machine.clone());
            ends.sort();
            let connected = Connected {
                ends,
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

#[derive(Clone, PartialEq, Eq, Hash)]
enum Shown {
    Machine(MachineId),
    Relay(String),
}

pub struct MachinesPage {
    network: Entity<Network>,
    /// `None` is the map.
    shown: Option<Shown>,
    /// Those that the map has room for, also some of machines that are offline.
    connections: Vec<Connected>,
    /// The map, with what it was made for.
    map: Option<(Plan, Arrangement)>,
    pointed: Option<Pointed>,
    /// The keyboard focus of each box.
    boxes: HashMap<Shown, FocusHandle>,
    edit: FocusHandle,
}

/// A box of the map.
struct Node {
    shown: Shown,
    name: String,
    /// A relay has none.
    look: Option<NodeLook>,
    kind: &'static str,
    state: Option<(&'static [u8], Hsla, String)>,
    last: Option<String>,
    layer: Layer,
}

impl Node {
    fn planned(&self) -> arrange::Node {
        let key = match &self.shown {
            Shown::Machine(id) => id.to_string(),
            Shown::Relay(address) => address.clone(),
        };
        arrange::Node {
            layer: self.layer,
            key,
        }
    }
}

impl MachinesPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        Self {
            network,
            shown: None,
            connections: Vec::new(),
            map: None,
            pointed: None,
            boxes: HashMap::new(),
            edit: cx.focus_handle(),
        }
    }

    fn show(&mut self, shown: Option<Shown>, cx: &mut Context<Self>) {
        self.shown = shown;
        self.pointed = None;
        cx.notify();
    }

    /// Keeps the connections of machines that are offline now, so that the map stays as
    /// it is until they are back.
    fn remember(&mut self, machines: &[MachineSummary], now: &[Connected]) {
        let machine = |id: &MachineId| machines.iter().find(|machine| machine.machine == *id);
        self.connections.retain(|known| {
            let ends = known.ends.each_ref().map(machine);
            let is_known = ends.iter().all(Option::is_some);
            is_known && ends.iter().flatten().any(|end| !end.is_online)
        });
        self.connections.extend(now.iter().cloned());
    }

    fn point_at(&mut self, at: Option<Point<Pixels>>, cx: &mut Context<Self>) {
        let map = self.map.as_ref();
        let pointed = at.and_then(|at| map?.1.at(at));
        if self.pointed != pointed {
            self.pointed = pointed;
            cx.notify();
        }
    }

    fn map(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let machines = network.machines().unwrap_or_default();
        let now = connections(machines);
        let nodes = nodes(network, machines, cx);
        self.remember(machines, &now);

        let size = theme::small_text(cx);
        let linked = self.connections.iter();
        let linked: Vec<(&Connected, Link)> = linked
            .filter_map(|connected| Some((connected, link(connected, &nodes, size)?)))
            .collect();
        let plan = Plan {
            nodes: nodes.iter().map(Node::planned).collect(),
            links: linked.iter().map(|(_, link)| link.clone()).collect(),
            width: window.viewport_size().width - side_width(window),
            box_height: ui_appearance::text(BOX_HEIGHT, cx),
            label_height: ui_appearance::text(LABEL_HEIGHT, cx),
        };
        let map = match self.map.take() {
            Some((known, map)) if known == plan => map,
            _ => {
                self.pointed = None;
                arrange(&plan)
            }
        };

        let focused = nodes.iter().position(|node| {
            let handle = self.boxes.get(&node.shown);
            handle.is_some_and(|handle| handle.is_focused(window))
        });
        let focused = focused.map(Pointed::Node);
        let mut drawn = Vec::new();
        let (mut labels, mut above) = (Vec::new(), Vec::new());
        for (place, (connected, link)) in linked.iter().enumerate() {
            if !now.contains(connected) {
                continue;
            }

            let route = &map.links[place];
            drawn.push(line(connected, route, cx));
            let is_meant = |pointed: Option<Pointed>| match pointed {
                Some(Pointed::Node(node)) => {
                    link.ends.contains(&node) || link.through == Some(node)
                }
                Some(Pointed::Link(pointed)) => pointed == place,
                None => false,
            };
            let is_shown = route.has_room || is_meant(self.pointed) || is_meant(focused);
            let ends = link.ends.map(|end| nodes[end].name.as_str());
            let label = label(connected, link, ends, route, is_shown, cx);
            if route.has_room {
                labels.push(label);
            } else {
                above.push(label);
            }
        }

        let boxes: Vec<_> = nodes
            .iter()
            .zip(&map.boxes)
            .map(|(node, place)| {
                let shown = node.shown.clone();
                let handle = self.boxes.entry(shown.clone());
                let handle = handle.or_insert_with(|| cx.focus_handle());
                node_box(node, handle, cx)
                    .left(place.origin.x)
                    .top(place.origin.y)
                    .w(place.size.width)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show(Some(shown.clone()), cx);
                    }))
            })
            .collect();
        let page = cx.weak_entity();
        let point_at = move |at: Option<Point<Pixels>>, cx: &mut App| {
            let _ = page.update(cx, |page, cx| page.point_at(at, cx));
        };
        let content = div()
            .relative()
            .w_full()
            .h(map.height)
            .child(lines(drawn, point_at))
            .children(labels)
            .children(boxes)
            .children(above);
        self.map = Some((plan, map));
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
                    .child(content),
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
                    .min_w_0()
                    .gap(px(10.))
                    .child(back)
                    .child(name),
            )
            .child(div().flex_1())
            .children(state)
            .children(actions)
    }

    /// The picture and name of a machine, with a way to change them.
    fn machine_name(&self, summary: &MachineSummary, can_change: bool, cx: &App) -> Div {
        let NodeLook { icon, colour } = self.network.read(cx).node_look(&summary.machine);
        let edit = can_change.then(|| {
            let (network, node) = (self.network.clone(), summary.machine.clone());
            let keyboard = self.edit.clone();
            icon_button("edit", icons::EDIT, format!("Edit {}", summary.name), cx)
                .flex_none()
                .track_focus(&self.edit)
                .on_click(move |_, window, cx| {
                    keyboard.focus(window, cx);
                    EditNode::open(network.clone(), node.clone(), window, cx);
                })
        });
        div()
            .h_flex()
            .min_w_0()
            .gap(px(10.))
            .child(node_tile(&icon, &colour, px(24.), cx))
            .child(page_title(summary.name.clone(), cx).truncate())
            .children(edit)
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
                self.machine_name(summary, can_change, cx),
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
fn nodes(network: &Network, machines: &[MachineSummary], cx: &App) -> Vec<Node> {
    let colours = *palette(cx);
    let is_stopped = network.voting_stopped().is_some();
    let looks = network.node_looks();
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
            look: Some(looks.of(&machine.machine, Some(role))),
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
            look: None,
            kind: "Relay",
            state,
            last: None,
            layer: Layer::Bottom,
        }
    });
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

fn node_box(
    node: &Node,
    focus: &FocusHandle,
    cx: &App,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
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
    let tile = node.look.as_ref();
    let tile = tile.map(|look| node_tile(&look.icon, &look.colour, px(34.), cx));
    let box_of_node = div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .role(Role::Link)
        .aria_label(SharedString::from(parts.join(", ")))
        .track_focus(focus)
        .tab_index(0)
        .absolute()
        .flex()
        .items_start()
        .gap(px(12.))
        .pl(px(14.))
        .pr(px(6.))
        .py_3()
        .line_height(ui_appearance::text(px(18.), cx))
        .rounded(px(10.))
        .bg(colour)
        .cursor_pointer()
        .hover(|style| style.bg(colours.hover))
        .children(tile.map(|tile| div().flex_none().mt(px(3.)).child(tile)))
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .truncate()
                .child(
                    div()
                        .truncate()
                        .text_size(ui_appearance::text(px(14.), cx))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(node.name.clone()),
                )
                .child(div().text_color(colours.muted).child(node.kind))
                .children(shown_state)
                .children(node.last.clone()),
        );
    focus_line_inside(box_of_node, cx)
}

/// Where a connection runs between the boxes. `None` if one of its ends has no box.
fn link(connected: &Connected, nodes: &[Node], text: Pixels) -> Option<Link> {
    let place = |wanted: &Shown| {
        nodes.iter().position(|node| match (&node.shown, wanted) {
            (Shown::Relay(one), Shown::Relay(other)) => host(one) == host(other),
            (one, other) => one == other,
        })
    };
    let [from, to] = connected.ends.each_ref();
    let ends = [
        place(&Shown::Machine(from.clone()))?,
        place(&Shown::Machine(to.clone()))?,
    ];
    let relay = connected.relay.as_ref();
    let through = relay.and_then(|relay| place(&Shown::Relay(relay.clone())));
    let widest = written(connected, through, Some("0000"));
    let widest = widest.map_or(0, |text| u16::try_from(text.len()).unwrap_or(u16::MAX));
    Some(Link {
        ends,
        through,
        label: text * CHARACTER * f32::from(widest) + BESIDE_LABEL * 2.,
    })
}

/// What stands on the line of a connection that takes this many milliseconds.
fn written(connected: &Connected, through: Option<usize>, took: Option<&str>) -> Option<String> {
    let took = took.map(|took| format!("{took} ms"));
    let how = match (&connected.relay, through) {
        (None, _) => "Direct",
        (Some(_), None) => "Public relay",
        (Some(_), Some(_)) => return took,
    };
    Some(match took {
        Some(took) => format!("{how}, {took}"),
        None => how.to_owned(),
    })
}

fn line(connected: &Connected, route: &Route, cx: &App) -> Line {
    let colours = *palette(cx);
    let (colour, width) = match connected.relay {
        None => (colours.control, px(1.5)),
        Some(_) => (colours.accent, px(2.)),
    };
    Line {
        points: route.points.clone(),
        colour,
        width,
    }
}

/// What stands on the line of a connection. A screen reader gets it also while it is not
/// shown.
fn label(
    connected: &Connected,
    link: &Link,
    ends: [&str; 2],
    route: &Route,
    is_shown: bool,
    cx: &App,
) -> AnyElement {
    let colours = *palette(cx);
    let took = connected.took_ms.map(|took| took.to_string());
    let text = written(connected, link.through, took.as_deref());
    let [from, to] = ends;
    let relay = connected
        .relay
        .as_deref()
        .filter(|_| link.through.is_some());
    let relay = relay.map(|relay| format!("through {}", host(relay)));
    let said: Vec<String> = relay.into_iter().chain(text.clone()).collect();
    let said = format!("{from} to {to}: {}", said.join(", "));
    let text = text.filter(|_| is_shown).map(|text| {
        div()
            .px(BESIDE_LABEL)
            .line_height(route.label.size.height)
            .whitespace_nowrap()
            .bg(colours.background)
            .text_size(theme::small_text(cx))
            .text_color(colours.muted)
            .child(text)
    });
    let place = div()
        .absolute()
        .left(route.label.origin.x)
        .top(route.label.origin.y)
        .w(route.label.size.width)
        .h(route.label.size.height)
        .flex()
        .justify_center()
        .children(text);
    let id = format!("connection-{}-{}", connected.ends[0], connected.ends[1]);
    spoken(place, ElementId::Name(id.into()), Role::Label, said).into_any_element()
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

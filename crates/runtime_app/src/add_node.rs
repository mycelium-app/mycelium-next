//! Lets a machine into the network, or adds a relay to it.

use std::time::Duration;

use gpui_kit::{
    component::{StyledExt, WindowExt, input::InputState},
    *,
};
use qrcode::QrCode;
use runtime_protocol::{
    command::{Command, Reply},
    id::Timestamp,
    settings::Role as NodeRole,
};

use ui_appearance::{
    Times, WIDE_DIALOG, appearance, busy, dialog_footer, field, footer, main_button, palette,
    problem, quiet_button, spoken, text_field,
    times::{absolute, distance},
};

use crate::{
    first_run::pictures_to_compare,
    icons::{self, icon},
    network::{Joining, Link, Network, relays_id, set},
    relays::host,
    widgets::{DialogTitle, code, now, segments, state},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Added {
    Node(NodeRole),
    Relay,
}

const ADDED: [(&str, Added); 5] = [
    ("Worker", Added::Node(NodeRole::Worker)),
    ("Control plane", Added::Node(NodeRole::ControlPlane)),
    ("Arbiter", Added::Node(NodeRole::Arbiter)),
    ("Relay", Added::Relay),
    ("Viewer", Added::Node(NodeRole::Viewer)),
];

enum Invitation {
    Asking,
    Open {
        code: String,
        until: Timestamp,
        is_copied: bool,
    },
    Over(SharedString),
}

pub struct AddNode {
    network: Entity<Network>,
    added: Added,
    invitation: Invitation,
    /// Tells answers and expiries of earlier invitations from this one's.
    invitations: u32,
    /// Why the last machine was not let in.
    warning: Option<SharedString>,
    address: Entity<InputState>,
    address_error: Option<SharedString>,
}

impl AddNode {
    pub fn open(network: Entity<Network>, window: &mut Window, cx: &mut App) {
        Self::open_with(network, NodeRole::Worker, None, window, cx);
    }

    fn open_with(
        network: Entity<Network>,
        role: NodeRole,
        warning: Option<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let view = cx.new(|cx| Self::new(network, role, warning, window, cx));
        let submit = view.clone();
        DialogTitle::from("Add a node").form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.add_relay(window, cx)),
            window,
            cx,
        );
    }

    fn new(
        network: Entity<Network>,
        role: NodeRole,
        warning: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe_in(
            &network,
            window,
            |this, network, joining: &Joining, window, cx| {
                let Added::Node(role) = this.added else {
                    return;
                };

                Compare::open_instead(network.clone(), role, joining.clone(), window, cx);
            },
        )
        .detach();
        cx.observe(&network, |this, network, cx| {
            let is_open = matches!(this.invitation, Invitation::Open { .. });
            if is_open && *network.read(cx).link() != Link::Connected {
                let lost = "The connection to Mycelium Runtime was lost, and the code with it";
                this.invitation = Invitation::Over(lost.into());
                cx.notify();
            }
        })
        .detach();
        let address = cx.new(|cx| InputState::new(window, cx));
        cx.observe(&address, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            network,
            added: Added::Node(role),
            invitation: Invitation::Asking,
            invitations: 0,
            warning,
            address,
            address_error: None,
        };
        this.invite(cx);
        this
    }

    fn invite(&mut self, cx: &mut Context<Self>) {
        self.invitation = Invitation::Asking;
        self.invitations += 1;
        let number = self.invitations;
        let answer = self.network.read(cx).request(Command::Invite);
        cx.spawn(async move |this, cx| {
            let invitation = match answer.await {
                Ok(Reply::Invitation { code, expires_at }) => Invitation::Open {
                    code,
                    until: expires_at,
                    is_copied: false,
                },
                Ok(_) => return,
                Err(error) => Invitation::Over(error.to_string().into()),
            };
            let left = match &invitation {
                Invitation::Open { until, .. } => {
                    let now = now().timestamp().as_millisecond();
                    until.0.saturating_sub(now.unsigned_abs())
                }
                Invitation::Asking | Invitation::Over(_) => 0,
            };
            let is_open = matches!(invitation, Invitation::Open { .. });
            let shown = this.update(cx, |this, cx| {
                if this.invitations == number {
                    this.invitation = invitation;
                    cx.notify();
                }
            });
            if shown.is_err() || !is_open {
                return;
            }

            let expiry = cx.background_executor().timer(Duration::from_millis(left));
            expiry.await;
            let _ = this.update(cx, |this, cx| {
                let is_open = matches!(this.invitation, Invitation::Open { .. });
                if this.invitations == number && is_open {
                    this.invitation = Invitation::Over("The code has expired".into());
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// What was typed, as the address of a relay.
    fn typed_address(&self, cx: &App) -> Option<String> {
        let typed = self.address.read(cx).value().trim().to_owned();
        if typed.is_empty() {
            return None;
        }

        Some(if typed.contains("://") {
            typed
        } else {
            format!("https://{typed}")
        })
    }

    fn add_relay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.added != Added::Relay {
            return;
        }

        let relays = self.network.read(cx).relays();
        let is_known = |address: &String| {
            let mut known = relays.addresses.iter();
            known.any(|known| host(known) == host(address))
        };
        let address = match self.typed_address(cx) {
            None => Err("Enter the address of the relay, such as relay.example.com"),
            Some(address) if is_known(&address) => Err("This relay is already in the network"),
            Some(address) => Ok(address),
        };
        match address {
            Ok(address) => {
                let add = move |network: &Network| {
                    let mut relays = network.relays();
                    if !relays.addresses.contains(&address) {
                        relays.addresses.push(address.clone());
                    }

                    Some(vec![set(relays_id(), &relays)])
                };
                self.network.update(cx, |network, cx| network.save(add, cx));
                window.close_dialog(cx);
            }
            Err(error) => {
                self.address_error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn node(&self, role: NodeRole, cx: &mut Context<Self>) -> Div {
        let colours = *palette(cx);
        let reads_keys = "A control plane node can read every saved key, for every group. Only use a machine you fully trust.";
        let trust = (role == NodeRole::ControlPlane).then(|| {
            div()
                .h_flex()
                .items_start()
                .gap(px(7.))
                .child(
                    icon(icons::WARNING)
                        .size_4()
                        .flex_none()
                        .mt(px(1.))
                        .text_color(colours.warning),
                )
                .child(div().min_w_0().child(reads_keys))
        });
        let content = div().v_flex().gap_4().children(trust).children(
            self.warning
                .clone()
                .map(|text| problem("last-join", text, cx)),
        );
        match &self.invitation {
            Invitation::Asking => content.child(state(
                icons::BACKUP,
                colours.muted,
                "Getting a code for the machine",
            )),
            Invitation::Open {
                code: key,
                until,
                is_copied,
            } if role == NodeRole::Viewer => content
                .child(self.for_phone(key, *is_copied, cx))
                .child(waiting("phone", *until, cx)),
            Invitation::Open {
                code: key, until, ..
            } => content
                .child(field(
                    "Run this on the new machine",
                    code("command to install", install_command(role), cx),
                    cx,
                ))
                .child(field(
                    "Or this, if Mycelium Runtime is installed there",
                    code("command", join_command(role).to_owned(), cx),
                    cx,
                ))
                .child(field(
                    "Enter this code when it asks",
                    code("code", key.clone(), cx),
                    cx,
                ))
                .child(waiting("machine", *until, cx)),
            Invitation::Over(reason) => content
                .child(problem("invitation", reason.clone(), cx))
                .child(
                    div().flex().child(
                        quiet_button("new-code", "Get a new code", cx)
                            .on_click(cx.listener(|this, _, _, cx| this.invite(cx))),
                    ),
                ),
        }
    }

    /// The code as a picture. The name of this computer is on a second line of
    /// it, because joining does not tell the phone.
    fn for_phone(&self, code: &str, is_copied: bool, cx: &mut Context<Self>) -> Div {
        let computer = self.network.read(cx).this_machine();
        let text = match computer {
            Some(computer) => format!("{code}\n{}", computer.name),
            None => code.to_owned(),
        };
        let picture = qr_code(&text).map(|picture| {
            let picture = div()
                .p_4()
                .rounded(px(12.))
                .bg(white())
                .child(icon(&picture).size(px(224.)).text_color(black()));
            let picture = spoken(picture, "qr-code", Role::Image, "QR code");
            let label = "Scan this with Chats on the phone";
            field(label, div().flex().child(picture), cx)
        });
        let code = code.to_owned();
        let copy = quiet_button("copy-code", "Copy the code instead", cx)
            .icon(icon(if is_copied { icons::CHECK } else { icons::COPY }))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                if let Invitation::Open { is_copied, .. } = &mut this.invitation {
                    *is_copied = true;
                }

                cx.notify();
            }));

        div()
            .v_flex()
            .gap_4()
            .children(picture)
            .child(div().flex().child(copy))
    }
}

fn waiting(what: &str, until: Timestamp, cx: &App) -> Div {
    let within = match appearance(cx).times {
        Times::Relative => format!("for {}", distance(until.0, &now())),
        Times::Absolute => format!("until {}", absolute(until.0, &now())),
    };
    state(
        icons::BACKUP,
        palette(cx).muted,
        format!("Waiting for the {what}. The code works once, {within}."),
    )
}

/// `None` if the text is too long for one.
fn qr_code(text: &str) -> Option<Vec<u8>> {
    let code = QrCode::new(text).ok()?;
    let width = code.width();
    let mut dots = String::new();
    for (place, dot) in code.to_colors().into_iter().enumerate() {
        if dot == qrcode::Color::Dark {
            dots += &format!("M{} {}h1v1h-1z", place % width, place / width);
        }
    }

    let picture = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {width}" shape-rendering="crispEdges"><path d="{dots}"/></svg>"#
    );
    Some(picture.into_bytes())
}

/// Installs Runtime on a machine that has none, and then asks for the code itself.
fn install_command(role: NodeRole) -> String {
    let joins = match role {
        NodeRole::Arbiter => "arbiter join",
        NodeRole::ControlPlane | NodeRole::Worker | NodeRole::Viewer => "join",
    };
    format!(
        "curl -fsSL https://raw.githubusercontent.com/mycelium-app/mycelium-next/main/install.sh | sh -s -- {joins}"
    )
}

/// Asks for the code itself, because other people on that machine can see the
/// arguments of a command.
const fn join_command(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Arbiter => {
            "runtime_arbiter --folder arbiter join && runtime_arbiter --folder arbiter run"
        }
        NodeRole::ControlPlane | NodeRole::Worker | NodeRole::Viewer => "runtime_server join",
    }
}

impl Render for AddNode {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let choose = move |added, window: &mut Window, cx: &mut App| {
            view.update(cx, |this, cx| {
                this.added = added;
                this.address_error = None;
                if added == Added::Relay {
                    let address = this.address.clone();
                    address.update(cx, |address, cx| address.focus(window, cx));
                }

                cx.notify();
            });
        };
        let roles = segments("Role", &ADDED, self.added, None, true, choose, cx);
        let content = match self.added {
            Added::Node(role) => self.node(role, cx),
            Added::Relay => text_field(
                "Address your nodes will use",
                &self.address,
                self.address_error.as_ref(),
                cx,
            ),
        };
        let is_relay = self.added == Added::Relay;
        let buttons = if is_relay {
            let add = main_button("add-relay", "Add relay", cx)
                .on_click(cx.listener(|this, _, window, cx| this.add_relay(window, cx)));
            dialog_footer(add, cx)
        } else {
            footer().mt(px(2.)).child(
                quiet_button("cancel", "Cancel", cx)
                    .on_click(|_, window, cx| window.close_dialog(cx)),
            )
        };
        div()
            .v_flex()
            .gap(px(14.))
            .child(field("Role", roles, cx))
            .child(content)
            .child(buttons)
    }
}

/// Shows the pictures of a machine that wants to join.
struct Compare {
    network: Entity<Network>,
    role: NodeRole,
    joining: Joining,
    name: Entity<InputState>,
    name_error: Option<SharedString>,
    error: Option<SharedString>,
    is_waiting: bool,
}

impl Compare {
    /// Takes the place of the dialog that is open.
    fn open_instead(
        network: Entity<Network>,
        role: NodeRole,
        joining: Joining,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| {
            let title = match &joining.name {
                Some(name) => format!("Do these match the ones on {name}?"),
                None => "Do these match the ones on the new machine?".to_owned(),
            };
            let view = cx.new(|cx| Self::new(network, role, joining, window, cx));
            DialogTitle::from(title)
                .form()
                .width(WIDE_DIALOG)
                .open(view, |_, _| {}, window, cx);
        });
    }

    fn new(
        network: Entity<Network>,
        role: NodeRole,
        joining: Joining,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe_in(
            &network,
            window,
            |this, network, joining: &Joining, window, cx| {
                Self::open_instead(network.clone(), this.role, joining.clone(), window, cx);
            },
        )
        .detach();
        Self {
            network,
            role,
            joining,
            name: cx.new(|cx| InputState::new(window, cx)),
            name_error: None,
            error: None,
            is_waiting: false,
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.name.read(cx).value().trim().to_owned();
        let name = self.joining.name.clone().unwrap_or(typed);
        cx.notify();
        if name.is_empty() {
            self.name_error = Some("Enter a name for the machine".into());
            return;
        }

        self.name_error = None;
        self.error = None;
        self.is_waiting = true;
        let answer = self.network.read(cx).request(Command::ConfirmMachine {
            machine: self.joining.machine.clone(),
            name,
            role: self.role,
        });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(_) => {
                    this.network.update(cx, |network, cx| network.refresh(cx));
                    window.close_dialog(cx);
                }
                Err(error) => {
                    this.is_waiting = false;
                    this.error = Some(error.to_string().into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refuse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (network, role) = (self.network.clone(), self.role);
        window.close_dialog(cx);
        window.defer(cx, move |window, cx| {
            let warning = "Someone may be in between. Try again with the new code";
            AddNode::open_with(network, role, Some(warning.into()), window, cx);
        });
    }
}

impl Render for Compare {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let role = role_name(self.role).to_lowercase();
        let article = if self.role == NodeRole::Arbiter {
            "an"
        } else {
            "a"
        };
        let who = match &self.joining.name {
            Some(name) => format!("{name}, joining as {article} {role}"),
            None => format!("Joining as {article} {role}"),
        };
        let name = self.joining.name.is_none().then(|| {
            text_field(
                "Name of the machine",
                &self.name,
                self.name_error.as_ref(),
                cx,
            )
        });
        let same = main_button("match", "They match", cx)
            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(state(icons::MACHINE, colours.text, who))
            .children(name)
            .child(pictures_to_compare(&self.joining.pictures, cx))
            .children(self.error.clone().map(|error| problem("join", error, cx)))
            .child(
                footer()
                    .mt(px(2.))
                    .child(
                        quiet_button("no-match", "They don't match", cx)
                            .on_click(cx.listener(|this, _, window, cx| this.refuse(window, cx))),
                    )
                    .child(busy(same, self.is_waiting)),
            )
    }
}

pub fn role_name(role: NodeRole) -> &'static str {
    match role {
        NodeRole::ControlPlane => "Control plane",
        NodeRole::Arbiter => "Arbiter",
        NodeRole::Worker => "Worker",
        NodeRole::Viewer => "Viewer",
    }
}

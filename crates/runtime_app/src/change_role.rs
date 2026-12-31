//! Asks before a node gets another role.

use gpui_kit::{
    component::{StyledExt, WindowExt},
    *,
};
use runtime_protocol::{
    id::MachineId,
    settings::{Machine, Role as NodeRole, SettingId},
};
use ui_appearance::{dialog_footer, main_button, palette, spoken};

use crate::{
    network::{Network, Refused},
    widgets::{DialogTitle, is_closing},
};

pub struct ChangeRole {
    network: Entity<Network>,
    machine: MachineId,
    role: NodeRole,
}

impl ChangeRole {
    /// Offers to make a node a worker or a control plane node. The only control plane
    /// node cannot become a worker, and the person hears why.
    pub fn open(
        network: Entity<Network>,
        machine: MachineId,
        role: NodeRole,
        window: &mut Window,
        cx: &mut App,
    ) {
        let known = network.read(cx);
        let Some(Machine { name, .. }) = known.machine(&machine) else {
            return;
        };

        let is_worker = role == NodeRole::Worker;
        if is_worker && known.machines_with(NodeRole::ControlPlane) == [name.as_str()] {
            network.update(cx, |_, cx| {
                cx.emit(Refused {
                    title: format!("{name} is the only control plane node"),
                    message: "Add another control plane node first".to_owned(),
                    again: None,
                });
            });
            return;
        }

        let title = if is_worker {
            format!("Make {name} a worker?")
        } else {
            format!("Make {name} a control plane node?")
        };
        let view = cx.new(|_| Self {
            network,
            machine,
            role,
        });
        let form = DialogTitle::from(title).form();
        form.open(view, |_, _| {}, window, cx);
    }

    fn save(&self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        window.close_dialog(cx);
        let role = self.role;
        let change = move |machine: &mut Machine| machine.role = role;
        let setting = SettingId::Machine(self.machine.clone());
        self.network
            .update(cx, |network, cx| network.change(setting, change, cx));
    }
}

impl Render for ChangeRole {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (consequence, action) = if self.role == NodeRole::Worker {
            (
                "Its chats and logins stay. It no longer keeps the network’s settings and keys.",
                "Make it a worker",
            )
        } else {
            (
                "A control plane node can read every saved key, for every group. Only use a machine you fully trust.",
                "Make it a control plane node",
            )
        };
        let text = div().text_color(palette(cx).soft).child(consequence);
        let save = main_button("save", action, cx)
            .on_click(cx.listener(|this, _, window, cx| this.save(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(spoken(text, "consequence", Role::Note, consequence))
            .child(dialog_footer(save, cx))
    }
}

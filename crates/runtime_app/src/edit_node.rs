//! Changes the name, the icon and the colour of a node.

use std::rc::Rc;

use gpui_kit::{
    component::{StyledExt, input::InputState},
    *,
};
use runtime_protocol::{
    id::MachineId,
    node_looks::{NodeLook, NodeLooks},
    settings::{Machine, SettingId},
};
use ui_appearance::{dialog_footer, main_button, text_field};

use crate::{
    looks::Looks,
    network::{Changes, Edit, Network, set},
    origin::Origin,
    storage_form::typed,
    widgets::{DialogTitle, is_closing},
};

pub struct EditNode {
    origin: Entity<Origin>,
    node: MachineId,
    /// As it was when the form was opened.
    known_as: String,
    name: Entity<InputState>,
    error: Option<SharedString>,
    shown: Looks,
    looks: Looks,
}

impl EditNode {
    /// Opens nothing if the node was removed.
    pub fn open(network: Entity<Network>, node: MachineId, window: &mut Window, cx: &mut App) {
        let known = network.read(cx);
        let Some(Machine { name, .. }) = known.machine(&node) else {
            return;
        };

        let NodeLook { icon, colour } = known.node_look(&node);
        let looks = Looks::of_node(&icon, &colour);
        let again = (network.clone(), node.clone());
        let load = move |window: &mut Window, cx: &mut App| {
            let (network, node) = again.clone();
            Self::open(network, node, window, cx);
        };
        let origin = Origin::new(&network, load, cx);
        let view = cx.new(|cx| Self {
            origin,
            node,
            name: cx.new(|cx| InputState::new(window, cx).default_value(name.clone())),
            known_as: name,
            error: None,
            shown: looks,
            looks,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = view.clone();
        let title = format!("Edit {}", view.read(cx).known_as);
        DialogTitle::from(title).form().open(
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        let name = typed(&self.name, cx);
        if name.is_empty() {
            self.error = Some("Enter a name for the machine".into());
            cx.notify();
            return;
        }

        let name = (name != self.known_as).then_some(name);
        let look = (self.looks != self.shown).then(|| NodeLook {
            icon: self.looks.icon.to_owned(),
            colour: self.looks.colour.to_owned(),
        });
        let edit = editing(self.node.clone(), name, look);
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, edit, show, window, cx);
    }
}

impl Render for EditNode {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let save = main_button("save", "Save", cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(text_field("Name", &self.name, self.error.as_ref(), cx))
            .children(self.looks.fields(|form: &mut Self| &mut form.looks, cx))
            .children(self.origin.read(cx).problem(cx))
            .child(dialog_footer(self.origin.read(cx).button(save, cx), cx))
    }
}

/// Saves only what is given, and nothing if the node was removed.
fn editing(node: MachineId, name: Option<String>, look: Option<NodeLook>) -> Edit {
    Rc::new(move |network| {
        let setting = SettingId::Machine(node.clone());
        let mut machine: Machine = network.setting(&setting)?;
        let mut changes = Changes::new();
        if let Some(name) = &name {
            machine.name.clone_from(name);
            changes.push(set(setting, &machine));
        }

        if let Some(look) = &look {
            let mut looks = network.node_looks();
            looks.0.insert(node.clone(), look.clone());
            changes.push(set(NodeLooks::setting_id(), &looks));
        }

        Some(changes)
    })
}

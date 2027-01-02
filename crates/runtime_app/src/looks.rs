//! The icon and colour of a group or a node, and the fields that choose them.

use gpui_kit::{
    component::{
        Icon, Selectable, StyledExt,
        button::{Button, ButtonVariants},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{id::MachineId, node_looks::NodeLook};
use ui_appearance::{
    GROUP_COLOURS, GROUP_ICONS, NODE_ICONS, field, group_colour, group_icon, group_tile, node_icon,
    node_symbol, node_tile, palette,
};

use crate::{
    icons::{self, icon},
    network::Network,
};

/// The tick on a colour, which is light in both themes.
const ON_DOT: u32 = 0x17181c;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Of {
    Group,
    Node,
}

/// What is chosen in a form.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Looks {
    of: Of,
    pub icon: &'static str,
    pub colour: &'static str,
}

impl Looks {
    /// The first icon and colour stand for those that are not known.
    pub fn of_group(icon: &str, colour: &str) -> Self {
        Self {
            of: Of::Group,
            icon: known(&GROUP_ICONS, icon).unwrap_or(GROUP_ICONS[0].0),
            colour: known(&GROUP_COLOURS, colour).unwrap_or(GROUP_COLOURS[0].0),
        }
    }

    /// A grey server stands for what is not known.
    pub fn of_node(icon: &str, colour: &str) -> Self {
        Self {
            of: Of::Node,
            icon: known(&NODE_ICONS, icon).unwrap_or("server"),
            colour: known(&GROUP_COLOURS, colour).unwrap_or("grey"),
        }
    }

    fn icons(self) -> [(&'static str, &'static str); 8] {
        match self.of {
            Of::Group => GROUP_ICONS,
            Of::Node => NODE_ICONS,
        }
    }

    fn picture(self, name: &str) -> Icon {
        match self.of {
            Of::Group => group_icon(name),
            Of::Node => node_icon(name),
        }
    }

    fn tile(self, cx: &App) -> AnyElement {
        let size = px(26.);
        match self.of {
            Of::Group => group_tile(self.icon, self.colour, size, cx).into_any_element(),
            Of::Node => node_tile(self.icon, self.colour, size, cx).into_any_element(),
        }
    }

    /// The fields for a form that keeps its choice in what `chosen_in` gives.
    pub fn fields<V: 'static>(
        self,
        chosen_in: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) -> [Div; 2] {
        let colours = *palette(cx);
        let box_of = |id: &'static str, label: &'static str, chosen: bool| {
            Button::new(id)
                .ghost()
                .size(px(36.))
                .selected(chosen)
                .accessibility_label(label)
                .tooltip(label)
                .when(chosen, |this| this.bg(colours.selected))
        };
        let pictures = self.icons().map(|(id, label)| {
            let chosen = self.icon == id;
            let picture = if chosen {
                self.tile(cx)
            } else {
                self.picture(id).size_4().into_any_element()
            };
            box_of(id, label, chosen)
                .when(!chosen, |this| this.bg(colours.dialog_button))
                .child(picture)
                .on_click(cx.listener(move |this, _, _, cx| {
                    chosen_in(this).icon = id;
                    cx.notify();
                }))
        });
        let dots = GROUP_COLOURS.map(|(id, label)| {
            let chosen = self.colour == id;
            let mark = icon(icons::CHECK).size_4().text_color(rgb(ON_DOT));
            box_of(id, label, chosen)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded_full()
                        .bg(group_colour(id))
                        .when(chosen, |this| this.child(mark)),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    chosen_in(this).colour = id;
                    cx.notify();
                }))
        });
        let line = || div().h_flex().flex_wrap().gap(px(6.));
        [
            field("Icon", line().children(pictures), cx),
            field("Colour", line().children(dots), cx),
        ]
    }
}

fn known(names: &[(&'static str, &'static str)], name: &str) -> Option<&'static str> {
    let mut names = names.iter();
    names
        .find(|(known, _)| *known == name)
        .map(|(known, _)| *known)
}

/// The icon of a node in its colour, for a row or a menu.
pub fn symbol_of(network: &Network, node: &MachineId, cx: &App) -> Icon {
    let NodeLook { icon, colour } = network.node_look(node);
    node_symbol(&icon, &colour, cx)
}

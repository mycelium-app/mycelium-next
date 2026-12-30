//! The network's own relays, and the order in which connections try them.

use std::rc::Rc;

use gpui_kit::{
    component::{
        StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::settings::Relays;

use ui_appearance::palette;

use crate::{
    icons::{self, icon},
    network::{Network, relays_id, set},
    origin::Origin,
    theme,
    widgets::{
        DIALOG_WIDTH, cancel, confirm, dialog_footer, is_closing, more, open_dialog, state, switch,
    },
};

/// An address as people know it, without what every address has.
pub fn host(address: &str) -> &str {
    let host = address.split_once("://").map_or(address, |(_, host)| host);
    host.trim_end_matches('/')
}

/// Whether this machine reaches the relay. Nothing until Runtime has said.
pub fn relay_state(network: &Network, address: &str, cx: &App) -> Option<Div> {
    let colours = *palette(cx);
    let reaches = network.reaches_relay(address)?;
    Some(if reaches {
        state(icons::CHECK, colours.good, "Online")
    } else {
        state(icons::OFFLINE, colours.muted, "Can't be reached")
    })
}

pub fn confirm_remove(
    network: Entity<Network>,
    address: String,
    window: &mut Window,
    cx: &mut App,
    removed: impl Fn(&mut App) + 'static,
) {
    let name = host(&address).to_owned();
    confirm(
        format!("Remove {name}?"),
        "Connections through it move to the next one in the connection order.".to_owned(),
        format!("Remove {name}"),
        window,
        cx,
        move |cx| {
            let address = address.clone();
            let remove = move |network: &Network| {
                let mut relays = network.relays();
                relays.addresses.retain(|known| *known != address);
                Some(vec![set(relays_id(), &relays)])
            };
            network.update(cx, |network, cx| network.save(remove, cx));
            removed(cx);
        },
    );
}

/// Moves the item at `from` to `to`, and those between them up or down.
pub fn reorder<T>(items: &mut Vec<T>, from: usize, to: usize) {
    if from < items.len() && to < items.len() {
        let item = items.remove(from);
        items.insert(to, item);
    }
}

/// What was chosen, without the relays that were removed since the form opened,
/// and with those that were added since at the end.
fn reordered(now: &Relays, before: &Relays, chosen: &Relays) -> Relays {
    let kept = chosen.addresses.iter();
    let kept = kept.filter(|address| now.addresses.contains(address));
    let new = now.addresses.iter();
    let new = new.filter(|address| !before.addresses.contains(address));
    Relays {
        addresses: kept.chain(new).cloned().collect(),
        use_public: chosen.use_public,
    }
}

pub struct ConnectionOrder {
    network: Entity<Network>,
    origin: Entity<Origin>,
    /// As they were when the form opened.
    before: Relays,
    relays: Relays,
}

#[derive(Clone)]
struct Dragged {
    place: usize,
    name: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(colours.selected)
            .text_size(theme::text_size(cx))
            .text_color(colours.text)
            .child(self.name.clone())
    }
}

impl ConnectionOrder {
    pub fn open(network: Entity<Network>, window: &mut Window, cx: &mut App) {
        let relays = network.read(cx).relays();
        let again = network.clone();
        let load = move |window: &mut Window, cx: &mut App| Self::open(again.clone(), window, cx);
        let origin = Origin::new(&network, load, cx);
        let view = cx.new(|_| Self {
            network,
            origin,
            before: relays.clone(),
            relays,
        });
        Self::show(view, window, cx);
    }

    fn show(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = view.clone();
        open_dialog(
            "Connection order",
            DIALOG_WIDTH,
            view,
            move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
            |_| {},
            window,
            cx,
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if is_closing(window, cx) {
            return;
        }

        if self.relays == self.before {
            window.close_dialog(cx);
            return;
        }

        let (before, chosen) = (self.before.clone(), self.relays.clone());
        let order = Rc::new(move |network: &Network| {
            let relays = reordered(&network.relays(), &before, &chosen);
            Some(vec![set(relays_id(), &relays)])
        });
        let view = cx.entity();
        let show = move |window: &mut Window, cx: &mut App| Self::show(view, window, cx);
        Origin::save(&self.origin, order, show, window, cx);
    }

    fn change(&mut self, change: impl FnOnce(&mut Vec<String>), cx: &mut Context<Self>) {
        change(&mut self.relays.addresses);
        cx.notify();
    }

    fn relay(&self, place: usize, cx: &mut Context<Self>) -> AnyElement {
        let colours = *palette(cx);
        let address = &self.relays.addresses[place];
        let name = SharedString::from(host(address).to_owned());
        let dragged = Dragged {
            place,
            name: name.clone(),
        };
        let grip = div()
            .id(("grip", place))
            .cursor_grab()
            .child(icon(icons::GRIP).size_4())
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
        let view = cx.entity();
        let last = self.relays.addresses.len() - 1;
        let menu = more(("more-relay", place), &name).dropdown_menu(move |menu, _, _| {
            let item =
                |picture: &[u8], label: &'static str, change: fn(&mut Vec<String>, usize)| {
                    let view = view.clone();
                    PopupMenuItem::new(label)
                        .icon(icon(picture))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |this, cx| {
                                this.change(|relays| change(relays, place), cx)
                            });
                        })
                };
            menu.when(place > 0, |menu| {
                menu.item(item(icons::UP, "Move up", |relays, place| {
                    reorder(relays, place, place - 1);
                }))
            })
            .when(place < last, |menu| {
                menu.item(item(icons::DOWN, "Move down", |relays, place| {
                    reorder(relays, place, place + 1);
                }))
            })
            .item(
                item(icons::CLOSE, "Remove", |relays, place| {
                    relays.remove(place);
                })
                .danger(),
            )
        });
        let state = relay_state(self.network.read(cx), address, cx);
        line(place + 2, name, grip, state, menu, cx)
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(colours.selected))
            .on_drop(cx.listener(move |this, dragged: &Dragged, _, cx| {
                let from = dragged.place;
                this.change(|relays| reorder(relays, from, place), cx);
            }))
            .into_any_element()
    }
}

/// One way to connect, with its place in the order.
fn line(
    number: usize,
    name: impl Into<SharedString>,
    grip: impl IntoElement,
    state: Option<Div>,
    action: impl IntoElement,
    cx: &App,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    let colours = *palette(cx);
    let name = name.into();
    div()
        .id(("connection", number))
        .test_support()
        .role(Role::ListItem)
        .aria_label(SharedString::from(format!("{number}, {name}")))
        .h_flex()
        .gap(px(10.))
        .min_h(ui_appearance::row(px(44.), cx))
        .rounded_md()
        .child(
            div()
                .w(ui_appearance::text(px(22.), cx))
                .flex_none()
                .text_right()
                .text_color(colours.muted)
                .child(number.to_string()),
        )
        .child(
            div()
                .w_4()
                .flex_none()
                .text_color(colours.muted)
                .child(grip),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(name),
        )
        .child(
            div()
                .w(ui_appearance::text(px(120.), cx))
                .flex_none()
                .children(state),
        )
        .child(
            div()
                .flex()
                .w(px(40.))
                .flex_none()
                .justify_end()
                .child(action),
        )
}

impl Render for ConnectionOrder {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let locked = || icon(icons::POLICIES).size_4();
        let fixed = |text: &'static str| Some(div().text_color(colours.muted).child(text));
        let relays: Vec<_> = (0..self.relays.addresses.len())
            .map(|place| self.relay(place, cx))
            .collect();
        let last = relays.len() + 2;
        let public = switch("public-relays", "Use public relays", self.relays.use_public)
            .on_change(cx.listener(|this, use_public: &bool, _, cx| {
                this.relays.use_public = *use_public;
                cx.notify();
            }));
        let save = Button::new("save")
            .primary()
            .label("Save")
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .v_flex()
            .gap_4()
            .child(
                div()
                    .id("connections")
                    .role(Role::List)
                    .aria_label("Connection order")
                    .v_flex()
                    .child(line(
                        1,
                        "Direct",
                        locked(),
                        fixed("Always first"),
                        div(),
                        cx,
                    ))
                    .children(relays)
                    .child(line(
                        last,
                        "Public relays",
                        locked(),
                        fixed("Always last"),
                        public,
                        cx,
                    )),
            )
            .children(self.origin.read(cx).problem(cx))
            .child(
                dialog_footer()
                    .child(cancel(cx))
                    .child(self.origin.read(cx).button(save)),
            )
    }
}

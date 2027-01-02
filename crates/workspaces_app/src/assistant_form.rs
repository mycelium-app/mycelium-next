//! The form for a new assistant, and the dialog that changes one.

use gpui_kit::{
    component::{
        Icon, StyledExt, WindowExt,
        button::{Button, ButtonVariants},
        input::{InputEvent, InputState, TextareaState},
        popover::Popover,
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{GroupId, MachineId, RouteId};
use ui_appearance::{
    FormDialog, GROUP_COLOURS, GROUP_ICONS, dialog_footer, field, footer, group_colour, group_icon,
    node_icon, palette,
};
use ui_chat::{
    chats::{Chats, Membership},
    network::Network,
    touch,
};
use workspaces_protocol::{
    message::{AssistantLook, What},
    record::{Assistant, AssistantId},
};

use crate::{
    controls::{TextBox, main_button, quiet_button, select, text_field},
    icons::{self, icon},
    menu::{pick, pick_pictured},
    servers::{Servers, running_machines},
    widgets::{assistant_picture, symbol},
};

/// The person is done with a new assistant, which they may have made.
pub struct Left(pub Option<AssistantId>);

pub struct AssistantForm {
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    name: Entity<InputState>,
    name_problem: Option<SharedString>,
    look: Entity<Look>,
    /// `None` is the first group.
    group: Option<Option<GroupId>>,
    /// `None` is the route that the group starts with.
    route: Option<RouteId>,
    machine: Option<MachineId>,
    of: Of,
}

enum Of {
    New {
        instructions: Entity<TextareaState>,
    },
    Known {
        assistant: AssistantId,
        /// Its route and its machine count only until then.
        has_started: bool,
    },
}

impl EventEmitter<Left> for AssistantForm {}

impl AssistantForm {
    /// `group` is the one that the person looks at. `None` is all of them.
    pub fn new(
        chats: Entity<Chats>,
        servers: Entity<Servers>,
        group: Option<Option<GroupId>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        name.update(cx, |input, cx| input.focus(window, cx));
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        })
        .detach();
        let instructions = cx.new(|cx| TextareaState::new(window, cx));
        let look = cx.new(|_| Look {
            icon: "star".to_owned(),
            colour: "blue".to_owned(),
        });
        cx.observe(&look, |_, _, cx| cx.notify()).detach();
        Self {
            chats,
            servers,
            name,
            name_problem: None,
            look,
            group,
            route: None,
            machine: None,
            of: Of::New { instructions },
        }
    }

    fn network<'a>(&self, cx: &'a App) -> Option<&'a Network> {
        match self.chats.read(cx).network() {
            Membership::In(network) => Some(network),
            Membership::Unknown | Membership::Alone => None,
        }
    }

    fn group(&self, cx: &App) -> Option<GroupId> {
        self.group.unwrap_or_else(|| {
            let groups = self.network(cx).map(Network::groups);
            let (first, _) = groups?.first()?;
            *first
        })
    }

    fn route(&self, cx: &App) -> Option<RouteId> {
        let default = self.network(cx)?.default_route(self.group(cx));
        self.route.or(default)
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            self.name_problem = Some("Enter a name".into());
            self.name.update(cx, |input, cx| input.focus(window, cx));
            cx.notify();
            return;
        }

        let group = self.group(cx);
        let look = self.look.read(cx);
        let look = AssistantLook {
            name,
            icon: look.icon.clone(),
            colour: look.colour.clone(),
            route: self.route(cx),
            machine: self.machine.clone(),
        };
        let (assistant, instructions) = match &self.of {
            Of::New { instructions } => {
                let text = instructions.read(cx).value().trim().to_owned();
                (AssistantId::generate(), text)
            }
            Of::Known { assistant, .. } => {
                if !window.has_active_dialog(cx) {
                    return;
                }

                window.close_dialog(cx);
                (*assistant, String::new())
            }
        };
        self.servers.update(cx, |servers, cx| {
            servers.change(group, What::SaveAssistant { assistant, look }, cx);
            if !instructions.is_empty() {
                let text = instructions;
                servers.change(group, What::SaveInstructions { assistant, text }, cx);
            }
        });
        cx.emit(Left(Some(assistant)));
    }

    fn choose_group(&mut self, group: Option<GroupId>, cx: &mut Context<Self>) {
        if self.group(cx) != group {
            self.group = Some(group);
            self.route = None;
            self.machine = None;
            cx.notify();
        }
    }

    fn groups(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let network = self.network(cx)?;
        let chosen = self.group(cx);
        let group = network.group(chosen)?;
        let button = select(
            "group",
            "Group",
            Some(symbol(Some((chosen, group)), px(16.), cx)),
            group.name.clone(),
            cx,
        );
        let options: Vec<(SharedString, Option<GroupId>, bool)> = network
            .groups()
            .iter()
            .map(|(id, group)| (group.name.clone().into(), *id, *id == chosen))
            .collect();
        let this = cx.entity();
        let groups = pick("Group", button, options, move |group, _, cx| {
            this.update(cx, |this, cx| this.choose_group(group, cx));
        });
        Some(groups.into_any_element())
    }

    fn routes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let network = self.network(cx)?;
        let routes = network.routes_of(self.group(cx));
        let chosen = self.route(cx);
        let options: Vec<(SharedString, RouteId, bool)> = routes
            .into_iter()
            .map(|(id, route)| {
                let is_chosen = chosen == Some(id);
                (route.name.clone().into(), id, is_chosen)
            })
            .collect();
        if options.is_empty() {
            return None;
        }

        let name = options.iter().find(|(_, id, _)| Some(*id) == chosen);
        let name = name.map_or_else(|| "Choose a route".into(), |(name, _, _)| name.clone());
        let button = select("route", "Route", Some(icon(icons::ROUTE)), name, cx);
        let this = cx.entity();
        let routes = pick("Route", button, options, move |route, _, cx| {
            this.update(cx, |this, cx| {
                this.route = Some(route);
                cx.notify();
            });
        });
        Some(routes.into_any_element())
    }

    fn machines(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let group = self.network(cx)?.group(self.group(cx));
        let machines = running_machines(self.chats.read(cx))
            .filter(|machine| group.is_none_or(|group| group.machines.contains(&machine.machine)));
        let chosen = self.machine.clone();
        let chats = self.chats.read(cx);
        let mut options: Vec<(Option<Icon>, SharedString, Option<MachineId>, bool)> = machines
            .map(|machine| {
                let picture = chats.machine_symbol(&machine.machine, cx);
                let id = Some(machine.machine.clone());
                (
                    Some(picture),
                    machine.name.clone().into(),
                    id.clone(),
                    id == chosen,
                )
            })
            .collect();
        options.sort_by_key(|(_, name, _, _)| name.to_lowercase());
        options.insert(0, (None, "Any".into(), None, chosen.is_none()));
        let picture = match &self.machine {
            Some(machine) => chats.machine_symbol(machine, cx),
            None => node_icon("server"),
        };
        let name = match &self.machine {
            Some(machine) => {
                let name = self.chats.read(cx).machine_name(machine);
                name.unwrap_or("Unknown machine").to_owned()
            }
            None => "Any".to_owned(),
        };
        let button = select("machine", "Machine", Some(picture), name, cx);
        let this = cx.entity();
        let machines = pick_pictured("Machine", button, options, move |machine, _, cx| {
            this.update(cx, |this, cx| {
                this.machine = machine;
                cx.notify();
            });
        });
        Some(machines.into_any_element())
    }

    /// The choices that there are, as wide as each other.
    fn choices(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (has_group, has_place) = match &self.of {
            Of::New { .. } => (true, true),
            Of::Known { has_started, .. } => (false, !has_started),
        };
        let group = has_group.then(|| self.groups(cx)).flatten();
        let route = has_place.then(|| self.routes(cx)).flatten();
        let machine = has_place.then(|| self.machines(cx)).flatten();
        let fields = [("Group", group), ("Route", route), ("Machine", machine)];
        let fields: Vec<_> = fields
            .into_iter()
            .filter_map(|(label, control)| {
                let field = field(label, control?, cx);
                Some(field.flex_1().flex_basis(px(150.)))
            })
            .collect();
        (!fields.is_empty()).then(|| div().flex().flex_wrap().gap(px(10.)).children(fields))
    }
}

/// Changes the assistant in a dialog.
pub fn open_edit(
    chats: Entity<Chats>,
    servers: Entity<Servers>,
    group: Option<GroupId>,
    assistant: AssistantId,
    known: &Assistant,
    window: &mut Window,
    cx: &mut App,
) {
    let known = known.clone();
    let has_started = chats.read(cx).summary(known.chat(assistant)).is_some();
    let name = cx.new(|cx| InputState::new(window, cx).default_value(known.name));
    name.update(cx, |input, cx| input.focus(window, cx));
    let look = cx.new(|_| Look {
        icon: known.icon,
        colour: known.colour,
    });
    let view = cx.new(|cx: &mut Context<AssistantForm>| {
        cx.observe(&look, |_, _, cx| cx.notify()).detach();
        AssistantForm {
            chats,
            servers,
            name,
            name_problem: None,
            look,
            group: Some(group),
            route: known.route,
            machine: known.machine,
            of: Of::Known {
                assistant,
                has_started,
            },
        }
    });
    let submit = view.clone();
    FormDialog::new("Edit assistant").open(
        view,
        move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
        window,
        cx,
    );
}

impl Render for AssistantForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let name = text_field("Name", &self.name, self.name_problem.as_ref(), cx);
        let head = div()
            .flex()
            .items_start()
            .gap_3()
            .child(
                div()
                    .flex_none()
                    .pt(px(21.))
                    .child(look_button(&self.look, cx)),
            )
            .child(name.flex_1());
        let instructions = match &self.of {
            Of::New { instructions } => {
                let input = TextBox::of_lines("Instructions", instructions, px(200.));
                Some(field("Instructions", input, cx))
            }
            Of::Known { .. } => None,
        };
        let submit = cx.listener(|this, _: &ClickEvent, window, cx| this.submit(window, cx));
        let footer = match &self.of {
            Of::New { .. } => footer()
                .mt(px(2.))
                .child(
                    quiet_button("cancel-assistant", "Cancel", cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Left(None)))),
                )
                .child(main_button("create-assistant", "Create assistant", cx).on_click(submit)),
            Of::Known { .. } => dialog_footer(
                main_button("save-assistant", "Save", cx).on_click(submit),
                cx,
            ),
        };
        div()
            .v_flex()
            .gap(px(14.))
            .child(head)
            .children(instructions)
            .children(self.choices(cx))
            .child(footer)
    }
}

/// The icon and the colour of an assistant.
struct Look {
    icon: String,
    colour: String,
}

fn look_button(look: &Entity<Look>, cx: &App) -> impl IntoElement + use<> {
    let shown = look.read(cx);
    let size = px(if touch::is_on(cx) { 48. } else { 40. });
    let picture = assistant_picture(&shown.icon, &shown.colour, size, cx);
    let look = look.clone();
    Popover::new("look")
        .anchor(Anchor::TopLeft)
        .trigger(
            Button::new("look-button")
                .ghost()
                .size(size)
                .p_0()
                .rounded(size * 0.5)
                .accessibility_label("Icon and colour")
                .tooltip("Icon and colour")
                .child(picture),
        )
        .content(move |_, _, _| look.clone())
}

impl Render for Look {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let button = |id: String, label: &'static str, is_chosen: bool| {
            Button::new(ElementId::Name(id.into()))
                .ghost()
                .size(px(32.))
                .accessibility_label(label)
                .tooltip(label)
                .toggled(is_chosen)
                .when(is_chosen, |this| this.bg(colours.selected))
        };
        let icons: Vec<_> = GROUP_ICONS
            .into_iter()
            .map(|(name, label)| {
                button(format!("icon-{name}"), label, self.icon == name)
                    .icon(group_icon(name).size(px(18.)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        name.clone_into(&mut this.icon);
                        cx.notify();
                    }))
            })
            .collect();
        let tones: Vec<_> = GROUP_COLOURS
            .into_iter()
            .map(|(name, label)| {
                let dot = div().size(px(18.)).rounded_full().bg(group_colour(name));
                button(format!("colour-{name}"), label, self.colour == name)
                    .child(dot)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        name.clone_into(&mut this.colour);
                        cx.notify();
                    }))
            })
            .collect();
        let group = |label: &'static str| {
            div()
                .id(label)
                .role(Role::Group)
                .aria_label(label)
                .h_flex()
                .gap(px(2.))
        };
        div()
            .v_flex()
            .gap_2()
            .child(group("Icon").children(icons))
            .child(group("Colour").children(tones))
    }
}

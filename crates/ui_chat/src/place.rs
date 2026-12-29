//! Where a chat runs and what it may do there, and the controls that change it.

use gpui_kit::{
    component::{
        ActiveTheme, Icon, IconName, Sizable, StyledExt,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    *,
};
use runtime_protocol::{
    command::MachineSummary,
    id::{ChatId, MachineId},
    settings::{LimitChoices, PlaceChoice},
};
use ui_appearance::palette;

use crate::{
    limits::{self, Choice},
    network::Sandbox,
    rows,
    view::{ChatView, two_part_item},
};

const ANY_MACHINE: &str = "Any machine";

/// What a person can choose for a chat, or for new ones, besides its route. Each
/// is a line in the route menu until it is changed, and then a control beside it.
#[derive(Clone)]
pub struct Setup {
    /// `None` for new chats.
    pub chat: Option<ChatId>,
    pub place: PlaceChoice,
    /// The name of the machine that it is to run on.
    pub machine: Option<String>,
    /// Those to choose from. `None` if the app has chosen one itself.
    pub machines: Option<Vec<MachineSummary>>,
    /// The name of its group.
    pub group: String,
    /// `None` while the kind of folder is not known.
    pub sandbox: Option<Sandbox>,
}

impl Setup {
    /// Adds what is not changed to the route menu.
    pub fn lines(
        &self,
        mut menu: PopupMenu,
        view: &Entity<ChatView>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        if self.machines.is_some() && self.machine.is_none() {
            let (setup, view) = (self.clone(), view.clone());
            let icon = Some(rows::icon(rows::MACHINE));
            let label = format!("Machine: {ANY_MACHINE}");
            menu = menu.submenu_with_icon(icon, label, window, cx, move |menu, _, _| {
                setup.machine_items(menu, &view)
            });
        }

        let Some(sandbox) = &self.sandbox else {
            return menu;
        };

        if !sandbox.is_changed() {
            let (setup, view) = (self.clone(), view.clone());
            let icon = Some(rows::icon(rows::SANDBOX));
            let label = format!("Sandbox: {}", sandbox.name());
            menu = menu.submenu_with_icon(icon, label, window, cx, move |menu, window, cx| {
                setup.sandbox_items(menu, &view, window, cx)
            });
        }

        match limits::web_search(&sandbox.limits, &sandbox.choices) {
            Some(web) if web.is_on == Some(true) => {
                menu.item(self.switch(&web, view).icon(rows::icon(rows::WEB)))
            }
            _ => menu,
        }
    }

    /// A control for each that is changed.
    pub fn controls(&self, view: &Entity<ChatView>, cx: &App) -> Vec<AnyElement> {
        let anchor = match self.chat {
            Some(_) => Anchor::BottomLeft,
            None => Anchor::TopLeft,
        };
        let control = |id: &'static str, icon: &[u8], name: &str| {
            Button::new(id)
                .ghost()
                .icon(rows::icon(icon))
                .label(name.to_owned())
        };
        let mut controls = Vec::new();
        let machine = self.machine.as_ref().filter(|_| self.machines.is_some());
        if let Some(name) = machine {
            let (setup, view) = (self.clone(), view.clone());
            let machine = control("machine", rows::MACHINE, name)
                .accessibility_label(format!("Machine: {name}"))
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(anchor, move |menu, _, _| {
                    setup.machine_items(menu, &view)
                });
            controls.push(machine.into_any_element());
        }

        let Some(sandbox) = &self.sandbox else {
            return controls;
        };

        if sandbox.is_changed() {
            let (setup, view) = (self.clone(), view.clone());
            let name = sandbox.name();
            let sandbox = control("sandbox", rows::SANDBOX, &name)
                .accessibility_label(format!("Sandbox: {name}"))
                .dropdown_caret(true)
                .dropdown_menu_with_anchor(anchor, move |menu, window, cx| {
                    setup.sandbox_items(menu, &view, window, cx)
                });
            controls.push(sandbox.into_any_element());
        }

        let web = limits::web_search(&sandbox.limits, &sandbox.choices);
        if let Some(web) = web.filter(|web| web.is_on == Some(false)) {
            let name = "No web search";
            let turn_on = control("no-web-search", rows::NO_WEB, name)
                .accessibility_label(format!("{name}. Turn it on again"))
                .child(
                    Icon::new(IconName::Close)
                        .xsmall()
                        .text_color(cx.theme().muted_foreground),
                )
                .on_click(self.choose_limits(web.switched(), view));
            controls.push(turn_on.into_any_element());
        }

        controls
    }

    fn machine_items(&self, menu: PopupMenu, view: &Entity<ChatView>) -> PopupMenu {
        let choose = |item: PopupMenuItem, machine: Option<MachineId>| {
            let is_chosen = self.place.machine == machine;
            let policy = self.place.policy;
            item.checked(is_chosen)
                .on_click(self.choose_place(PlaceChoice { machine, policy }, view))
        };
        let any = choose(PopupMenuItem::new(ANY_MACHINE), None);
        let machines = self.machines.iter().flatten();
        machines.fold(menu.item(any), |menu, machine| {
            let name = &machine.name;
            let item = if !machine.is_online {
                two_part_item(name, "Offline", true)
            } else if machine.is_this_machine {
                two_part_item(name, "This computer", false)
            } else {
                PopupMenuItem::new(name.clone())
            };
            menu.item(choose(item, Some(machine.machine.clone())))
        })
    }

    fn sandbox_items(
        &self,
        menu: PopupMenu,
        view: &Entity<ChatView>,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let Some(sandbox) = &self.sandbox else {
            return menu;
        };

        let policies = sandbox.policies.iter().enumerate();
        let menu = policies.fold(menu, |menu, (index, (name, policy))| {
            let is_of_group = index == 0;
            let item = if is_of_group {
                two_part_item(name, &format!("{}’s policy", self.group), false)
            } else {
                PopupMenuItem::new(name.clone())
            };
            let place = PlaceChoice {
                machine: self.place.machine.clone(),
                policy: (!is_of_group).then_some(*policy),
            };
            let item = item.checked(sandbox.used == *policy);
            menu.item(item.on_click(self.choose_place(place, view)))
        });
        let choices = limits::others(&sandbox.limits, &sandbox.choices);
        if choices.is_empty() {
            return menu;
        }

        let menu = menu.label("In this chat");
        choices.into_iter().fold(menu, |menu, choice| {
            if choice.is_on.is_some() {
                return menu.item(self.switch(&choice, view));
            }

            let label = format!("{}: {}", choice.name, choice.values[choice.used].name);
            let (setup, view) = (self.clone(), view.clone());
            menu.submenu(label, window, cx, move |menu, _, _| {
                let values = choice.values.iter().enumerate();
                values.fold(menu, |menu, (index, value)| {
                    let item = PopupMenuItem::new(value.name.clone());
                    let item = item.checked(index == choice.used);
                    menu.item(item.on_click(setup.choose_limits(&value.limits, &view)))
                })
            })
        })
    }

    fn switch(&self, choice: &Choice, view: &Entity<ChatView>) -> PopupMenuItem {
        let name = choice.name;
        let is_on = choice.is_on == Some(true);
        let state = if is_on { "On" } else { "Off" };
        PopupMenuItem::element(move |_, cx| {
            let colours = *palette(cx);
            let (track, knob) = if is_on {
                (colours.accent, colours.on_accent)
            } else {
                (colours.switch_off, colours.text)
            };
            let track = div()
                .h_flex()
                .flex_none()
                .w(px(30.))
                .h(px(18.))
                .px(px(3.))
                .rounded(px(9.))
                .bg(track);
            let track = if is_on { track.justify_end() } else { track };
            div()
                .h_flex()
                .w_full()
                .gap_6()
                .child(div().flex_1().child(name))
                .child(track.child(div().size(px(12.)).rounded(px(6.)).bg(knob)))
        })
        .accessibility_label(format!("{name}, {state}"))
        .on_click(self.choose_limits(choice.switched(), view))
    }

    fn choose_place(
        &self,
        place: PlaceChoice,
        view: &Entity<ChatView>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<> {
        let (view, chat) = (view.clone(), self.chat);
        move |_, window, cx| {
            let place = place.clone();
            view.update(cx, |view, cx| view.set_place(chat, place, window, cx));
        }
    }

    fn choose_limits(
        &self,
        limits: &LimitChoices,
        view: &Entity<ChatView>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<> {
        let (view, chat, limits) = (view.clone(), self.chat, limits.clone());
        move |_, window, cx| {
            let limits = limits.clone();
            view.update(cx, |view, cx| view.set_limits(chat, limits, window, cx));
        }
    }
}

impl Sandbox {
    fn changes(&self) -> usize {
        let choices = limits::others(&self.limits, &self.choices);
        choices.iter().filter(|choice| choice.is_changed()).count()
    }

    fn is_changed(&self) -> bool {
        let of_group = self.policies.first();
        let follows_group = of_group.is_some_and(|(_, policy)| *policy == self.used);
        !follows_group || self.changes() > 0
    }

    /// The name of its policy, and how many limits this chat has changed.
    fn name(&self) -> String {
        let mut policies = self.policies.iter();
        let used = policies.find(|(_, policy)| *policy == self.used);
        let name = used.map_or("Deleted policy", |(name, _)| name.as_str());
        match self.changes() {
            0 => name.to_owned(),
            1 => format!("{name}, 1 change"),
            count => format!("{name}, {count} changes"),
        }
    }
}

//! The routes: which harness, model and account a chat uses, and in what order.

use std::rc::Rc;

use gpui_kit::{
    component::{
        StyledExt,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::{
    account::{ChoiceState, ChoiceStatus},
    id::RouteId,
    settings::{AccountKind, Group, Route, RouteChoice, RouteStep, SettingId},
};

use ui_appearance::palette;

use crate::{
    accounts::NameForm,
    add_model::AddModel,
    groups::allow_route,
    icons::{self, icon},
    network::{Changes, Network, load_missing_models, set, without_route},
    theme,
    widgets::{
        add_button, banner, confirm_delete, header, list_entry, list_of, more, spoken, whole,
    },
};

/// Where a choice is in its route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub step: usize,
    pub choice: usize,
}

/// Where a choice goes. Steps are counted as they are before the change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A step of its own, in front of this one.
    Before(usize),
    /// Shares work with this step.
    With(usize),
}

pub fn insert(route: &mut Route, choice: RouteChoice, target: Target) {
    match target {
        Target::Before(step) => {
            let own = RouteStep {
                choices: vec![choice],
            };
            route.steps.insert(step.min(route.steps.len()), own);
        }
        Target::With(step) => match route.steps.get_mut(step) {
            Some(step) => step.choices.push(choice),
            None => insert(route, choice, Target::Before(step)),
        },
    }
}

pub fn remove(route: &mut Route, place: Place) -> Option<RouteChoice> {
    let step = route.steps.get_mut(place.step)?;
    if place.choice >= step.choices.len() {
        return None;
    }

    let choice = step.choices.remove(place.choice);
    if step.choices.is_empty() {
        route.steps.remove(place.step);
    }

    Some(choice)
}

pub fn relocate(route: &mut Route, place: Place, target: Target) {
    if target == Target::With(place.step) {
        return;
    }

    let steps = route.steps.len();
    let Some(choice) = remove(route, place) else {
        return;
    };

    let has_gone = route.steps.len() < steps;
    let shifted = |step: usize| step - usize::from(has_gone && step > place.step);
    let target = match target {
        Target::Before(step) => Target::Before(shifted(step)),
        Target::With(step) => Target::With(shifted(step)),
    };
    insert(route, choice, target);
}

/// Each choice of a shared step gets a step of its own.
pub fn stop_sharing(route: &mut Route, step: usize) {
    if step >= route.steps.len() {
        return;
    }

    let shared = route.steps.remove(step);
    for (offset, choice) in shared.choices.into_iter().enumerate() {
        insert(route, choice, Target::Before(step + offset));
    }
}

/// A new route, allowed in No Group if that has none yet, so that a first route
/// can be used at once.
pub fn new_route(network: &Network, id: RouteId, name: String) -> Changes {
    let route = Route {
        name,
        steps: Vec::new(),
    };
    let mut changes: Changes = vec![set(SettingId::Route(id), &route)];
    let mut groups = network.groups().into_iter();
    let no_group = groups.find(|(group, _)| group.is_none());
    let without_routes = no_group.filter(|(_, group): &(_, Group)| group.routes.is_empty());
    if let Some((group, mut settings)) = without_routes {
        allow_route(&mut settings, id, true);
        changes.push(set(SettingId::Group(group), &settings));
    }

    changes
}

/// The steps that a person saw when they changed a route. Places in a route mean
/// nothing once it has other steps.
#[derive(Clone)]
pub struct Seen {
    pub network: Entity<Network>,
    pub id: RouteId,
    pub steps: Rc<[RouteStep]>,
}

impl Seen {
    pub fn change(&self, change: impl Fn(&mut Route) + 'static, cx: &mut App) {
        self.change_with(|_| Changes::new(), change, cx);
    }

    /// Changes the route and what `others` says, both or neither.
    pub fn change_with(
        &self,
        others: impl Fn(&Network) -> Changes + 'static,
        change: impl Fn(&mut Route) + 'static,
        cx: &mut App,
    ) {
        let (id, steps) = (SettingId::Route(self.id), self.steps.clone());
        let edit = move |network: &Network| {
            let mut route: Route = network.setting(&id)?;
            if *route.steps != *steps {
                return None;
            }

            change(&mut route);
            let mut changes = others(network);
            changes.push(set(id.clone(), &route));
            Some(changes)
        };
        self.network
            .update(cx, |network, cx| network.save(edit, cx));
    }
}

pub struct RoutesPage {
    network: Entity<Network>,
    chosen: Option<RouteId>,
}

#[derive(Clone)]
struct Dragged {
    seen: Seen,
    place: Place,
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

impl RoutesPage {
    pub fn new(network: Entity<Network>, cx: &mut Context<Self>) -> Self {
        cx.observe(&network, |this, _, cx| {
            this.load_models(cx);
            cx.notify();
        })
        .detach();
        Self {
            network,
            chosen: None,
        }
    }

    /// The names of models come from the lists of the accounts.
    fn load_models(&self, cx: &mut Context<Self>) {
        let network = self.network.read(cx);
        let routes = network.routes();
        let choices = routes.iter().flat_map(|(_, route)| &route.steps);
        let accounts = choices
            .flat_map(|step| &step.choices)
            .map(|choice| choice.account)
            .collect();
        load_missing_models(&self.network, accounts, cx);
    }

    fn add_route(&self, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.entity();
        NameForm::open(
            "New route",
            "Create route",
            "",
            window,
            cx,
            move |name, _, cx| {
                page.update(cx, |page, cx| {
                    let id = RouteId::generate();
                    page.chosen = Some(id);
                    page.network.update(cx, |network, cx| {
                        let edit =
                            move |network: &Network| Some(new_route(network, id, name.clone()));
                        network.save(edit, cx);
                    });
                    cx.notify();
                });
            },
        );
    }

    fn details(
        &self,
        id: RouteId,
        route: &Route,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let gone = self.no_longer_offered(id, route, cx);
        let changed = self.seen(id, route);
        let extended = changed.clone();
        let warning = gone.map(|(place, text)| {
            banner("no-longer-offered", text, cx).when(can_change, |this| {
                this.child(
                    Button::new("choose-another")
                        .link()
                        .label("Choose another model")
                        .text_color(colours.on_banner)
                        .on_click(cx.listener(move |_, _, window, cx| {
                            AddModel::open(changed.clone(), Some(place), window, cx);
                        })),
                )
            })
        });
        let steps: Vec<AnyElement> = (0..route.steps.len())
            .map(|step| self.step(id, route, step, can_change, cx))
            .collect();
        let end = route.steps.len();
        let menu = can_change.then(|| self.menu(id, route));
        div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .children(warning)
            .child(
                header(route.name.clone(), cx)
                    .children(menu)
                    .when(can_change, |this| {
                        this.child(
                            Button::new("add-model")
                                .primary()
                                .icon(icon(icons::ADD))
                                .label("Add model")
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    AddModel::open(extended.clone(), None, window, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("steps")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_3()
                    .pb_4()
                    .when(route.steps.is_empty(), |this| {
                        this.child(
                            div()
                                .px_2()
                                .text_color(colours.muted)
                                .child("Chats cannot use this route until it has a model"),
                        )
                    })
                    .children(steps)
                    .child(self.gap(id, end, cx)),
            )
    }

    /// A model that its account stopped offering, and what that means.
    fn no_longer_offered(&self, id: RouteId, route: &Route, cx: &App) -> Option<(Place, String)> {
        let network = self.network.read(cx);
        let accounts = network.accounts();
        for (step, choices) in route.steps.iter().enumerate() {
            for (place, choice) in choices.choices.iter().enumerate() {
                let status = network.choice_status(id, choice);
                let is_gone = status.is_some_and(|status| {
                    status.state == ChoiceState::NoLongerOffered && status.sandboxed.is_none()
                });
                if !is_gone {
                    continue;
                }

                let mut accounts = accounts.iter();
                let account = accounts.find(|(known, _)| *known == choice.account);
                let account = account.map_or("The account", |(_, account)| &account.name);
                let model = network.model_name(choice);
                let text = format!("{account} no longer offers {model}. This route skips it.");
                let place = Place {
                    step,
                    choice: place,
                };
                return Some((place, text));
            }
        }

        None
    }

    /// Takes a choice that is dragged between two steps.
    fn gap(&self, id: RouteId, step: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        div()
            .id(("gap", step))
            .h(px(8.))
            .rounded_md()
            .drag_over::<Dragged>(move |style, _, _, _| style.bg(colours.accent))
            .on_drop(cx.listener(move |_, dragged: &Dragged, _, cx| {
                Self::drop_at(id, dragged, Target::Before(step), cx);
            }))
    }

    fn drop_at(id: RouteId, dragged: &Dragged, target: Target, cx: &mut App) {
        if dragged.seen.id == id {
            let place = dragged.place;
            let change = move |route: &mut Route| relocate(route, place, target);
            dragged.seen.change(change, cx);
        }
    }

    fn seen(&self, id: RouteId, route: &Route) -> Seen {
        Seen {
            network: self.network.clone(),
            id,
            steps: route.steps.clone().into(),
        }
    }

    fn step(
        &self,
        id: RouteId,
        route: &Route,
        step: usize,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colours = *palette(cx);
        let choices = &route.steps[step].choices;
        let is_shared = choices.len() > 1;
        let steps = route.steps.len();
        let rows: Vec<AnyElement> = (0..choices.len())
            .map(|choice| {
                let place = Place { step, choice };
                self.choice(id, route, place, can_change, cx)
                    .into_any_element()
            })
            .collect();
        let seen = self.seen(id, route);
        let title = is_shared.then(|| {
            let menu = more(("more-step", step), format!("step {}", step + 1)).dropdown_menu(
                move |menu, _, _| {
                    let menu = moves(menu, &seen, step, steps);
                    menu.item(item(
                        icons::SHARE,
                        "Stop sharing work",
                        &seen,
                        move |route| {
                            stop_sharing(route, step);
                        },
                    ))
                },
            );
            div()
                .h_flex()
                .gap_3()
                .h(ui_appearance::row(px(42.), cx))
                .pl(px(14.))
                .pr_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Share work"))
                .child(
                    div()
                        .flex_1()
                        .text_color(colours.muted)
                        .child("Most usage left"),
                )
                .when(can_change, |this| this.child(menu))
        });
        div()
            .v_flex()
            .child(self.gap(id, step, cx))
            .child(
                div()
                    .id(("step", step))
                    .test_support()
                    .role(Role::Group)
                    .aria_label(SharedString::from(format!("Step {}", step + 1)))
                    .flex()
                    .child(
                        div()
                            .w(ui_appearance::text(px(34.), cx))
                            .flex_none()
                            .pt(px(12.))
                            .text_center()
                            .text_color(colours.muted)
                            .child((step + 1).to_string()),
                    )
                    .child(
                        div()
                            .id(("choices", step))
                            .v_flex()
                            .flex_1()
                            .min_w_0()
                            .rounded(px(10.))
                            .when(is_shared, |this| this.py(px(6.)).bg(colours.dialog))
                            .drag_over::<Dragged>(move |style, _, _, _| style.bg(colours.selected))
                            .on_drop(cx.listener(move |_, dragged: &Dragged, _, cx| {
                                Self::drop_at(id, dragged, Target::With(step), cx);
                            }))
                            .children(title)
                            .children(rows),
                    ),
            )
            .into_any_element()
    }

    fn choice(
        &self,
        id: RouteId,
        route: &Route,
        place: Place,
        can_change: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let choice = &route.steps[place.step].choices[place.choice];
        let mut accounts = network.accounts().into_iter();
        let account = accounts.find(|(id, _)| *id == choice.account);
        let account = account.map(|(_, account)| account);
        let provider = account.as_ref().and_then(|account| match &account.kind {
            AccountKind::ApiKey { address, .. } => Some(icons::of_provider(address, cx)),
            AccountKind::Subscription { .. } | AccountKind::Free { .. } => None,
        });
        let account = account.map_or("Deleted account".to_owned(), |account| account.name);
        let harness = network.harness_name(&choice.harness);
        let mut model = network.model_name(choice);
        if let Some(effort) = &choice.effort {
            model = format!("{model}, {effort}");
        }

        let state = network
            .choice_status(id, choice)
            .map(|known| state(known, cx));
        let name = format!("{harness}, {account}");
        let number = place.step * 1000 + place.choice;
        let dragged = Dragged {
            seen: self.seen(id, route),
            place,
            name: name.clone().into(),
        };
        let seen = self.seen(id, route);
        let steps = route.steps.len();
        let is_shared = route.steps[place.step].choices.len() > 1;
        let menu = more(("more-choice", number), &name).dropdown_menu(move |menu, _, _| {
            let change = seen.clone();
            let menu = choice_moves(menu, &seen, place, steps, is_shared);
            menu.item(
                PopupMenuItem::new("Change model or settings")
                    .icon(icon(icons::EDIT))
                    .on_click(move |_, window, cx| {
                        AddModel::open(change.clone(), Some(place), window, cx);
                    }),
            )
            .item(
                item(icons::CLOSE, "Remove from route", &seen, move |route| {
                    remove(route, place);
                })
                .danger(),
            )
        });
        let grip = div()
            .id(("grip", number))
            .cursor_grab()
            .text_color(colours.muted)
            .child(icon(icons::GRIP).size_4())
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()));
        div()
            .id(("choice", number))
            .test_support()
            .role(Role::Group)
            .aria_label(SharedString::from(format!("{harness}, {model}, {account}")))
            .h_flex()
            .gap_3()
            .min_h(ui_appearance::row(px(42.), cx))
            .py(px(6.))
            .px_2()
            .pl(px(14.))
            .child(
                div()
                    .w_4()
                    .flex_none()
                    .when(can_change, |this| this.child(grip)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .flex_1()
                    .min_w_0()
                    .gap_x_3()
                    .gap_y_1()
                    .child(
                        half(cx)
                            .child(
                                cell(cx)
                                    .child(
                                        icons::of_harness(&choice.harness, cx).size_4().flex_none(),
                                    )
                                    .child(
                                        whole("harness", harness).font_weight(FontWeight::SEMIBOLD),
                                    ),
                            )
                            .child(cell(cx).child(whole("model", model))),
                    )
                    .child(
                        half(cx)
                            .child(
                                cell(cx)
                                    .children(
                                        provider.map(|provider| provider.size_4().flex_none()),
                                    )
                                    .child(whole("account", account)),
                            )
                            .child(cell(cx).children(state)),
                    ),
            )
            .when(can_change, |this| this.child(menu))
    }

    fn menu(&self, id: RouteId, route: &Route) -> impl IntoElement + use<> {
        let network = self.network.clone();
        let name = route.name.clone();
        more("more-route", route.name.clone()).dropdown_menu(move |menu, _, _| {
            let rename = (network.clone(), name.clone());
            let delete = (network.clone(), name.clone());
            menu.item(PopupMenuItem::new("Rename").on_click(move |_, window, cx| {
                let (network, name) = rename.clone();
                let done = move |name: String, _: &mut Window, cx: &mut App| {
                    network.update(cx, |network, cx| {
                        let rename = move |route: &mut Route| route.name.clone_from(&name);
                        network.change(SettingId::Route(id), rename, cx);
                    });
                };
                NameForm::open("Rename route", "Save", &name, window, cx, done);
            }))
            .item(
                PopupMenuItem::new("Delete")
                    .danger()
                    .on_click(move |_, window, cx| {
                        let (network, name) = delete.clone();
                        let users = network.read(cx).groups().into_iter();
                        let users: Vec<String> = users
                            .filter(|(_, group)| group.routes.contains(&id))
                            .map(|(_, group)| group.name)
                            .collect();
                        let consequence = if users.is_empty() {
                            "This cannot be undone.".to_owned()
                        } else {
                            format!(
                                "These groups can no longer use it: {}. This cannot be undone.",
                                users.join(", ")
                            )
                        };
                        confirm_delete(&name, consequence, window, cx, move |cx| {
                            network.update(cx, |network, cx| {
                                let edit =
                                    move |network: &Network| Some(without_route(network, id));
                                network.save(edit, cx);
                            });
                        });
                    }),
            )
        })
    }
}

impl Render for RoutesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colours = *palette(cx);
        let network = self.network.read(cx);
        let can_change = network.use_instead().is_none();
        let is_read = network.is_read();
        let routes = network.routes();
        let mut known = routes.iter();
        let chosen = known.find(|(id, _)| self.chosen == Some(*id));
        let shown = chosen.or(routes.first()).cloned();
        let shown_id = shown.as_ref().map(|(id, _)| *id);
        let entries: Vec<_> = routes
            .iter()
            .map(|(id, route)| {
                let id = *id;
                let is_shown = shown_id == Some(id);
                list_entry(
                    format!("route-{id}"),
                    route.name.clone(),
                    None,
                    is_shown,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chosen = Some(id);
                    cx.notify();
                }))
            })
            .collect();
        let add = can_change.then(|| {
            add_button("New route")
                .on_click(cx.listener(|this, _, window, cx| this.add_route(window, cx)))
        });
        let details = match shown {
            Some((id, route)) => Some(self.details(id, &route, can_change, cx).into_any_element()),
            None => is_read.then(|| {
                div()
                    .p(px(20.))
                    .text_color(colours.muted)
                    .child("There are no routes yet")
                    .into_any_element()
            }),
        };
        div()
            .flex()
            .size_full()
            .child(list_of("Routes", add, entries, window, cx))
            .children(details)
    }
}

/// Two cells, which go below the two before them if there is no room beside, and
/// below each other if there is no room for both.
fn half(cx: &App) -> Div {
    div()
        .h_flex()
        .flex_wrap()
        .gap_x_3()
        .gap_y_1()
        .min_w_0()
        .flex_grow(1.)
        .flex_basis(ui_appearance::text(px(212.), cx))
}

fn cell(cx: &App) -> Div {
    div()
        .h_flex()
        .gap(px(7.))
        .min_w_0()
        .flex_grow(1.)
        .flex_basis(ui_appearance::text(px(96.), cx))
        .overflow_hidden()
}

fn state(status: &ChoiceStatus, cx: &App) -> AnyElement {
    let colours = *palette(cx);
    let (picture, colour, text) = match status.state {
        ChoiceState::InUse => (Some(icons::CHECK), colours.good, "In use now"),
        ChoiceState::Available => (None, colours.muted, "Available"),
        ChoiceState::NotConfirmed => (
            Some(icons::WARNING),
            colours.warning,
            "Not confirmed for this account",
        ),
        ChoiceState::NearLimit => (Some(icons::WARNING), colours.warning, "Near its limit"),
        ChoiceState::UsedUp => (Some(icons::WARNING), colours.warning, "Used up"),
        ChoiceState::SignedOut => (Some(icons::WARNING), colours.bad, "Signed out"),
        ChoiceState::NoLongerOffered => (Some(icons::WARNING), colours.bad, "No longer offered"),
        ChoiceState::NoMachine => (Some(icons::WARNING), colours.bad, "No machine online"),
    };
    let text = match status.sandboxed {
        None => text.to_owned(),
        Some(true) => format!("{text} for chats with a policy"),
        Some(false) => format!("{text} for chats without a policy"),
    };
    let content = div()
        .h_flex()
        .min_w_0()
        .gap(px(7.))
        .text_color(colour)
        .children(picture.map(|picture| icon(picture).size_4().flex_none()))
        .child(div().min_w_0().child(text.clone()));
    spoken(content, "state", Role::Label, text).into_any_element()
}

fn item(
    picture: &[u8],
    label: impl Into<SharedString>,
    seen: &Seen,
    change: impl Fn(&mut Route) + 'static,
) -> PopupMenuItem {
    let seen = seen.clone();
    let change = Rc::new(change);
    PopupMenuItem::new(label)
        .icon(icon(picture))
        .on_click(move |_, _, cx| {
            let change = change.clone();
            seen.change(move |route| change(route), cx);
        })
}

fn moves(menu: PopupMenu, seen: &Seen, step: usize, steps: usize) -> PopupMenu {
    menu.when(step > 0, |menu| {
        menu.item(item(icons::UP, "Move up", seen, move |route| {
            route.steps.swap(step, step - 1);
        }))
    })
    .when(step + 1 < steps, |menu| {
        menu.item(item(icons::DOWN, "Move down", seen, move |route| {
            route.steps.swap(step, step + 1);
        }))
    })
}

fn choice_moves(
    menu: PopupMenu,
    seen: &Seen,
    place: Place,
    steps: usize,
    is_shared: bool,
) -> PopupMenu {
    let step = place.step;
    if is_shared {
        return menu.item(item(
            icons::SHARE,
            "Give it its own step",
            seen,
            move |route| {
                relocate(route, place, Target::Before(step + 1));
            },
        ));
    }

    let share = |with: usize| {
        let label = format!("Share work with step {}", with + 1);
        item(icons::SHARE, label, seen, move |route| {
            relocate(route, place, Target::With(with));
        })
    };
    moves(menu, seen, step, steps)
        .when(step > 0, |menu| menu.item(share(step - 1)))
        .when(step + 1 < steps, |menu| menu.item(share(step + 1)))
}

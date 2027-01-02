//! Starts an agent, or changes the duty of one.

use std::collections::BTreeSet;

use gpui_kit::{
    component::{
        Icon, StyledExt, WindowExt,
        button::Button,
        input::{InputState, TextareaState},
        menu::{DropdownMenu, PopupMenuItem},
    },
    prelude::FluentBuilder,
    *,
};
use runtime_protocol::id::{ChatId, GroupId, MachineId, RouteId};
use swarm_protocol::{
    action::{Action, Start},
    agent::{Duty, Place},
    id::AgentId,
    timer::Timer,
};

use ui_appearance::{
    FormDialog, TextBox, dialog_footer, field, link, main_button, pick, pick_pictured, problem,
    select, text, text_field,
};

use crate::{
    import::ImportDialog,
    parts::MENU,
    shown::{Page, Shown},
    swarm::Swarm,
    words,
};

const DUTY_HEIGHT: Pixels = px(84.);
const HOURLY: [u32; 8] = [15, 30, 60, 120, 240, 360, 720, 1440];
const MAY_START: [u32; 7] = [0, 1, 2, 3, 5, 10, 20];
const MILLION: u64 = 1_000_000;
const TOKENS: [u64; 8] = [1, 2, 5, 10, 20, 40, 60, 100];
const FIRST_TOKENS: u64 = 20 * MILLION;
const FIRST_MINUTES: u32 = 120;

/// What is wrong with what was filled in, under the field it belongs to.
enum Mistake {
    Time(SharedString),
    Branch(SharedString),
    Folder(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    New(AgentId),
    Known(AgentId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Runs {
    Every(u32),
    Daily,
    Weekdays,
    /// Only when something other than the clock starts a round.
    Woken,
}

impl Runs {
    fn needs_a_time(self) -> bool {
        matches!(self, Self::Daily | Self::Weekdays)
    }
}

pub struct DutyForm {
    swarm: Entity<Swarm>,
    shown: Entity<Shown>,
    target: Target,
    /// For its first chat, or the next one if the change needs another.
    chat: ChatId,
    name: Entity<InputState>,
    duty: Entity<TextareaState>,
    runs: Runs,
    at: Entity<InputState>,
    on_push: bool,
    pushed: Entity<InputState>,
    group: Option<GroupId>,
    works_on: Vec<Place>,
    /// The machine of the folder that is being added.
    adding_on: Option<MachineId>,
    folder: Entity<InputState>,
    route: Option<RouteId>,
    may_start: u32,
    tokens: u64,
    mistake: Option<Mistake>,
    problem: Option<String>,
}

impl DutyForm {
    pub fn open_new(swarm: Entity<Swarm>, shown: Entity<Shown>, window: &mut Window, cx: &mut App) {
        let groups = swarm.read(cx).groups(cx);
        let filter = shown.read(cx).filter;
        let group = filter.or_else(|| groups.first().map(|(id, _)| *id));
        let duty = Duty {
            text: String::new(),
            timer: Some(Timer::Every {
                minutes: FIRST_MINUTES,
            }),
            pushed: None,
            works_on: Vec::new(),
            may_start: 0,
            route: None,
            tokens_a_day: FIRST_TOKENS,
        };
        let target = Target::New(AgentId::generate());
        let form = cx.new(|cx| Self::new(swarm, shown, target, &duty, group.flatten(), window, cx));
        Self::open("New agent".into(), form, window, cx);
    }

    pub fn open_known(
        swarm: Entity<Swarm>,
        shown: Entity<Shown>,
        agent: AgentId,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = swarm.read(cx);
        let Some(kept) = state.book().agents.get(&agent) else {
            return;
        };

        let title = format!("Edit the duty of {}", kept.value.name);
        let group = kept.group();
        let mut duty = kept.value.duty.clone();
        if duty.route.is_some() {
            duty.route = state.route(agent, cx);
        }

        let target = Target::Known(agent);
        let form = cx.new(|cx| Self::new(swarm, shown, target, &duty, group, window, cx));
        Self::open(title.into(), form, window, cx);
    }

    fn open(title: SharedString, form: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit = form.clone();
        FormDialog::new(title).open(
            form,
            move |window, cx| submit.update(cx, |form, cx| form.submit(window, cx)),
            window,
            cx,
        );
    }

    fn new(
        swarm: Entity<Swarm>,
        shown: Entity<Shown>,
        target: Target,
        duty: &Duty,
        group: Option<GroupId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (runs, minute) = match duty.timer {
            Some(Timer::Every { minutes }) => (Runs::Every(minutes), None),
            Some(Timer::Daily { minute_of_day }) => (Runs::Daily, Some(minute_of_day)),
            Some(Timer::Weekdays { minute_of_day }) => (Runs::Weekdays, Some(minute_of_day)),
            None => (Runs::Woken, None),
        };
        let at = words::minute_clock(minute.unwrap_or(7 * 60));
        let text = duty.text.clone();
        let pushed = duty.pushed.clone().unwrap_or_default();
        Self {
            swarm,
            shown,
            target,
            chat: ChatId::generate(),
            name: cx.new(|cx| InputState::new(window, cx)),
            duty: cx.new(|cx| TextareaState::new(window, cx).default_value(text)),
            runs,
            at: cx.new(|cx| InputState::new(window, cx).default_value(at)),
            on_push: duty.pushed.is_some(),
            pushed: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("release/")
                    .default_value(pushed)
            }),
            group,
            works_on: duty.works_on.clone(),
            adding_on: None,
            folder: cx.new(|cx| InputState::new(window, cx).placeholder("/srv/harbour")),
            route: duty.route,
            may_start: duty.may_start,
            tokens: duty.tokens_a_day,
            mistake: None,
            problem: None,
        }
    }

    /// What was filled in, or what is wrong with it.
    fn filled_in(&self, cx: &App) -> Result<Duty, Mistake> {
        let minute_of_day = words::minute_of_day(&self.at.read(cx).value());
        if self.runs.needs_a_time() && minute_of_day.is_none() {
            return Err(Mistake::Time("Enter a time in UTC, such as 07:00.".into()));
        }

        let minute_of_day = minute_of_day.unwrap_or_default();
        let timer = match self.runs {
            Runs::Every(minutes) => Some(Timer::Every { minutes }),
            Runs::Daily => Some(Timer::Daily { minute_of_day }),
            Runs::Weekdays => Some(Timer::Weekdays { minute_of_day }),
            Runs::Woken => None,
        };
        let pushed = self.pushed.read(cx).value().trim().to_owned();
        if self.on_push && pushed.is_empty() {
            return Err(Mistake::Branch(
                "Enter how the name of the branch starts, such as release/.".into(),
            ));
        }

        let mut works_on = self.works_on.clone();
        works_on.extend(self.folder_being_added(cx)?);
        Ok(Duty {
            text: self.duty.read(cx).value().to_string(),
            timer,
            pushed: self.on_push.then_some(pushed),
            works_on,
            may_start: self.may_start,
            route: self.route,
            tokens_a_day: self.tokens,
        })
    }

    fn folder_being_added(&self, cx: &App) -> Result<Option<Place>, Mistake> {
        let folder = self.folder.read(cx).value().trim().to_owned();
        let Some(machine) = self.adding_on.clone().filter(|_| !folder.is_empty()) else {
            return Ok(None);
        };

        if !folder.starts_with('/') {
            return Err(Mistake::Folder(
                "Enter the whole path of the folder, such as /srv/harbour.".into(),
            ));
        }

        let folder = Some(folder);
        Ok(Some(Place { machine, folder }))
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.has_active_dialog(cx) {
            return;
        }

        let duty = match self.filled_in(cx) {
            Ok(duty) => duty,
            Err(mistake) => {
                self.mistake = Some(mistake);
                cx.notify();
                return;
            }
        };
        self.mistake = None;
        let action = match self.target {
            Target::New(agent) => Action::Start(Box::new(Start {
                agent,
                chat: self.chat,
                name: self.name.read(cx).value().to_string(),
                group: self.group,
                duty,
                instructions: String::new(),
            })),
            Target::Known(agent) => Action::ChangeDuty {
                agent,
                duty: Box::new(duty),
                group: self.group,
                chat: self.chat,
            },
        };
        if let Err(problem) = self.swarm.read(cx).check(&action) {
            self.problem = Some(problem);
            cx.notify();
            return;
        }

        self.swarm.update(cx, |swarm, cx| swarm.act(action, cx));
        window.close_dialog(cx);
        if let Target::New(agent) = self.target {
            self.shown
                .update(cx, |shown, cx| shown.go(Page::Agent(agent), cx));
        }
    }

    fn foot(&self, main: Button, is_new: bool, cx: &Context<Self>) -> Div {
        if !is_new {
            return dialog_footer(main, cx);
        }

        let swarm = self.swarm.clone();
        let import = link("import", "Import from Mycelium", cx)
            .text_size(text(px(13.), cx))
            .child("Import from Mycelium")
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                ImportDialog::open(swarm.clone(), window, cx);
            });
        div()
            .h_flex()
            .flex_wrap()
            .gap(px(8.))
            .child(import)
            .child(dialog_footer(main, cx).ml_auto())
    }

    fn change(&mut self, change: impl FnOnce(&mut Self), cx: &mut Context<Self>) {
        change(self);
        self.mistake = None;
        self.problem = None;
        cx.notify();
    }

    fn set_group(&mut self, group: Option<GroupId>, cx: &mut Context<Self>) {
        let machines = self.machines_of(group, cx);
        let swarm = self.swarm.read(cx);
        let network = swarm.network(cx);
        let has_route = self
            .route
            .is_some_and(|route| network.is_some_and(|network| network.allows(group, route, None)));
        self.change(
            |form| {
                form.group = group;
                form.route = form.route.filter(|_| has_route);
                let is_allowed = |wanted: &MachineId| machines.iter().any(|(id, _)| id == wanted);
                form.adding_on = form.adding_on.take().filter(is_allowed);
                form.works_on.retain(|place| is_allowed(&place.machine));
            },
            cx,
        );
    }

    /// The machines that chats of the group may run on, with their names.
    fn machines_of(&self, group: Option<GroupId>, cx: &App) -> Vec<(MachineId, String)> {
        let swarm = self.swarm.read(cx);
        let allowed = swarm.network(cx).and_then(|network| network.group(group));
        let machines = swarm.chats().read(cx).machines().iter();
        machines
            .filter(|machine| {
                allowed.is_some_and(|group| group.machines.contains(&machine.machine))
            })
            .map(|machine| (machine.machine.clone(), machine.name.clone()))
            .collect()
    }

    /// Where the agents of the group may work: its machines, and every folder that
    /// an agent has on one of them.
    fn places(&self, cx: &App) -> Vec<Place> {
        let machines = self.machines_of(self.group, cx);
        let agents = self.swarm.read(cx).book().agents.values();
        let folders: BTreeSet<(MachineId, String)> = agents
            .flat_map(|kept| &kept.value.duty.works_on)
            .chain(&self.works_on)
            .filter(|place| machines.iter().any(|(id, _)| *id == place.machine))
            .filter_map(|place| Some((place.machine.clone(), place.folder.clone()?)))
            .collect();
        let whole = machines.into_iter().map(|(machine, _)| Place {
            machine,
            folder: None,
        });
        let folders = folders.into_iter().map(|(machine, folder)| Place {
            machine,
            folder: Some(folder),
        });
        whole.chain(folders).collect()
    }

    fn runs_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let timer = match self.runs {
            Runs::Every(minutes) => Some(Timer::Every { minutes }),
            Runs::Daily | Runs::Weekdays | Runs::Woken => None,
        };
        let known = Duty {
            text: String::new(),
            timer,
            pushed: None,
            works_on: Vec::new(),
            may_start: self.may_start,
            route: None,
            tokens_a_day: 1,
        };
        let at = self.at.read(cx).value();
        let value = match self.runs {
            Runs::Daily => format!("Every day at {at} UTC"),
            Runs::Weekdays => format!("Weekdays at {at} UTC"),
            Runs::Every(_) | Runs::Woken => words::runs(&known),
        };
        let mut minutes = HOURLY.to_vec();
        if let Runs::Every(chosen) = self.runs
            && !minutes.contains(&chosen)
        {
            minutes.push(chosen);
            minutes.sort_unstable();
        }

        let timers = minutes.into_iter().map(|minutes| {
            let timer = Some(Timer::Every { minutes });
            let name = words::runs(&Duty {
                timer,
                ..known.clone()
            });
            (name, Runs::Every(minutes))
        });
        let woken = Duty {
            timer: None,
            ..known.clone()
        };
        let options: Vec<(String, Runs)> = timers
            .chain([
                ("Every day at a time".to_owned(), Runs::Daily),
                ("Weekdays at a time".to_owned(), Runs::Weekdays),
                (words::runs(&woken), Runs::Woken),
            ])
            .collect();
        let (chosen, on_push, form) = (self.runs, self.on_push, cx.entity());
        select("runs", "Runs", None, value, cx).dropdown_menu(move |menu, _, _| {
            let menu = options
                .iter()
                .fold(menu.scrollable(true), |menu, (name, runs)| {
                    let (form, runs) = (form.clone(), *runs);
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .checked(runs == chosen)
                            .on_click(move |_, _, cx| {
                                form.update(cx, |form, cx| {
                                    form.change(|form| form.runs = runs, cx);
                                });
                            }),
                    )
                });
            let form = form.clone();
            menu.separator().item(
                PopupMenuItem::new("Also when a branch is pushed")
                    .checked(on_push)
                    .on_click(move |_, _, cx| {
                        form.update(cx, |form, cx| {
                            form.change(|form| form.on_push = !form.on_push, cx);
                        });
                    }),
            )
        })
    }

    fn works_on_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let swarm = self.swarm.read(cx);
        let name = |machine: &MachineId| swarm.machine_name(machine, cx);
        let value = words::places(&self.works_on, name);
        let options: Vec<(Icon, String, Place, bool)> = self
            .places(cx)
            .into_iter()
            .map(|place| {
                let machine = name(&place.machine);
                let name = match &place.folder {
                    Some(folder) => format!("{folder} on {machine}"),
                    None => machine,
                };
                let is_chosen = self.works_on.contains(&place);
                let picture = swarm.machine_symbol(&place.machine, cx);
                (picture, name, place, is_chosen)
            })
            .collect();
        let first = self.machines_of(self.group, cx).into_iter().next();
        let form = cx.entity();
        select("works-on", "Works on", None, value, cx).dropdown_menu(move |menu, _, _| {
            let menu = options.iter().fold(
                menu.max_w(MENU).scrollable(true),
                |menu, (picture, name, place, is_chosen)| {
                    let (form, place, is_chosen) = (form.clone(), place.clone(), *is_chosen);
                    menu.item(
                        PopupMenuItem::new(name.clone())
                            .icon(picture.clone())
                            .checked(is_chosen)
                            .on_click(move |_, _, cx| {
                                let place = place.clone();
                                form.update(cx, |form, cx| {
                                    form.change(
                                        |form| {
                                            if is_chosen {
                                                form.works_on.retain(|known| *known != place);
                                            } else {
                                                form.works_on.push(place);
                                            }
                                        },
                                        cx,
                                    );
                                });
                            }),
                    )
                },
            );
            let (form, first) = (form.clone(), first.clone());
            menu.when_some(first, |menu, (first, _)| {
                menu.separator()
                    .item(
                        PopupMenuItem::new("Add a folder").on_click(move |_, window, cx| {
                            let first = first.clone();
                            form.update(cx, |form, cx| {
                                form.change(|form| form.adding_on = Some(first), cx);
                                form.folder
                                    .update(cx, |folder, cx| folder.focus(window, cx));
                            });
                        }),
                    )
            })
        })
    }

    /// The way to a folder that no agent has yet.
    fn added_folder(&self, cx: &mut Context<Self>) -> Option<Div> {
        let machine = self.adding_on.clone()?;
        let folder_wrong = match &self.mistake {
            Some(Mistake::Folder(said)) => Some(said),
            _ => None,
        };
        let machines = self.machines_of(self.group, cx);
        let named = machines.iter().find(|(id, _)| *id == machine);
        let name = named.map(|(_, name)| name.clone()).unwrap_or_default();
        let swarm = self.swarm.read(cx);
        let options = machines
            .into_iter()
            .map(|(id, name)| {
                let is_chosen = id == machine;
                let picture = swarm.machine_symbol(&id, cx);
                (Some(picture), name.into(), id, is_chosen)
            })
            .collect();
        let (form, folder_wrong) = (cx.entity(), folder_wrong.cloned());
        let picture = swarm.machine_symbol(&machine, cx);
        let machines = pick_pictured(
            select(
                "folder-machine",
                "Machine of the folder",
                Some(picture),
                name,
                cx,
            ),
            options,
            move |machine, _, cx| {
                form.update(cx, |form, cx| {
                    form.change(|form| form.adding_on = Some(machine), cx);
                });
            },
        );
        Some(pair(
            field("Machine", machines, cx),
            text_field("Folder", &self.folder, folder_wrong.as_ref(), cx),
        ))
    }

    fn group_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let swarm = self.swarm.read(cx);
        let options = swarm
            .groups(cx)
            .into_iter()
            .map(|(id, group)| (group.name.into(), id, id == self.group))
            .collect();
        let name = swarm.group_name(self.group, cx);
        let form = cx.entity();
        pick(
            select("group", "Group", None, name, cx),
            options,
            move |group, _, cx| form.update(cx, |form, cx| form.set_group(group, cx)),
        )
    }

    fn route_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let swarm = self.swarm.read(cx);
        let network = swarm.network(cx);
        let default = network.and_then(|network| network.default_route(self.group));
        let chosen = self.route.or(default);
        let routes = network
            .map(|network| network.routes_of(self.group))
            .unwrap_or_default();
        let options = routes
            .into_iter()
            .map(|(id, route)| (route.name.clone().into(), id, Some(id) == chosen))
            .collect();
        let name = swarm.route_name(chosen, cx);
        let form = cx.entity();
        pick(
            select("route", "Route", None, name, cx),
            options,
            move |route, _, cx| {
                form.update(cx, |form, cx| {
                    form.change(|form| form.route = Some(route), cx);
                });
            },
        )
    }

    fn may_start_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut counts = MAY_START.to_vec();
        if !counts.contains(&self.may_start) {
            counts.push(self.may_start);
            counts.sort_unstable();
        }

        let options = counts
            .into_iter()
            .map(|count| {
                let name = words::may_start(count).into();
                (name, count, count == self.may_start)
            })
            .collect();
        let form = cx.entity();
        pick(
            select(
                "may-start",
                "May start",
                None,
                words::may_start(self.may_start),
                cx,
            ),
            options,
            move |count, _, cx| {
                form.update(cx, |form, cx| {
                    form.change(|form| form.may_start = count, cx);
                });
            },
        )
    }

    fn tokens_control(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut limits: Vec<u64> = TOKENS.iter().map(|millions| millions * MILLION).collect();
        if !limits.contains(&self.tokens) {
            limits.push(self.tokens);
            limits.sort_unstable();
        }

        let options = limits
            .into_iter()
            .map(|limit| (words::tokens(limit).into(), limit, limit == self.tokens))
            .collect();
        let form = cx.entity();
        pick(
            select(
                "tokens",
                "Tokens a day",
                None,
                words::tokens(self.tokens),
                cx,
            ),
            options,
            move |tokens, _, cx| {
                form.update(cx, |form, cx| {
                    form.change(|form| form.tokens = tokens, cx);
                });
            },
        )
    }
}

fn pair(one: Div, other: Div) -> Div {
    div()
        .flex()
        .gap_3()
        .child(one.flex_1())
        .child(other.flex_1())
}

impl Render for DutyForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_new = matches!(self.target, Target::New(_));
        let runs = self.runs_control(cx).into_any_element();
        let group = self.group_control(cx).into_any_element();
        let works_on = self.works_on_control(cx).into_any_element();
        let route = self.route_control(cx).into_any_element();
        let may_start = self.may_start_control(cx).into_any_element();
        let tokens = self.tokens_control(cx).into_any_element();
        let added_folder = self.added_folder(cx);
        let (time_wrong, branch_wrong) = match &self.mistake {
            Some(Mistake::Time(said)) => (Some(said), None),
            Some(Mistake::Branch(said)) => (None, Some(said)),
            _ => (None, None),
        };
        let at = self
            .runs
            .needs_a_time()
            .then(|| text_field("At, in UTC", &self.at, time_wrong, cx).flex_1());
        let label = "Branches that start with";
        let pushed = self
            .on_push
            .then(|| text_field(label, &self.pushed, branch_wrong, cx).flex_1());
        let details = [at, pushed].into_iter().flatten();
        let has_details = self.runs.needs_a_time() || self.on_push;
        let main = main_button("submit", if is_new { "Create agent" } else { "Save" }, cx)
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
        div()
            .id("duty-form")
            .test_support()
            .v_flex()
            .gap(px(14.))
            .when(is_new, |this| {
                this.child(text_field("Name", &self.name, None, cx))
            })
            .child(field(
                "Duty",
                TextBox::of_lines("Duty", &self.duty).height(DUTY_HEIGHT),
                cx,
            ))
            .child(pair(field("Runs", runs, cx), field("Group", group, cx)))
            .when(has_details, |this| {
                this.child(div().flex().gap_3().children(details))
            })
            .child(pair(
                field("Works on", works_on, cx),
                field("Route", route, cx),
            ))
            .children(added_folder)
            .child(pair(
                field("May start", may_start, cx),
                field("Tokens a day", tokens, cx),
            ))
            .children(
                self.problem
                    .clone()
                    .map(|text| problem("duty-form", text, cx)),
            )
            .child(self.foot(main, is_new, cx))
    }
}

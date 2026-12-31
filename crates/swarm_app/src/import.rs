//! Takes agents over from Mycelium.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    component::{Disableable, StyledExt, WindowExt, checkbox::Checkbox, input::InputState},
    *,
};
use runtime_protocol::{
    command::{Command, Reply},
    id::AppId,
    import::{Request, SignIn},
    mcp::Secret,
};
use swarm_protocol::{
    TAG,
    action::Action,
    id::AgentId,
    import::{Found, Part, State},
    window::{FromServer, FromWindow, Needs},
};
use ui_appearance::{
    FormDialog, WIDE_DIALOG, busy, field, footer, main_button, palette, pick, problem,
    quiet_button, select, sign_in_steps, spoken, text, text_field, unavailable, working,
};

use crate::{
    channel::{Channel, Heard, To},
    icons::{self, icon},
    parts::agent_picture,
    swarm::{Deed, Refused, Swarm},
    window::NARROW,
    words,
};

const PICTURE: Pixels = px(26.);
const NAME: Pixels = px(150.);
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// What the server found in Mycelium.
enum Offer {
    /// It says one agent after the other.
    Arriving(Vec<Found>),
    Agents(Vec<Found>),
    TooOld,
    Failed(SharedString),
}

pub struct ImportDialog {
    swarm: Entity<Swarm>,
    channel: Entity<Channel<FromServer>>,
    /// `None` until Runtime has said.
    sign_in: Option<SignIn>,
    address: Entity<InputState>,
    address_error: Option<SharedString>,
    is_busy: bool,
    /// What Runtime was asked last. A new question ends the wait for it.
    asking: Option<Task<()>>,
    request: u64,
    offer: Offer,
    chosen: BTreeSet<AgentId>,
    error: Option<SharedString>,
    /// What was imported, once a person has chosen.
    imported: Option<Vec<Found>>,
    refused: BTreeMap<AgentId, SharedString>,
}

impl ImportDialog {
    pub fn open(swarm: Entity<Swarm>, window: &mut Window, cx: &mut App) {
        let view = cx.new(|cx| Self::new(swarm, window, cx));
        view.update(cx, |this, cx| this.ask(Request::Read, window, cx));
        let (named, submit, closed) = (view.downgrade(), view.clone(), view.clone());
        let name = move |cx: &App| {
            let title = named.upgrade().map(|view| view.read(cx).title());
            title.unwrap_or_else(|| "Import from Mycelium".into())
        };
        FormDialog::that_renames(name)
            .width(WIDE_DIALOG)
            .on_close(move |cx| closed.update(cx, |this, cx| this.leave(cx)))
            .open(
                view,
                move |window, cx| submit.update(cx, |this, cx| this.submit(window, cx)),
                window,
                cx,
            );
    }

    fn new(swarm: Entity<Swarm>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chats = swarm.read(cx).chats().clone();
        let mut machines = chats.read(cx).machines().iter();
        let here = machines.find(|machine| machine.is_this_machine);
        let to = here.map_or(To::Any, |here| To::Machine(here.machine.clone()));
        let channel = cx.new(|cx| Channel::new(chats, AppId::new(TAG), to, cx));
        cx.subscribe(&channel, |this, _, heard: &Heard<FromServer>, cx| {
            this.hear(heard.clone(), cx);
        })
        .detach();
        cx.subscribe(&swarm, |this, _, refused: &Refused, cx| {
            if let Deed::Act(Action::Import(start)) = &refused.deed {
                let message = refused.message.clone().into();
                this.refused.insert(start.agent, message);
                cx.notify();
            }
        })
        .detach();
        let address =
            cx.new(|cx| InputState::new(window, cx).placeholder("https://mycelium.example.com"));
        Self {
            swarm,
            channel,
            sign_in: None,
            address,
            address_error: None,
            is_busy: false,
            asking: None,
            request: 0,
            offer: Offer::Arriving(Vec::new()),
            chosen: BTreeSet::new(),
            error: None,
            imported: None,
            refused: BTreeMap::new(),
        }
    }

    fn title(&self) -> SharedString {
        let Some(imported) = &self.imported else {
            return "Import from Mycelium".into();
        };

        let is_here = |found: &&Found| !self.refused.contains_key(&found.start.agent);
        let count = imported.iter().filter(is_here).count();
        format!("{} imported", agents(count)).into()
    }

    /// Asks Runtime about the sign-in, and again while a person signs in.
    fn ask(&mut self, request: Request, window: &Window, cx: &mut Context<Self>) {
        let is_sign_in = matches!(request, Request::SignIn { .. });
        self.is_busy = is_sign_in;
        let chats = self.swarm.read(cx).chats().read(cx);
        let mut answer = chats.connection().request(Command::ImportChats(request));
        let connection = chats.connection().clone();
        self.asking = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let answered = answer.await;
                let is_waiting = this.update_in(cx, |this, window, cx| {
                    this.is_busy = false;
                    match answered {
                        Ok(Reply::ChatImport(status)) => {
                            this.has_signed_in(status.sign_in, window, cx);
                        }
                        Ok(_) => this.failed("Update Mycelium Runtime on this machine first."),
                        Err(error) if is_sign_in => {
                            this.address_error = Some(error.to_string().into());
                        }
                        Err(error) => this.failed(error.to_string()),
                    }
                    cx.notify();
                    matches!(this.sign_in, Some(SignIn::Waiting(_)))
                });
                if !is_waiting.unwrap_or(false) {
                    return;
                }

                cx.background_executor().timer(LOOK_AGAIN).await;
                answer = connection.request(Command::ImportChats(Request::Read));
            }
        }));
        cx.notify();
    }

    fn has_signed_in(&mut self, sign_in: SignIn, window: &mut Window, cx: &mut Context<Self>) {
        let needed_address = self.needs_address();
        let was_signed_in = matches!(self.sign_in, Some(SignIn::SignedIn { .. }));
        let is_signed_in = matches!(sign_in, SignIn::SignedIn { .. });
        self.sign_in = Some(sign_in);
        if is_signed_in && !was_signed_in {
            self.find(cx);
        }

        if self.needs_address() && !needed_address {
            self.address
                .update(cx, |address, cx| address.focus(window, cx));
        }
    }

    fn needs_address(&self) -> bool {
        matches!(self.sign_in, Some(SignIn::SignedOut | SignIn::Failed(_)))
    }

    fn is_looking(&self) -> bool {
        let is_signed_in = matches!(self.sign_in, Some(SignIn::SignedIn { .. }));
        is_signed_in && !matches!(self.offer, Offer::Agents(_))
    }

    fn failed(&mut self, reason: impl Into<SharedString>) {
        self.offer = Offer::Failed(reason.into());
    }

    fn find(&mut self, cx: &mut Context<Self>) {
        self.request += 1;
        self.offer = Offer::Arriving(Vec::new());
        self.chosen.clear();
        self.error = None;
        let request = self.request;
        self.channel
            .read(cx)
            .send(&FromWindow::FindInMycelium { request });
        cx.notify();
    }

    fn hear(&mut self, heard: Heard<FromServer>, cx: &mut Context<Self>) {
        match heard {
            Heard::Opened => {
                if self.is_looking() {
                    self.find(cx);
                }
            }
            Heard::Unreachable(reason) if self.is_looking() => {
                self.failed(reason);
            }
            Heard::Said(FromServer::InMycelium { request, found }) if request == self.request => {
                if let Offer::Arriving(agents) = &mut self.offer {
                    agents.push(*found);
                }
            }
            Heard::Said(FromServer::Done { request }) if request == self.request => {
                if let Offer::Arriving(agents) = &mut self.offer {
                    let agents = std::mem::take(agents);
                    let new = agents.iter().filter(|found| found.state == State::New);
                    self.chosen = new.map(|found| found.start.agent).collect();
                    self.offer = Offer::Agents(agents);
                }
            }
            Heard::Said(FromServer::MyceliumNeeds { request, needs })
                if request == self.request =>
            {
                match needs {
                    Needs::SignIn => self.sign_in = Some(SignIn::SignedOut),
                    Needs::Update => self.offer = Offer::TooOld,
                }
            }
            Heard::Said(FromServer::Refused { request, message }) if request == self.request => {
                self.failed(message);
            }
            _ => return,
        }

        cx.notify();
    }

    /// Gives up a sign-in that has not finished. A finished one serves other imports.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.asking = None;
        if self.is_busy || matches!(self.sign_in, Some(SignIn::Waiting(_))) {
            let cancel = Command::ImportChats(Request::CancelSignIn);
            let chats = self.swarm.read(cx).chats().read(cx);
            drop(chats.connection().request(cancel));
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        window.close_dialog(cx);
    }

    /// Does what the main button does, if there is one.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy || !window.has_active_dialog(cx) {
            return;
        }

        match &self.offer {
            _ if self.imported.is_some() => self.close(window, cx),
            Offer::Failed(_) => {
                self.sign_in = None;
                self.offer = Offer::Arriving(Vec::new());
                self.ask(Request::Read, window, cx);
            }
            _ if self.needs_address() => self.start_sign_in(window, cx),
            Offer::Agents(agents) if agents.iter().any(can_come) => self.import(cx),
            Offer::TooOld => {
                self.has_signed_in(SignIn::SignedOut, window, cx);
                cx.notify();
            }
            Offer::Agents(_) | Offer::Arriving(_) => {}
        }
    }

    fn start_sign_in(&mut self, window: &Window, cx: &mut Context<Self>) {
        let address = self.address.read(cx).value().trim().to_owned();
        if address.is_empty() {
            self.address_error = Some("Enter the address of Mycelium".into());
            cx.notify();
            return;
        }

        self.address_error = None;
        self.offer = Offer::Arriving(Vec::new());
        self.ask(Request::SignIn { address }, window, cx);
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        if self.chosen.is_empty() {
            self.error = Some("Choose at least one agent".into());
            cx.notify();
            return;
        }

        let Offer::Agents(agents) = &self.offer else {
            return;
        };
        let is_chosen = |found: &&Found| self.chosen.contains(&found.start.agent);
        let chosen: Vec<Found> = agents.iter().filter(is_chosen).cloned().collect();
        self.swarm.update(cx, |swarm, cx| {
            for found in &chosen {
                swarm.act(Action::Import(Box::new(found.start.clone())), cx);
            }
        });
        self.imported = Some(chosen);
        cx.notify();
    }

    fn tick(&mut self, agent: AgentId, is_on: bool, cx: &mut Context<Self>) {
        if is_on {
            self.chosen.insert(agent);
        } else {
            self.chosen.remove(&agent);
        }

        self.error = None;
        cx.notify();
    }

    fn from(&self, cx: &App) -> Div {
        let name: SharedString = match &self.sign_in {
            Some(SignIn::SignedIn { address }) => {
                let host = address
                    .split_once("://")
                    .map_or(&**address, |(_, host)| host);
                format!("Mycelium, {host}").into()
            }
            _ => "Mycelium".into(),
        };
        let button = select("from", "From", None, name.clone(), cx);
        field(
            "From",
            pick(button, vec![(name, (), true)], |(), _, _| ()),
            cx,
        )
    }

    fn picture(&self, found: &Found, cx: &App) -> Div {
        let colour = self.swarm.read(cx).colour(found.start.group, cx);
        agent_picture(found.start.agent, colour, PICTURE)
    }

    /// `is_narrow` puts when and where an agent runs under its name.
    fn agents(&self, agents: &[Found], is_narrow: bool, cx: &mut Context<Self>) -> Div {
        let muted = palette(cx).muted;
        let rows = agents.iter().enumerate().map(|(place, found)| {
            let (agent, name) = (found.start.agent, found.start.name.clone());
            let note = self.note(found, cx);
            let tick = Checkbox::new(("agent", place))
                .accessibility_label(format!("{name}, {note}"))
                .checked(self.chosen.contains(&agent))
                .disabled(!can_come(found))
                .on_change(cx.listener(move |this, is_on: &bool, _, cx| {
                    this.tick(agent, *is_on, cx);
                }));
            let note = div()
                .min_w_0()
                .text_size(text(px(13.), cx))
                .text_color(muted)
                .child(note);
            let said = div().flex_1().min_w_0();
            let said = if is_narrow {
                said.v_flex().child(name).child(note)
            } else {
                said.h_flex()
                    .gap(px(12.))
                    .child(div().flex_1().min_w_0().child(name))
                    .child(note.flex_1().text_right())
            };
            div()
                .h_flex()
                .gap(px(12.))
                .min_h(px(40.))
                .py(px(4.))
                .child(tick)
                .child(self.picture(found, cx))
                .child(said)
        });
        let rows: Vec<Div> = rows.collect();
        div().v_flex().children(rows)
    }

    /// When and where it runs, or why it cannot come.
    fn note(&self, found: &Found, cx: &App) -> String {
        match &found.state {
            State::New => {
                let swarm = self.swarm.read(cx);
                let duty = &found.start.duty;
                let machines = duty.works_on.iter().map(|place| &place.machine);
                let machines: BTreeSet<_> = machines.collect();
                let names = machines
                    .into_iter()
                    .map(|machine| swarm.machine_name(machine, cx));
                let runs = duty.timer.map(words::on_timer);
                runs.into_iter().chain(names).collect::<Vec<_>>().join(", ")
            }
            State::Here { differs } if differs.is_empty() => "Already here".to_owned(),
            State::Here { differs } => {
                let parts: Vec<String> = differs.iter().map(|part| name_of(*part).into()).collect();
                format!("Already here, with another {}", words::all_of(&parts))
            }
            State::Deleted => "Deleted here".to_owned(),
        }
    }

    fn result(&self, imported: &[Found], is_narrow: bool, cx: &mut Context<Self>) -> Div {
        let rows = imported.iter().enumerate();
        let rows: Vec<Div> = rows
            .map(|(place, found)| self.shown_result(place, found, is_narrow, cx))
            .collect();
        let done = main_button("done", "Done", cx)
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(div().v_flex().children(rows))
            .child(footer().mt(px(2.)).child(done))
    }

    fn shown_result(&self, place: usize, found: &Found, is_narrow: bool, cx: &App) -> Div {
        let colours = *palette(cx);
        let agent = found.start.agent;
        let (said, colour) = match self.refused.get(&agent) {
            Some(reason) => (reason.to_string(), colours.bad),
            None => (what_came_of(found), colours.warning),
        };
        let label = format!("{}: {said}", found.start.name);
        let shown = div()
            .flex()
            .min_w_0()
            .gap(px(8.))
            .text_size(text(px(13.), cx))
            .text_color(colours.muted)
            .child(
                icon(icons::WARNING)
                    .size(px(16.))
                    .mt(px(2.))
                    .flex_none()
                    .text_color(colour),
            )
            .child(div().flex_1().min_w_0().child(said));
        let name = div().mt(px(2.)).child(found.start.name.clone());
        let spoken_result =
            |shown: Div| spoken(shown, ("result", place), Role::Label, label).mt(px(3.));
        let said = div().flex_1().min_w_0();
        let said = if is_narrow {
            said.v_flex().child(name).child(spoken_result(shown))
        } else {
            said.flex()
                .gap(px(12.))
                .child(name.w(text(NAME, cx)).flex_none())
                .child(spoken_result(shown.flex_1()))
        };
        div()
            .flex()
            .items_start()
            .gap(px(12.))
            .py(px(7.))
            .child(self.picture(found, cx))
            .child(said)
    }

    /// What there is to do now, with the main button for it.
    fn choice(&self, is_narrow: bool, cx: &mut Context<Self>) -> Div {
        let main = |id: &'static str, label: String, cx: &mut Context<Self>| {
            let button = main_button(id, label, cx)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)));
            busy(button, self.is_busy)
        };
        let (content, main) = match (&self.sign_in, &self.offer) {
            (_, Offer::Failed(reason)) => (
                problem("import", reason.clone(), cx).into_any_element(),
                Some(main("again", "Try again".to_owned(), cx)),
            ),
            (None, _) => (
                working("looking", "Asking Mycelium Runtime", cx).into_any_element(),
                None,
            ),
            (Some(SignIn::Waiting(page)), _) => {
                let code = page.code.as_ref().map(Secret::expose);
                let steps = sign_in_steps(page.address.expose(), code, cx);
                (steps.into_any_element(), None)
            }
            (Some(SignIn::SignedOut | SignIn::Failed(_)), _) => {
                let failed = match &self.sign_in {
                    Some(SignIn::Failed(reason)) => Some(SharedString::from(reason.clone())),
                    _ => None,
                };
                let error = self.address_error.clone().or(failed);
                let address = text_field("Address", &self.address, error.as_ref(), cx);
                let sign_in = main("sign-in", "Sign in".to_owned(), cx);
                (address.into_any_element(), Some(sign_in))
            }
            (_, Offer::Arriving(_)) => (
                working("looking", "Looking for agents", cx).into_any_element(),
                None,
            ),
            (_, Offer::TooOld) => {
                let reason =
                    "This Mycelium is too old to give its agents. Update it, then sign in again.";
                (
                    problem("import", reason, cx).into_any_element(),
                    Some(main("again", "Sign in again".to_owned(), cx)),
                )
            }
            (_, Offer::Agents(found)) if found.is_empty() => {
                let said = "No agent in Mycelium has a duty";
                let nothing = div().text_color(palette(cx).muted).child(said);
                let nothing = spoken(nothing, "nothing", Role::Status, said);
                (nothing.into_any_element(), None)
            }
            (_, Offer::Agents(found)) => {
                let label = match self.chosen.len() {
                    0 => "Import agents".to_owned(),
                    count => format!("Import {}", agents(count)),
                };
                let import = main("import", label, cx);
                let import = unavailable(import, !found.iter().any(can_come));
                let agents = self.agents(found, is_narrow, cx);
                (agents.into_any_element(), Some(import))
            }
        };
        let cancel = quiet_button("cancel", "Cancel", cx)
            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)));
        div()
            .v_flex()
            .gap(px(14.))
            .child(self.from(cx))
            .child(content)
            .children(self.error.clone().map(|it| problem("choice", it, cx)))
            .child(footer().mt(px(2.)).child(cancel).children(main))
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_narrow = window.viewport_size().width < NARROW;
        let content = match &self.imported {
            Some(imported) => self.result(imported, is_narrow, cx),
            None => self.choice(is_narrow, cx),
        };
        content.id("import-dialog").test_support()
    }
}

fn can_come(found: &Found) -> bool {
    found.state == State::New
}

fn agents(count: usize) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} agent{end}")
}

fn name_of(part: Part) -> &'static str {
    match part {
        Part::Name => "name",
        Part::Group => "group",
        Part::Duty => "duty",
        Part::Instructions => "role",
        Part::Timer => "timer",
        Part::Pushed => "branch to wait for",
        Part::Folders => "folder",
        Part::TokenLimit => "token limit",
    }
}

fn what_came_of(found: &Found) -> String {
    let paused = if found.runs_there {
        "Paused. It still runs in Mycelium."
    } else {
        "Paused."
    };
    let left_out = found.left_out.iter();
    let left_out = left_out.map(|left_out| {
        let reason = left_out.reason.trim_end_matches('.');
        format!("{} ({reason})", uncapitalised(&left_out.what))
    });
    let left_out: Vec<String> = left_out.collect();
    if left_out.is_empty() {
        return paused.to_owned();
    }

    format!("{paused} Left out: {}.", words::all_of(&left_out))
}

fn uncapitalised(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(|first| first.to_lowercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

#![allow(clippy::unwrap_used, dead_code)]

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Pixels, TestAppContext, Window,
    base::Root,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use jiff::ZonedDateTime;
use memory_protocol::message::{self as memories, Everything};
use runtime_client::{Answer, Connection, Lost, Remedy, Request, Update};
use runtime_protocol::{
    account::AccountModels,
    app::{self, Address, ChannelId},
    client::RequestError,
    command::{ChatSummary, Command, CommandError, ErrorReason, FromServer, MachineSummary, Reply},
    id::{AccountId, ChatId, GroupId, HarnessId, MachineId, ModelId, RouteId, Tag, Timestamp},
    import::{self, SignIn},
    log::{ChatFolder, Status},
    notifications::Request as Notification,
    raw::RawJson,
    settings::{Group, GroupPolicy, PlaceChoice, Route, RouteChoice, RouteStep, SettingId},
};
use serde::Serialize;
use swarm_app::{
    swarm::{Refused, Swarm},
    window::SwarmWindow,
};
use swarm_protocol::{
    TAG,
    action::{Action, Actor, NewTalk, Say, Start, act},
    agent::{Agent, Duty},
    book::Book,
    id::{AgentId, MessageId, TalkId},
    import::Found,
    time::{DAY, HOUR},
    window::{self, FromWindow, Needs, Reach},
};
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use ui_chat::{chats::Chats, outbox::Outbox, view::SIZES};

/// Monday 28 December 2026, 14:00 UTC.
pub const NOW: Timestamp = Timestamp(20_815 * DAY + 14 * HOUR);
pub const WIDE: Pixels = px(1280.);
pub const NARROW: Pixels = px(360.);
const MEMORIES: ChannelId = ChannelId(1000);
const IMPORTS: u64 = 2000;

type Settings = Vec<(SettingId, Option<RawJson>)>;

/// What Runtime was asked to change, and where to answer.
pub struct Change {
    pub settings: Settings,
    pub based_on: Settings,
    pub answer: oneshot::Sender<Answer>,
}

/// The window, and both Runtime and the server of Swarm at its other end.
pub struct Screen {
    requests: mpsc::UnboundedReceiver<Request>,
    updates: mpsc::UnboundedSender<Update>,
    window: AnyWindowHandle,
    pub swarm: Entity<Swarm>,
    /// What the store holds.
    pub book: Book,
    version: u64,
    pub reach: Reach,
    pub chats: Vec<ChatSummary>,
    /// Chats that Runtime lists only to those who ask for the ones of every app.
    pub others: Vec<ChatSummary>,
    machines: Vec<MachineSummary>,
    pub settings: Vec<(SettingId, RawJson)>,
    pub work: GroupId,
    /// Actions that the server has not answered.
    pub asked: Vec<(u64, Action)>,
    /// Changes of settings that Runtime has not answered.
    pub changes: Vec<Change>,
    /// Why something was not done, as the window was told.
    pub refusals: Rc<RefCell<Vec<String>>>,
    channel: u64,
    /// What the server of Memories has.
    pub memories: Everything,
    pub is_open: bool,
    /// How many channels were opened for an import, beside that of the window.
    imports: u64,
    /// How far a person is with the sign-in to Mycelium.
    pub sign_in: SignIn,
    /// What Runtime was asked about that sign-in, but for reading it.
    pub sign_ins: Vec<import::Request>,
    /// What the server finds in Mycelium.
    pub in_mycelium: Result<Vec<Found>, Needs>,
    /// Why no channel can be opened.
    pub closed_for: Option<&'static str>,
    /// How often Runtime was to be replaced by the one of this app.
    pub restarts: usize,
    /// What the window told the server about what it has in front.
    pub told: Vec<Notification>,
    now: Rc<Cell<Timestamp>>,
    _files: (TempDir, TempDir),
}

impl Screen {
    pub fn new(width: Pixels, cx: &mut TestAppContext) -> Self {
        Self::sized(width, px(720.), cx)
    }

    pub fn sized(width: Pixels, height: Pixels, cx: &mut TestAppContext) -> Self {
        let (look, unsent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = look.path().join("appearance.json");
        cx.update(gpui_kit::init);
        cx.update(|cx| ui_appearance::init(file, SIZES, cx));
        let (outbox, saving) = Outbox::open(unsent.path().to_owned()).unwrap();
        cx.background_executor.spawn(saving).detach();
        let (connection, requests) = Connection::new();
        let (updates, received) = mpsc::unbounded_channel();
        let chats = cx.new(|cx| Chats::new(connection, received, outbox, Tag::new(TAG), cx));
        let now = Rc::new(Cell::new(NOW));
        let clock = now.clone();
        let swarm = cx.new(|cx| Swarm::new(chats.clone(), Rc::new(move || clock.get()), cx));
        let refusals = Rc::new(RefCell::new(Vec::new()));
        let heard = refusals.clone();
        cx.update(|cx| {
            cx.subscribe(&swarm, move |_, refused: &Refused, _| {
                heard.borrow_mut().push(refused.message.clone());
            })
            .detach();
        });
        let shown = swarm.clone();
        let window = cx.open_window(size(width, height), |window, cx| {
            let view = cx.new(|cx| {
                let settings = "/nowhere/runtime_app".into();
                let now = Rc::new(ZonedDateTime::now);
                SwarmWindow::new(chats, shown, settings, now, window, cx)
            });
            Root::new(view, window, cx)
        });
        let work = GroupId::generate();
        let route = RouteId::generate();
        Self {
            requests,
            updates,
            window: window.into(),
            swarm,
            book: Book::default(),
            version: 0,
            reach: Reach::Store,
            chats: Vec::new(),
            others: Vec::new(),
            machines: vec![machine("atlas", true), machine("orion", false)],
            settings: vec![
                (SettingId::Route(route), RawJson::of(&everyday()).unwrap()),
                (
                    SettingId::Group(None),
                    RawJson::of(&group("No Group", route)).unwrap(),
                ),
                (
                    SettingId::Group(Some(work)),
                    RawJson::of(&group("Work", route)).unwrap(),
                ),
            ],
            work,
            asked: Vec::new(),
            changes: Vec::new(),
            refusals,
            channel: 0,
            memories: Everything::default(),
            is_open: false,
            imports: 0,
            sign_in: SignIn::SignedOut,
            sign_ins: Vec::new(),
            in_mycelium: Ok(Vec::new()),
            closed_for: None,
            restarts: 0,
            told: Vec::new(),
            now,
            _files: (look, unsent),
        }
    }

    pub fn connect(&mut self, cx: &mut TestAppContext) {
        self.updates.send(Update::Connected).unwrap();
        self.settle(cx);
    }

    /// Connects to a Runtime that is not the one of this app.
    pub fn connect_to_other(&mut self, reason: &str, cx: &mut TestAppContext) {
        self.updates.send(Update::Connected).unwrap();
        let other = Lost {
            reason: reason.to_owned(),
            remedy: Some(Remedy::Restart),
        };
        self.updates.send(Update::OtherServer(other)).unwrap();
        self.settle(cx);
    }

    pub fn set_now(&self, now: Timestamp) {
        self.now.set(now);
    }

    /// Answers everything the window asks, until it asks nothing more. Actions
    /// wait for [`Screen::confirm`] or [`Screen::refuse`].
    pub fn settle(&mut self, cx: &mut TestAppContext) {
        loop {
            cx.run_until_parked();
            let Ok(request) = self.requests.try_recv() else {
                return;
            };
            match request {
                Request::Command { command, answer } => self.answer(command, answer),
                Request::RestartRuntime => self.restarts += 1,
                _ => panic!("not a command"),
            }
        }
    }

    fn answer(&mut self, command: Command, answer: oneshot::Sender<Answer>) {
        let reply = match command {
            Command::FollowChats { .. } => Ok(Reply::Chats(self.chats.clone())),
            Command::ListChats { tags } if tags.is_empty() => {
                let all = self.chats.iter().chain(&self.others);
                Ok(Reply::Chats(all.cloned().collect()))
            }
            Command::ListHarnesses => Ok(Reply::Harnesses(Vec::new())),
            Command::FollowNetwork => Ok(Reply::Done),
            Command::ListMachines => Ok(Reply::Machines(self.machines.clone())),
            Command::ReadSettings => Ok(Reply::Settings(self.settings.clone())),
            Command::ListModels { account, .. } => Ok(Reply::Models(AccountModels {
                account,
                harnesses: Vec::new(),
                models: Some(Vec::new()),
                may_have_more: false,
                read_at: None,
            })),
            Command::Follow { .. } => Ok(Reply::Following {
                newest: None,
                status: Status::Idle,
                progress: None,
                context: None,
            }),
            Command::ChangeSettings { changes, based_on } => {
                self.changes.push(Change {
                    settings: changes,
                    based_on,
                    answer,
                });
                return;
            }
            Command::App(app::Command::OpenChannel { app, .. })
                if app.to_string() == memory_protocol::APP =>
            {
                Ok(Reply::App(app::Reply::ChannelOpened { channel: MEMORIES }))
            }
            Command::App(app::Command::Send { channel, message }) if channel == MEMORIES => {
                if matches!(message.read(), Ok(memories::FromWindow::Open)) {
                    self.say_memories();
                }

                Ok(Reply::Done)
            }
            Command::App(app::Command::OpenChannel { machine, .. }) if self.is_open => {
                assert_eq!(machine, None, "only this machine is signed in");
                self.imports += 1;
                let channel = ChannelId(IMPORTS + self.imports);
                Ok(Reply::App(app::Reply::ChannelOpened { channel }))
            }
            Command::App(app::Command::Send { channel, message })
                if channel == ChannelId(IMPORTS + self.imports) =>
            {
                self.find_in_mycelium(channel, &message.read().unwrap());
                Ok(Reply::Done)
            }
            Command::ImportChats(request) => {
                self.answer_import(request);
                Ok(Reply::ChatImport(import::Status {
                    agents: Vec::new(),
                    sign_in: self.sign_in.clone(),
                    run: None,
                }))
            }
            Command::App(app::Command::OpenChannel { app, .. }) => {
                assert_eq!(app.to_string(), TAG);
                match self.closed_for {
                    Some(reason) => Err(refusal(reason)),
                    None => {
                        self.channel += 1;
                        self.is_open = true;
                        let channel = ChannelId(self.channel);
                        Ok(Reply::App(app::Reply::ChannelOpened { channel }))
                    }
                }
            }
            Command::App(app::Command::Send { channel, message }) => {
                assert_eq!(channel, ChannelId(self.channel), "it was closed");
                self.hear(message.read().unwrap());
                Ok(Reply::Done)
            }
            Command::Notifications(request) => {
                self.told.push(request);
                Ok(Reply::Done)
            }
            _ => Err(refusal("No test needs this")),
        };
        let _ = answer.send(reply);
    }

    fn answer_import(&mut self, request: import::Request) {
        match &request {
            import::Request::Read => return,
            import::Request::CancelSignIn => self.sign_in = SignIn::SignedOut,
            _ => {}
        }

        self.sign_ins.push(request);
    }

    fn find_in_mycelium(&self, channel: ChannelId, message: &FromWindow) {
        let FromWindow::FindInMycelium { request } = *message else {
            panic!("{message:?} is not about an import");
        };
        match &self.in_mycelium {
            Ok(agents) => {
                for found in agents {
                    let found = Box::new(found.clone());
                    self.say_on(channel, &window::FromServer::InMycelium { request, found });
                }

                self.say_on(channel, &window::FromServer::Done { request });
            }
            Err(needs) => {
                let needs = *needs;
                self.say_on(
                    channel,
                    &window::FromServer::MyceliumNeeds { request, needs },
                );
            }
        }
    }

    fn hear(&mut self, message: FromWindow) {
        match message {
            FromWindow::Open => {
                self.say(&window::FromServer::Reach(self.reach));
                self.send_records(Vec::new());
            }
            FromWindow::Act { request, action } => self.asked.push((request, action)),
            FromWindow::Next
            | FromWindow::ListFiles { .. }
            | FromWindow::ReadFile { .. }
            | FromWindow::FindInMycelium { .. } => {}
        }
    }

    fn say_memories(&self) {
        let memories = self.memories.memories.iter();
        let all = memories::Update {
            memories: memories
                .map(|(id, memory)| (*id, Some(memory.clone())))
                .collect(),
            ..memories::Update::default()
        };
        self.say_on(MEMORIES, &memories::ToWindow::Update(all));
        self.say_on(
            MEMORIES,
            &memories::ToWindow::Store(memories::Store::InReach),
        );
    }

    fn say(&self, message: &window::FromServer) {
        self.say_on(ChannelId(self.channel), message);
    }

    fn say_on(&self, channel: ChannelId, message: &impl Serialize) {
        let message = app::Event::Message {
            channel,
            message: RawJson::of(message).unwrap(),
        };
        self.receive(FromServer::App(message));
    }

    pub fn receive(&self, message: FromServer) {
        self.updates.send(Update::Message(message)).unwrap();
    }

    fn send_records(&self, gone: Vec<Address>) {
        self.say(&window::FromServer::Records {
            changed: self.book.records(),
            gone,
            more: false,
        });
    }

    pub fn close_channel(&mut self) {
        self.is_open = false;
        self.receive(FromServer::App(app::Event::ChannelClosed {
            channel: ChannelId(self.channel),
            reason: None,
        }));
    }

    /// Something happens in the store, which the window learns with
    /// [`Screen::connect`] or [`Screen::tell`]. Returns what is gone.
    pub fn happen(&mut self, by: Actor, action: &Action) -> Vec<Address> {
        let changes = act(&self.book, by, action, self.now.get()).unwrap();
        self.version += 1;
        self.book.apply(&changes, self.version);
        let gone = changes.into_iter().filter(|change| change.value.is_none());
        gone.map(|change| change.address).collect()
    }

    pub fn tell(&mut self, cx: &mut TestAppContext) {
        self.send_records(Vec::new());
        self.settle(cx);
    }

    /// The server does the oldest action it was asked for.
    pub fn confirm(&mut self, cx: &mut TestAppContext) -> Action {
        self.settle(cx);
        let (request, action) = self.asked.remove(0);
        let gone = self.happen(Actor::Person, &action);
        self.send_records(gone);
        self.say(&window::FromServer::Done { request });
        self.settle(cx);
        action
    }

    pub fn refuse(&mut self, message: &str, cx: &mut TestAppContext) -> Action {
        self.settle(cx);
        let (request, action) = self.asked.remove(0);
        let message = message.to_owned();
        self.say(&window::FromServer::Refused { request, message });
        self.settle(cx);
        action
    }

    pub fn start(&mut self, name: &str, by: Actor, group: Option<GroupId>) -> AgentId {
        let agent = AgentId::generate();
        let start = Start {
            agent,
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty: duty(),
            instructions: String::new(),
        };
        self.happen(by, &Action::Start(Box::new(start)));
        self.rest(agent);
        agent
    }

    pub fn talk(&mut self, from: AgentId, with: AgentId, text: &str) -> TalkId {
        let talk = self.talk_by(Actor::Agent(from), [from, with], text);
        self.rest(with);
        talk
    }

    pub fn talk_by<const N: usize>(
        &mut self,
        by: Actor,
        members: [AgentId; N],
        text: &str,
    ) -> TalkId {
        let talk = TalkId::generate();
        let say = Say {
            message: MessageId::generate(),
            text: text.into(),
            link: None,
            talk,
            start: Some(NewTalk {
                title: "Release harbour before billing?".into(),
                members: BTreeSet::from(members),
            }),
        };
        self.happen(by, &Action::Say(Box::new(say)));
        talk
    }

    /// Takes away why it would start.
    fn rest(&mut self, agent: AgentId) {
        let kept = self.book.agents.get_mut(&agent).unwrap();
        kept.value.waiting.clear();
        kept.written = RawJson::of(&kept.value).unwrap();
    }

    /// Another window changes the group "Work", which this window learns with
    /// [`FromServer::NetworkChanged`].
    pub fn change_work(&mut self, change: impl FnOnce(&str) -> String) -> RawJson {
        let id = SettingId::Group(Some(self.work));
        let mut settings = self.settings.iter_mut();
        let (_, value) = settings.find(|(known, _)| *known == id).unwrap();
        *value = RawJson::parse(change(value.as_str())).unwrap();
        value.clone()
    }

    pub fn agent(&self, agent: AgentId) -> &Agent {
        self.book.agent(agent).unwrap()
    }

    /// A machine has started the chat of the agent.
    pub fn has_chat(&mut self, agent: AgentId, status: Status) {
        let kept = &self.book.agents[&agent];
        self.chats.push(ChatSummary {
            tags: BTreeSet::from([Tag::new(TAG)]),
            status,
            ..chat(kept.value.chat, kept.group())
        });
    }

    /// Does something, and draws the window once everything has settled.
    pub fn act<R>(
        &mut self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        self.settle(cx);
        let result = cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        });
        self.settle(cx);
        result.unwrap()
    }

    pub fn sees(&mut self, label: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| !window.find_all_by_label(label).is_empty())
    }

    /// Everything whose name starts like this.
    pub fn starting_with(&mut self, start: &str, cx: &mut TestAppContext) -> Vec<String> {
        self.act(cx, |window, _| {
            let elements = window.elements();
            let labels = elements.iter().filter_map(|element| element.label());
            labels
                .filter(|label| label.starts_with(start))
                .map(ToOwned::to_owned)
                .collect()
        })
    }

    /// Where it is, or the leftmost of several with this name.
    pub fn place(&mut self, label: &str, cx: &mut TestAppContext) -> Bounds<Pixels> {
        self.act(cx, |window, _| {
            let found = window.find_all_by_label(label);
            let places = found.iter().map(|element| element.bounds());
            let left = |place: &Bounds<Pixels>| place.left().as_f32();
            let leftmost = places.min_by(|one, other| left(one).total_cmp(&left(other)));
            leftmost.unwrap_or_else(|| panic!("nothing is called {label}"))
        })
    }

    pub fn click(&mut self, label: &str, cx: &mut TestAppContext) {
        let place = self.place(label, cx).center();
        self.act(cx, |window, cx| window.drag(place, place, cx));
    }

    pub fn click_id(&mut self, id: &'static str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.click(id, cx));
    }

    pub fn write(&mut self, label: &str, text: &str, cx: &mut TestAppContext) {
        self.click(label, cx);
        self.act(cx, |window, cx| window.input(text, cx));
    }
}

pub fn chat(chat: ChatId, group: Option<GroupId>) -> ChatSummary {
    ChatSummary {
        chat,
        title: None,
        group,
        machine: None,
        place: PlaceChoice::default(),
        folder: ChatFolder::Throwaway,
        path: None,
        agent: None,
        tags: BTreeSet::new(),
        status: Status::Idle,
        last_active: Timestamp(1),
        archived: false,
        repository: None,
    }
}

pub fn duty() -> Duty {
    Duty {
        text: "Keep every machine below 80% full.".into(),
        timer: None,
        pushed: None,
        works_on: Vec::new(),
        may_start: 5,
        route: None,
        tokens_a_day: 5_000_000,
    }
}

fn refusal(message: &str) -> RequestError {
    RequestError::Refused(CommandError {
        reason: ErrorReason::Unavailable,
        message: message.to_owned(),
    })
}

fn machine(name: &str, is_this_machine: bool) -> MachineSummary {
    MachineSummary {
        machine: MachineId::new(name),
        name: name.to_owned(),
        is_this_machine,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
        updates: None,
    }
}

fn everyday() -> Route {
    Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness: HarnessId::new("claude"),
                model: ModelId::new("large"),
                account: AccountId::generate(),
                effort: None,
            }],
        }],
    }
}

fn group(name: &str, route: RouteId) -> Group {
    Group {
        name: name.to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: BTreeSet::from([MachineId::new("atlas"), MachineId::new("orion")]),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::from([route]),
        default_route: Some(route),
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

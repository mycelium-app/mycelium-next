//! What the window knows: the memories of the server, and what it waits for.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{Context, EventEmitter, Task};
use memory_protocol::{
    APP,
    connected::{AppKey, ConnectedApp},
    memory::{Memory, MemoryId, Place, Question},
    message::{Everything, FromWindow, Reply, Request, Store, ToWindow},
    person,
};
use runtime_client::{Connection, Lost, Remedy, Update};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    command::{self, ChatSummary, Command, FromServer},
    id::{AppId, ChatId, GroupId, MachineId, Timestamp},
    raw::RawJson,
    settings::{Group, SettingId},
};
use tokio::sync::mpsc;

use crate::words::Names;

const RETRY: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Connected,
    Lost(Lost),
}

/// Something the person did was not saved.
#[derive(Clone, Debug)]
pub struct Refused {
    pub message: String,
    pub again: Request,
}

struct Waiting {
    id: u64,
    request: Request,
    at: Timestamp,
}

pub struct Memories {
    connection: Connection,
    link: Link,
    other_server: Option<Lost>,
    /// With its name.
    this_machine: Option<(MachineId, String)>,
    /// By name. `None` until they were read.
    groups: Option<Vec<(GroupId, Group)>>,
    chats: BTreeMap<ChatId, String>,
    channel: Option<ChannelId>,
    /// While a channel is being opened. Dropping it gives up on that one.
    opening: Option<Task<()>>,
    /// What came on channels while the ID of the new one was not known.
    early: Vec<Event>,
    /// Why the server does not answer, for a person to read.
    unreachable: Option<String>,
    store: Option<Store>,
    /// What a new channel has sent so far, until that is everything.
    arriving: Option<Everything>,
    saved: Everything,
    /// With what waits to be saved.
    shown: Everything,
    waiting: VecDeque<Waiting>,
    last_request: u64,
}

impl EventEmitter<Refused> for Memories {}

impl Memories {
    pub fn new(
        connection: Connection,
        mut updates: mpsc::UnboundedReceiver<Update>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let handled = this.update(cx, |this, cx| this.handle(update, cx));
                if handled.is_err() {
                    return;
                }
            }
        })
        .detach();
        Self {
            connection,
            link: Link::Connecting,
            other_server: None,
            this_machine: None,
            groups: None,
            chats: BTreeMap::new(),
            channel: None,
            opening: None,
            early: Vec::new(),
            unreachable: None,
            store: None,
            arriving: None,
            saved: Everything::default(),
            shown: Everything::default(),
            waiting: VecDeque::new(),
            last_request: 0,
        }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    pub fn other_server(&self) -> Option<&Lost> {
        self.other_server.as_ref()
    }

    pub fn unreachable(&self) -> Option<&str> {
        self.unreachable.as_deref()
    }

    /// `None` until everything has arrived once.
    pub fn store(&self) -> Option<Store> {
        self.store.filter(|_| self.groups.is_some())
    }

    pub fn everything(&self) -> &Everything {
        &self.shown
    }

    /// The name of this one.
    pub fn computer(&self) -> &str {
        let machine = self.this_machine.as_ref();
        machine.map_or("this computer", |(_, name)| name)
    }

    /// Those that this machine may use, by name.
    pub fn groups(&self) -> impl Iterator<Item = &(GroupId, Group)> {
        let groups = self.groups.iter().flatten();
        groups.filter(|(_, group)| {
            let machine = self.this_machine.as_ref();
            machine.is_some_and(|(machine, _)| group.machines.contains(machine))
        })
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        let mut groups = self.groups.iter().flatten();
        groups
            .find(|(known, _)| *known == id)
            .map(|(_, group)| group)
    }

    /// Subjects of a place with how many memories are about each, by name.
    pub fn subjects(&self, place: Place) -> Vec<(&str, usize)> {
        let memories = self.shown.memories.values();
        let memories =
            memories.filter(|memory| memory.forgotten.is_none() && memory.filed.place == place);
        let mut subjects = BTreeMap::new();
        for memory in memories {
            *subjects.entry(memory.filed.subject.as_str()).or_insert(0) += 1;
        }

        let mut subjects: Vec<_> = subjects.into_iter().collect();
        subjects.sort_by_key(|(name, _)| name.to_lowercase());
        subjects
    }

    pub fn headings(&self, place: Place, subject: &str) -> BTreeSet<&str> {
        let memories = self.shown.memories.values();
        let memories = memories.filter(|memory| {
            let filed = &memory.filed;
            memory.forgotten.is_none() && filed.place == place && filed.subject == subject
        });
        memories
            .map(|memory| memory.filed.heading.as_str())
            .collect()
    }

    /// Oldest first. Without those about a memory that is not here.
    pub fn questions(&self) -> Vec<&Question> {
        let questions = self.shown.questions.values();
        let questions = questions.filter(|question| {
            let memories = question.ask.memories();
            memories.iter().all(|id| self.memory(*id).is_some())
        });
        let mut questions: Vec<&Question> = questions.collect();
        questions.sort_by_key(|question| (question.at, question.id));
        questions
    }

    /// Apps that a person can still answer, the one that asked first first.
    pub fn waiting_apps(&self, now: Timestamp) -> Vec<(&AppKey, &ConnectedApp)> {
        let apps = self.shown.apps.iter();
        let apps = apps.filter(|(_, app)| app.is_waiting(now));
        let mut apps: Vec<_> = apps.collect();
        apps.sort_by_key(|(_, app)| app.asked);
        apps
    }

    /// Apps that may use the memories, by name.
    pub fn allowed_apps(&self) -> Vec<(&AppKey, &ConnectedApp)> {
        let apps = self.shown.apps.iter();
        let apps = apps.filter(|(_, app)| app.allowed.is_some());
        let mut apps: Vec<_> = apps.collect();
        apps.sort_by_key(|(_, app)| app.name.to_lowercase());
        apps
    }

    /// `None` also if it was forgotten.
    pub fn memory(&self, id: MemoryId) -> Option<&Memory> {
        let memory = self.shown.memories.get(&id)?;
        memory.forgotten.is_none().then_some(memory)
    }

    /// Why this cannot be done now, and what to do instead.
    pub fn problem(&self, request: &Request) -> Option<String> {
        if self.channel.is_none() {
            return Some("Memories cannot be reached at the moment. Try again later".to_owned());
        }

        let update = person::update(&self.shown, request.clone(), now());
        update.err().map(|problem| problem.to_string())
    }

    /// Shows it at once and has it saved.
    pub fn ask(&mut self, request: Request, cx: &mut Context<Self>) {
        if let Some(message) = self.problem(&request) {
            cx.emit(Refused {
                message,
                again: request,
            });
            return;
        }

        self.last_request += 1;
        let waiting = Waiting {
            id: self.last_request,
            request,
            at: now(),
        };
        self.waiting.push_back(waiting);
        if self.waiting.len() == 1 {
            self.send_next();
        }

        self.show(cx);
    }

    pub fn bring_back_runtime(&mut self, remedy: Remedy, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.other_server = None;
        match remedy {
            Remedy::Start => self.connection.start_runtime(),
            Remedy::Restart => self.connection.restart_runtime(),
        }

        cx.notify();
    }

    fn handle(&mut self, update: Update, cx: &mut Context<Self>) {
        if !matches!(update, Update::Message(_)) {
            self.other_server = None;
        }

        match update {
            Update::Connected => self.connected(cx),
            Update::OtherServer(other) => self.other_server = Some(other),
            Update::Connecting => self.disconnected(Link::Connecting),
            Update::Disconnected(lost) => self.disconnected(Link::Lost(lost)),
            Update::Message(message) => self.receive(message, cx),
        }

        cx.notify();
    }

    fn connected(&mut self, cx: &mut Context<Self>) {
        self.link = Link::Connected;
        drop(self.connection.request(Command::FollowNetwork));
        self.read_network(cx);
        let tags = BTreeSet::new();
        let chats = self.connection.request(Command::FollowChats { tags });
        cx.spawn(async move |this, cx| {
            if let Ok(command::Reply::Chats(chats)) = chats.await {
                let _ = this.update(cx, |this, cx| {
                    let titles = chats.iter().map(|chat| (chat.chat, title(chat)));
                    this.chats = titles.collect();
                    cx.notify();
                });
            }
        })
        .detach();
        self.open_channel(cx);
    }

    fn disconnected(&mut self, link: Link) {
        self.link = link;
        self.channel = None;
        self.opening = None;
        self.arriving = None;
        self.early.clear();
    }

    fn read_network(&self, cx: &mut Context<Self>) {
        let machines = self.connection.request(Command::ListMachines);
        let settings = self.connection.request(Command::ReadSettings);
        cx.spawn(async move |this, cx| {
            let (machines, settings) = (machines.await, settings.await);
            let _ = this.update(cx, |this, cx| {
                if let Ok(command::Reply::Machines(machines)) = machines {
                    let mut machines = machines.into_iter();
                    let this_machine = machines.find(|machine| machine.is_this_machine);
                    this.this_machine = this_machine.map(|machine| (machine.machine, machine.name));
                }

                if let Ok(command::Reply::Settings(settings)) = settings {
                    this.groups = Some(groups(settings));
                }

                cx.notify();
            });
        })
        .detach();
    }

    fn open_channel(&mut self, cx: &mut Context<Self>) {
        if self.opening.is_some() {
            return;
        }

        self.early.clear();
        let open = app::Command::OpenChannel {
            app: AppId::new(APP),
            machine: None,
        };
        let opened = self.connection.request(Command::App(open));
        self.opening = Some(cx.spawn(async move |this, cx| {
            let opened = opened.await;
            let _ = this.update(cx, |this, cx| {
                this.opening = None;
                match opened {
                    Ok(command::Reply::App(app::Reply::ChannelOpened { channel })) => {
                        this.channel = Some(channel);
                        this.send(&FromWindow::Open);
                        this.unreachable = None;
                        this.arriving = Some(Everything::default());
                        for event in std::mem::take(&mut this.early) {
                            this.receive(FromServer::App(event), cx);
                        }
                    }
                    Ok(_) => {}
                    Err(error) => this.lost_channel(error.to_string(), cx),
                }

                cx.notify();
            });
        }));
    }

    /// Opens another one after a while, if Runtime is still there.
    fn lost_channel(&mut self, reason: String, cx: &mut Context<Self>) {
        self.channel = None;
        self.arriving = None;
        if self.link != Link::Connected {
            return;
        }

        self.unreachable = Some(reason);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RETRY).await;
            let _ = this.update(cx, |this, cx| {
                if this.link == Link::Connected && this.channel.is_none() {
                    this.open_channel(cx);
                }
            });
        })
        .detach();
    }

    fn receive(&mut self, message: FromServer, cx: &mut Context<Self>) {
        match message {
            FromServer::NetworkChanged => self.read_network(cx),
            FromServer::ChatChanged(chat) => {
                self.chats.insert(chat.chat, title(&chat));
            }
            FromServer::ChatGone { chat } => {
                self.chats.remove(&chat);
            }
            FromServer::App(event) if self.channel.is_none() => self.early.push(event),
            FromServer::App(Event::Message { channel, message }) => {
                if Some(channel) == self.channel {
                    match message.read() {
                        Ok(message) => self.take(message, cx),
                        Err(error) => log::warn!("the server sent something unreadable: {error}"),
                    }
                }
            }
            FromServer::App(Event::ChannelClosed { channel, reason })
                if Some(channel) == self.channel =>
            {
                let stopped = || "Memories stopped on this computer".to_owned();
                self.lost_channel(reason.unwrap_or_else(stopped), cx);
            }
            _ => {}
        }
    }

    fn take(&mut self, message: ToWindow, cx: &mut Context<Self>) {
        match message {
            ToWindow::Update(update) => {
                self.arriving
                    .as_mut()
                    .unwrap_or(&mut self.saved)
                    .apply(update);
                self.send(&FromWindow::Applied);
            }
            ToWindow::Store(store) => {
                self.store = Some(store);
                if let Some(arrived) = self.arriving.take() {
                    self.saved = arrived;
                    self.send_next();
                }
            }
            ToWindow::Answer { id, reply } => {
                let mut waiting = self.waiting.iter();
                let at = waiting.position(|waiting| waiting.id == id);
                let answered = at.and_then(|at| self.waiting.remove(at));
                if answered.is_some() {
                    self.send_next();
                }

                if let (Some(answered), Reply::Refused(refused)) = (answered, reply) {
                    cx.emit(Refused {
                        message: refused.message,
                        again: answered.request,
                    });
                }
            }
        }

        self.show(cx);
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        let mut shown = self.saved.clone();
        for waiting in &self.waiting {
            if let Ok(update) = person::update(&shown, waiting.request.clone(), waiting.at) {
                shown.apply(update);
            }
        }

        self.shown = shown;
        cx.notify();
    }

    /// Sends the first that waits. The next goes with its answer, so that a long
    /// import never fills the channel.
    fn send_next(&self) {
        if let Some(waiting) = self.waiting.front() {
            self.send(&FromWindow::Ask {
                id: waiting.id,
                request: waiting.request.clone(),
            });
        }
    }

    /// Whether it arrives shows in what comes back.
    fn send(&self, message: &FromWindow) {
        let (Some(channel), Ok(message)) = (self.channel, RawJson::of(message)) else {
            return;
        };
        let send = app::Command::Send { channel, message };
        drop(self.connection.request(Command::App(send)));
    }
}

impl Names for Memories {
    fn chat(&self, chat: ChatId) -> Option<&str> {
        self.chats.get(&chat).map(String::as_str)
    }

    fn place(&self, place: Place) -> &str {
        match place {
            Place::EveryGroup => "Every group",
            Place::Group(group) => {
                let group = self.group(group);
                group.map_or("A group that is gone", |group| &group.name)
            }
        }
    }
}

fn groups(settings: Vec<(SettingId, RawJson)>) -> Vec<(GroupId, Group)> {
    let groups = settings.into_iter().filter_map(|(id, value)| match id {
        SettingId::Group(Some(id)) => Some((id, value.read::<Group>().ok()?)),
        _ => None,
    });
    let mut groups: Vec<_> = groups.collect();
    groups.sort_by_key(|(id, group)| (group.name.to_lowercase(), *id));
    groups
}

/// As the list of chats shows it.
fn title(chat: &ChatSummary) -> String {
    let title = chat.title.as_deref().unwrap_or_default();
    let mut lines = title.lines().map(str::trim);
    let line = lines.find(|line| !line.is_empty());
    line.unwrap_or("Untitled chat").to_owned()
}

fn now() -> Timestamp {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let since = since.unwrap_or_default().as_millis();
    Timestamp(u64::try_from(since).unwrap_or(u64::MAX))
}

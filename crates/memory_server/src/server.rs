use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use memory_protocol::{
    draft::Problem,
    memory::Place,
    message::{FromWindow, Refused, Reply, Request, Store as Reach, ToWindow, Update},
    person,
};
use runtime_client::app::{
    BoxFuture, Caller, RequestError, Runtime, Tool, ToolError, ToolOutput, Tools,
};
use runtime_protocol::{
    app::{self, Change, ChannelId, Event, OpenedBy},
    command::{Command, ErrorReason, FromServer},
    id::{GroupId, MachineId, Timestamp},
    raw::RawJson,
    settings::{Group, SettingId},
};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{MissedTickBehavior, interval, sleep, timeout},
};

use crate::{
    expire,
    store::{Store, StoreError},
    tools::{self, Called, Groups, KnownGroup},
    view::{View, visible},
};

const RETRY: Duration = Duration::from_secs(2);
/// Runtime waits 45 seconds for the answer to an agent.
const PATIENCE: Duration = Duration::from_secs(20);
const EXPIRE_EVERY: Duration = Duration::from_hours(1);
/// How often to work something out again when another machine was faster.
const ATTEMPTS: usize = 5;

/// Serves agents and windows until Runtime closes the connection.
pub async fn run(
    runtime: Runtime,
    mut messages: mpsc::UnboundedReceiver<FromServer>,
) -> Result<(), StoreError> {
    let server = Arc::new(Server {
        runtime,
        memories: Mutex::new(Memories {
            store: Store::default(),
            groups: None,
            network: 0,
            machine: None,
            is_read: false,
            is_in_reach: true,
        }),
        changed: watch::Sender::new(()),
        groups_changed: watch::Sender::new(()),
        network_changed: Notify::new(),
        saving: tokio::sync::Mutex::new(()),
    });
    tokio::spawn(server.clone().follow_groups());
    let mut windows = BTreeMap::new();
    let mut following: Option<BoxFuture<'static, ()>> = None;
    let mut is_followed = false;
    let mut expiry = interval(EXPIRE_EVERY);
    expiry.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        // Every record that was sent before the answer to `Follow` counts first.
        if is_followed && messages.is_empty() {
            is_followed = false;
            server.memories().is_read = true;
            server.changed.send_replace(());
            expiry.reset_immediately();
        }

        tokio::select! {
            biased;
            message = messages.recv() => {
                let event = match message {
                    Some(FromServer::App(event)) => event,
                    Some(FromServer::NetworkChanged) => {
                        server.network_changed.notify_one();
                        continue;
                    }
                    Some(_) => continue,
                    None => return Ok(()),
                };
                if let Event::Started(started) = &event {
                    is_followed = false;
                    following = started.network.as_ref().map(|_| {
                        let followed: BoxFuture<'static, ()> =
                            Box::pin(server.clone().follow_records());
                        followed
                    });
                }

                server.take(event, &mut windows)?;
            }
            () = async { following.as_mut().expect("it is checked").await },
                if following.is_some() =>
            {
                following = None;
                is_followed = true;
            }
            _ = expiry.tick() => {
                if server.memories().reach() == Some(Reach::InReach) {
                    tokio::spawn(server.clone().expire());
                }
            }
        }
    }
}

struct Server {
    runtime: Runtime,
    memories: Mutex<Memories>,
    /// Tells when `memories` did.
    changed: watch::Sender<()>,
    /// Tells when a group did, or the machines it is on.
    groups_changed: watch::Sender<()>,
    network_changed: Notify,
    /// Held from working out an update until it is saved.
    saving: tokio::sync::Mutex<()>,
}

struct Memories {
    store: Store,
    /// `None` until they were read.
    groups: Option<Groups>,
    /// Another one each time that Runtime starts the app in a network.
    network: u64,
    /// This one, in the network. `None` while it is in none.
    machine: Option<MachineId>,
    /// Every record has arrived once.
    is_read: bool,
    is_in_reach: bool,
}

impl Memories {
    /// `None` until everything was read.
    fn reach(&self) -> Option<Reach> {
        let is_read = self.is_read && self.groups.is_some();
        match (self.machine.is_some(), is_read, self.is_in_reach) {
            (false, _, _) => Some(Reach::NoNetwork),
            (true, false, _) => None,
            (true, true, true) => Some(Reach::InReach),
            (true, true, false) => Some(Reach::OutOfReach),
        }
    }

    /// The last copy can still be read when nothing can be saved.
    fn read(&self) -> Result<(&Store, &Groups), Problem> {
        let groups = self.groups.as_ref();
        match self.reach().zip(groups) {
            Some((Reach::InReach | Reach::OutOfReach, groups)) => Ok((&self.store, groups)),
            _ if self.machine.is_none() => {
                Err("There are no memories, because this machine is in no network".into())
            }
            _ => Err("The memories are still being read. Try again".into()),
        }
    }
}

/// The messages of each window's channel.
type Windows = BTreeMap<ChannelId, mpsc::UnboundedSender<RawJson>>;

impl Server {
    fn take(self: &Arc<Self>, event: Event, windows: &mut Windows) -> Result<(), StoreError> {
        match event {
            Event::Started(started) => {
                let mut memories = self.memories();
                memories.store = Store::default();
                memories.groups = None;
                memories.network += 1;
                memories.machine = started.network.map(|network| network.machine);
                memories.is_read = false;
                memories.is_in_reach = true;
                self.network_changed.notify_one();
            }
            Event::Record(record) => self.memories().store.take(&record)?,
            Event::RecordGone { address, version } => {
                self.memories().store.gone(&address, version)?;
            }
            Event::StoreInReach(is_in_reach) => self.memories().is_in_reach = is_in_reach,
            Event::ChannelOpened { channel, by } => match by {
                OpenedBy::Window(machine) => {
                    let (messages, received) = mpsc::unbounded_channel();
                    windows.insert(channel, messages);
                    tokio::spawn(self.clone().serve_window(channel, machine, received));
                }
                OpenedBy::Mcp => {
                    let server = self.clone();
                    tokio::spawn(async move {
                        let tools = Arc::new(ForAgents(server.clone()));
                        server.runtime.serve_tools(channel, tools).await;
                    });
                }
                OpenedBy::Server(_) => {
                    let server = self.clone();
                    tokio::spawn(async move {
                        let close = app::Command::CloseChannel { channel };
                        let _ = server.runtime.request(Command::App(close)).await;
                    });
                }
            },
            Event::Message { channel, message } => {
                if let Some(window) = windows.get(&channel) {
                    let _ = window.send(message);
                }
            }
            Event::ChannelClosed { channel, .. } => {
                windows.remove(&channel);
            }
        }

        self.changed.send_replace(());
        Ok(())
    }

    fn memories(&self) -> MutexGuard<'_, Memories> {
        self.memories.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn follow_records(self: Arc<Self>) {
        loop {
            let follow = app::Command::Follow {
                scope: None,
                prefix: String::new(),
            };
            let followed = self.runtime.request(Command::App(follow)).await;
            if followed.is_ok() {
                return;
            }

            sleep(RETRY).await;
        }
    }

    /// Keeps the names of the groups current.
    async fn follow_groups(self: Arc<Self>) {
        while self.runtime.request(Command::FollowNetwork).await.is_err() {
            sleep(RETRY).await;
        }

        loop {
            let network = self.memories().network;
            match self.runtime.request(Command::ReadSettings).await {
                Ok(runtime_protocol::command::Reply::Settings(settings)) => {
                    {
                        let mut memories = self.memories();
                        if memories.network == network {
                            memories.groups = Some(groups(settings, memories.machine.as_ref()));
                        }
                    }

                    self.groups_changed.send_replace(());
                    self.changed.send_replace(());
                    self.network_changed.notified().await;
                }
                _ => sleep(RETRY).await,
            }
        }
    }

    /// Gives up after a while. What needs the memories then says so.
    async fn wait_until_read(&self) {
        let mut changed = self.changed.subscribe();
        let is_read = changed.wait_for(|()| self.memories().reach().is_some());
        let _ = timeout(PATIENCE, is_read).await;
    }

    async fn expire(self: Arc<Self>) {
        let expired = self.save(|store, _| Ok(((), expire(store.everything(), now()))));
        if let Err(Failed::Problem(Problem(message))) = expired.await {
            eprintln!("Old memories were not deleted yet: {message}");
        }
    }

    /// Works something out from what is known and saves it. When another machine
    /// was faster, it is worked out again from what that one saved.
    async fn save<T>(
        &self,
        decide: impl Fn(&Store, &Groups) -> Result<(T, Update), Failed>,
    ) -> Result<T, Failed> {
        let _saving = self.saving.lock().await;
        for _ in 0..ATTEMPTS {
            let (network, answer, writes) = {
                let memories = self.memories();
                let (store, groups) = memories.read()?;
                let (answer, update) = decide(store, groups)?;
                if !store.has_room_for(&update) {
                    return Err(Problem::from(
                        "There is no room for more memories. Those that are forgotten make room after 30 days",
                    )
                    .into());
                }

                (memories.network, answer, store.writes(&update)?)
            };
            if self.write(network, writes).await? {
                return Ok(answer);
            }
        }

        Err(Problem::from("Others changed the same memories at the same time. Try again").into())
    }

    /// Answers whether nothing had changed in the meantime.
    async fn write(&self, network: u64, writes: Vec<Vec<Change>>) -> Result<bool, Failed> {
        const MOVED: &str =
            "This computer moved to another network, so not everything was saved. Try again";
        for changes in writes {
            if self.memories().network != network {
                return Err(Problem::from(MOVED).into());
            }

            match self.runtime.write(changes.clone()).await {
                Ok(version) => {
                    {
                        let mut memories = self.memories();
                        if memories.network != network {
                            return Err(Problem::from(MOVED).into());
                        }

                        memories.store.written(changes, version)?;
                    }

                    self.changed.send_replace(());
                }
                Err(RequestError::Refused(error)) if error.reason == ErrorReason::Changed => {
                    self.read_again(changes).await?;
                    return Ok(false);
                }
                Err(error) => return Err(error.into()),
            }
        }

        Ok(true)
    }

    async fn read_again(&self, changes: Vec<Change>) -> Result<(), Failed> {
        for Change { address, .. } in changes {
            let record = self.runtime.read(address.clone()).await?;
            let mut memories = self.memories();
            match record {
                Some(record) => memories.store.take(&record)?,
                None => memories.store.missing(&address)?,
            }
        }

        self.changed.send_replace(());
        Ok(())
    }

    /// `messages` ends when the channel closes.
    async fn serve_window(
        self: Arc<Self>,
        channel: ChannelId,
        machine: Option<MachineId>,
        mut messages: mpsc::UnboundedReceiver<RawJson>,
    ) {
        let mut changed = self.changed.subscribe();
        let mut groups = self.groups_changed.subscribe();
        let mut places = self.places_for(machine.as_ref()).await;
        let mut view = View::default();
        let mut is_applied = true;
        let mut told = None;
        let mut answers: VecDeque<ToWindow> = VecDeque::new();
        loop {
            changed.mark_unchanged();
            while is_applied {
                let (reach, update) = {
                    let memories = self.memories();
                    let reach = memories.reach();
                    let everything = visible(memories.store.everything(), &places);
                    let update = reach.and_then(|_| view.next(&everything));
                    (reach, update)
                };
                let message = if let Some(update) = update {
                    is_applied = false;
                    ToWindow::Update(update)
                } else if let Some(reach) = reach.filter(|reach| told != Some(*reach)) {
                    told = Some(reach);
                    ToWindow::Store(reach)
                } else if let Some(answer) = answers.pop_front() {
                    answer
                } else {
                    break;
                };
                if !self.send(channel, &message).await {
                    return;
                }
            }

            tokio::select! {
                message = messages.recv() => {
                    let Some(message) = message else {
                        return;
                    };
                    match message.read() {
                        Ok(FromWindow::Applied) => is_applied = true,
                        Ok(FromWindow::Ask { id, request }) => {
                            let reply = self.answer(&request, &places).await;
                            answers.push_back(ToWindow::Answer { id, reply });
                        }
                        Err(error) => eprintln!("A window sent something unreadable: {error}"),
                    }
                }
                _ = changed.changed() => {}
                _ = groups.changed() => places = self.places_for(machine.as_ref()).await,
            }
        }
    }

    /// Those that windows on this machine may show.
    async fn places_for(&self, machine: Option<&MachineId>) -> BTreeSet<Place> {
        let groups: Vec<GroupId> = {
            let memories = self.memories();
            let known = memories.groups.iter();
            known.flat_map(|groups| groups.keys().copied()).collect()
        };
        let mut places = BTreeSet::from([Place::EveryGroup]);
        for group in groups {
            let may_open = self.runtime.may_open(machine, Some(group)).await;
            if matches!(may_open, Ok(true)) {
                places.insert(Place::Group(group));
            }
        }

        places
    }

    async fn send(&self, channel: ChannelId, message: &ToWindow) -> bool {
        let Ok(message) = RawJson::of(message) else {
            return false;
        };
        let send = app::Command::Send { channel, message };
        self.runtime.request(Command::App(send)).await.is_ok()
    }

    async fn answer(&self, request: &Request, places: &BTreeSet<Place>) -> Reply {
        self.wait_until_read().await;
        let is_allowed = request.places().iter().all(|place| places.contains(place));
        if !is_allowed {
            let message = "This computer may not use that group".to_owned();
            return Reply::Refused(Refused { message });
        }

        let saved = self.save(|store, _| {
            let everything = visible(store.everything(), places);
            let update = person::update(&everything, request.clone(), now())?;
            Ok(((), update))
        });
        match saved.await {
            Ok(()) => Reply::Done,
            Err(Failed::Problem(Problem(message))) => Reply::Refused(Refused { message }),
            Err(Failed::AskFirst) => unreachable!("only agents are asked about"),
        }
    }
}

/// Why something was not saved.
enum Failed {
    /// Only for what an agent does.
    AskFirst,
    Problem(Problem),
}

impl From<Problem> for Failed {
    fn from(problem: Problem) -> Self {
        Self::Problem(problem)
    }
}

impl From<StoreError> for Failed {
    fn from(error: StoreError) -> Self {
        Self::Problem(Problem(format!("Nothing was saved, because {error}")))
    }
}

impl From<RequestError> for Failed {
    fn from(error: RequestError) -> Self {
        Self::Problem(Problem(error.to_string()))
    }
}

impl From<ToolError> for Failed {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::AskFirst => Self::AskFirst,
            ToolError::Failed(message) => Self::Problem(Problem(message)),
        }
    }
}

impl From<Failed> for ToolError {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::AskFirst => Self::AskFirst,
            Failed::Problem(Problem(message)) => Self::Failed(message),
        }
    }
}

struct ForAgents(Arc<Server>);

impl Tools for ForAgents {
    fn list(&self) -> Vec<Tool> {
        tools::tools()
    }

    fn call(
        &self,
        caller: Caller,
        tool: String,
        arguments: RawJson,
    ) -> BoxFuture<'_, Result<ToolOutput, ToolError>> {
        Box::pin(async move {
            let server = self.0.clone();
            server.wait_until_read().await;
            let changes_memories = tools::changes_memories(&tool);
            let decide = move |store: &Store, groups: &Groups| {
                if !store.knows_access() {
                    return Err(Failed::from(Problem::from(
                        "This machine has an older version of Memories, which cannot tell who may read what. Update Mycelium there",
                    )));
                }

                let (everything, index) = (store.everything(), store.index());
                let called =
                    tools::call(everything, index, groups, &caller, &tool, &arguments, now())?;
                let update = called.update.clone();
                if changes_memories && store.writes(&update)?.len() > 1 {
                    return Err(Failed::from(Problem::from(
                        "This is too much to save at once. Give fewer memories",
                    )));
                }

                Ok((called, update))
            };
            if changes_memories {
                let called = server.save(&decide).await?;
                return Ok(output(called));
            }

            let (called, used) = {
                let memories = server.memories();
                let (store, groups) = memories.read().map_err(Failed::from)?;
                decide(store, groups)?
            };
            if !used.is_empty() {
                tokio::spawn(async move {
                    let _ = server.save(&decide).await;
                });
            }

            Ok(output(called))
        })
    }
}

fn output(called: Called) -> ToolOutput {
    ToolOutput {
        text: called.text,
        image: None,
        note: called.note,
    }
}

fn groups(settings: Vec<(SettingId, RawJson)>, machine: Option<&MachineId>) -> Groups {
    let groups = settings.into_iter().filter_map(|(id, value)| match id {
        SettingId::Group(Some(id)) => {
            let group: Group = value.read().ok()?;
            let is_here = machine.is_some_and(|machine| group.machines.contains(machine));
            let name = group.name;
            Some((id, KnownGroup { name, is_here }))
        }
        _ => None,
    });
    groups.collect()
}

fn now() -> Timestamp {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    let since = since.unwrap_or_default().as_millis();
    Timestamp(u64::try_from(since).unwrap_or(u64::MAX))
}

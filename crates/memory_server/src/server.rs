use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use memory_protocol::{
    connected::{ANSWER_WITHIN_MS, AppKey, ConnectedApp},
    contract::{AppAnswer, AppRequest, CONTRACT, FromApp, Outcome, ToApp},
    draft::{Draft, Problem, one_line},
    memory::{By, MemoryId, Place},
    message::{Everything, FromWindow, Refused, Reply, Request, Store as Reach, ToWindow, Update},
    person,
};
use runtime_client::app::{
    BoxFuture, Caller, RequestError, Runtime, Tool, ToolError, ToolOutput, Tools, is_open_to,
    refuse_unread,
};
use runtime_protocol::{
    app::{self, Change, ChannelId, Event, OpenedBy},
    command::{Command, ErrorReason, FromServer},
    id::{GroupId, MachineId, Timestamp},
    mcp::Secret,
    raw::RawJson,
    settings::{Group, SettingId},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    sync::{Notify, mpsc, watch},
    time::{Instant, MissedTickBehavior, interval, sleep, sleep_until, timeout},
};

use crate::{
    expire,
    store::{Store, StoreError},
    tools::{self, Called, Groups, KnownGroup},
    view::{self, Copies, View, visible},
};

const RETRY: Duration = Duration::from_secs(2);
/// Runtime waits 45 seconds for the answer to an agent.
const PATIENCE: Duration = Duration::from_secs(20);
const EXPIRE_EVERY: Duration = Duration::from_hours(1);
/// How often to work something out again when another machine was faster.
const ATTEMPTS: usize = 5;
/// A window from before Mycelium Runtime `d265edd` waits for the server to speak first.
const SILENT_WINDOW: Duration = Duration::from_secs(2);
const UNSURE: &str = "The network did not confirm this. You can try again: nothing is saved twice";
/// An agent chooses no ID, so what it repeats in other words is saved twice.
const UNSURE_FOR_AGENTS: &str =
    "This may or may not have been saved. Look with recall in a moment, before you try again";
/// How many apps can wait for an answer at once.
const MOST_WAITING: usize = 5;
const LONGEST_APP_NAME: usize = 40;
const LONGEST_ADDRESS: usize = 200;

/// Serves agents, windows and connected apps until Runtime closes the
/// connection. `ready` is called once Runtime has said that it started.
pub async fn run(
    runtime: Runtime,
    mut messages: mpsc::UnboundedReceiver<FromServer>,
    ready: impl FnOnce(),
) -> Result<(), StoreError> {
    let mut ready = Some(ready);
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

                let is_started = matches!(event, Event::Started(_));
                server.take(event, &mut windows)?;
                if is_started && let Some(ready) = ready.take() {
                    ready();
                }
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

/// The messages of each channel of a window or a connected app.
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
                OpenedBy::Window(machine) => self.open_window(channel, machine, windows),
                OpenedBy::Phone { through, .. } => {
                    self.open_window(channel, Some(through), windows);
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
                    tokio::spawn(async move { server.close(channel).await });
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

    /// A phone may open every group, so the machine it is connected through limits it.
    fn open_window(
        self: &Arc<Self>,
        channel: ChannelId,
        machine: Option<MachineId>,
        windows: &mut Windows,
    ) {
        let (messages, received) = mpsc::unbounded_channel();
        windows.retain(|_, messages| !messages.is_closed());
        windows.insert(channel, messages);
        tokio::spawn(self.clone().serve_channel(channel, machine, received));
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
        if let Err(
            Failed::Problem(Problem(message))
            | Failed::Unavailable(Problem(message))
            | Failed::Unsure(Problem(message)),
        ) = expired.await
        {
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
                let (store, groups) = memories.read().map_err(Failed::Unavailable)?;
                let (answer, update) = decide(store, groups)?;
                if !store.has_room_for(&update) {
                    return Err(Failed::Unavailable(Problem::from(
                        "There is no room for more memories. Those that are forgotten make room after 30 days",
                    )));
                }

                (memories.network, answer, store.writes(&update)?)
            };
            if self.write(network, writes).await? {
                return Ok(answer);
            }
        }

        Err(Failed::Unavailable(Problem::from(
            "Others changed the same memories at the same time. Try again",
        )))
    }

    /// Answers whether nothing had changed in the meantime.
    async fn write(&self, network: u64, writes: Vec<Vec<Change>>) -> Result<bool, Failed> {
        const MOVED: &str =
            "This computer moved to another network, so not everything was saved. Try again";
        for changes in writes {
            if self.memories().network != network {
                return Err(Failed::Unavailable(Problem::from(MOVED)));
            }

            match self.runtime.write(changes.clone()).await {
                Ok(version) => {
                    {
                        let mut memories = self.memories();
                        if memories.network != network {
                            return Err(Failed::Unavailable(Problem::from(MOVED)));
                        }

                        memories.store.written(changes, version)?;
                    }

                    self.changed.send_replace(());
                }
                Err(RequestError::Refused(error)) if error.reason == ErrorReason::Changed => {
                    self.read_again(changes).await?;
                    return Ok(false);
                }
                Err(RequestError::Refused(error)) if error.reason != ErrorReason::Unsure => {
                    return Err(Failed::Unavailable(Problem(error.message)));
                }
                Err(_) => return Err(Failed::Unsure(Problem::from(UNSURE))),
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

    /// The first message says whether a window or a connected app is at the other
    /// end. `messages` ends when the channel closes.
    async fn serve_channel(
        self: Arc<Self>,
        channel: ChannelId,
        machine: Option<MachineId>,
        mut messages: mpsc::UnboundedReceiver<RawJson>,
    ) {
        let Ok(first) = timeout(SILENT_WINDOW, messages.recv()).await else {
            return self.serve_window(channel, machine, messages).await;
        };
        let Some(first) = first else {
            return;
        };
        if matches!(first.read(), Ok(FromWindow::Open)) {
            return self.serve_window(channel, machine, messages).await;
        }

        let Ok(FromApp::Connect {
            contract,
            app,
            address,
            token,
            ask,
        }) = first.read()
        else {
            return self.close(channel).await;
        };
        let key = match self.admit(contract, &app, &address, &token, ask).await {
            Ok(key) => key,
            Err(refusal) => return self.end(channel, &refusal).await,
        };
        if self.wait_for_answer(channel, &key, &mut messages).await {
            self.serve_app(channel, machine.as_ref(), &key, messages)
                .await;
        }
    }

    /// The key of an app that may use the memories or waits for a person. A new
    /// one that wants to is saved as waiting.
    async fn admit(
        &self,
        contract: u32,
        name: &str,
        address: &str,
        token: &Secret,
        ask: bool,
    ) -> Result<AppKey, Box<ToApp>> {
        if contract != CONTRACT {
            return Err(ToApp::OtherContract { contract: CONTRACT }.into());
        }

        self.wait_until_read().await;
        let reach = self.memories().reach();
        match reach {
            Some(Reach::InReach | Reach::OutOfReach) => {}
            Some(Reach::NoNetwork) => return Err(ToApp::NoNetwork.into()),
            None => {
                let message = "The memories are still being read. Try again".to_owned();
                return Err(ToApp::Refused { message }.into());
            }
        }

        let hash: [u8; 32] = Sha256::digest(token.expose()).into();
        let key = AppKey::from(hash);
        let is_known = |known: &ConnectedApp| known.allowed.is_some() || known.is_waiting(now());
        let known = self.memories().store.everything().apps.get(&key).cloned();
        if known.as_ref().is_some_and(is_known) {
            return Ok(key);
        }

        if !ask {
            return Err(ToApp::NotConnected.into());
        }

        let (name, address) = (one_line(name), one_line(address));
        let fits = |text: &str, longest: usize| !text.is_empty() && text.chars().count() <= longest;
        if !fits(&name, LONGEST_APP_NAME) || !fits(&address, LONGEST_ADDRESS) {
            let message = format!(
                "Give a name of 1 to {LONGEST_APP_NAME} characters and an address of 1 to {LONGEST_ADDRESS}"
            );
            return Err(ToApp::Refused { message }.into());
        }

        let saved = self.save(|store, _| {
            let apps = &store.everything().apps;
            if apps.get(&key).is_some_and(is_known) {
                return Ok(((), Update::default()));
            }

            let now = now();
            let waiting = apps.values().filter(|app| app.is_waiting(now)).count();
            if waiting >= MOST_WAITING {
                return Err(Problem::from(
                    "Too many apps wait for an answer. Answer them in Memories, then connect again",
                )
                .into());
            }

            let app = ConnectedApp {
                name: name.clone(),
                address: address.clone(),
                asked: now,
                allowed: None,
            };
            let update = Update {
                apps: [(key.clone(), Some(app))].into(),
                ..Update::default()
            };
            Ok(((), update))
        });
        let saved = saved.await;
        match saved {
            Ok(()) => Ok(key),
            Err(
                Failed::Problem(Problem(message))
                | Failed::Unavailable(Problem(message))
                | Failed::Unsure(Problem(message)),
            ) => Err(ToApp::Refused { message }.into()),
            Err(Failed::AskFirst) => unreachable!("only agents are asked about"),
        }
    }

    /// Returns once a person has allowed the app. `false` if there is nothing more
    /// to serve.
    async fn wait_for_answer(
        &self,
        channel: ChannelId,
        key: &AppKey,
        messages: &mut mpsc::UnboundedReceiver<RawJson>,
    ) -> bool {
        let mut changed = self.changed.subscribe();
        let mut deadline: Option<Instant> = None;
        let mut is_told = false;
        loop {
            changed.mark_unchanged();
            let (reach, app) = {
                let memories = self.memories();
                let app = memories.store.everything().apps.get(key).cloned();
                (memories.reach(), app)
            };
            if let Some(reach) = reach {
                let refusal = match app {
                    _ if reach == Reach::NoNetwork => Some(ToApp::NoNetwork),
                    Some(app) if app.allowed.is_some() => return true,
                    Some(app) if app.is_waiting(now()) => {
                        let until = app.asked.0.saturating_add(ANSWER_WITHIN_MS);
                        let left = Duration::from_millis(until.saturating_sub(now().0));
                        deadline.get_or_insert_with(|| Instant::now() + left);
                        None
                    }
                    Some(_) => Some(ToApp::Expired),
                    None if deadline.is_some_and(|deadline| deadline <= Instant::now()) => {
                        Some(ToApp::Expired)
                    }
                    None => Some(ToApp::Denied),
                };
                if let Some(refusal) = refusal {
                    self.end(channel, &refusal).await;
                    return false;
                }
            }

            if !is_told {
                is_told = true;
                if !self.send(channel, &ToApp::Waiting).await {
                    return false;
                }
            }

            tokio::select! {
                message = messages.recv() => {
                    let Some(message) = message else {
                        return false;
                    };
                    if is_of_window(&message) {
                        self.close(channel).await;
                        return false;
                    }

                    if let Ok(FromApp::Ask { id, request }) = message.read() {
                        let is_disconnect = request == AppRequest::Disconnect;
                        let answer = if is_disconnect {
                            self.answer_app(key, request, &BTreeSet::new()).await
                        } else {
                            let message = "Nobody has allowed this app yet".to_owned();
                            AppAnswer::Refused { message }
                        };
                        let is_done = answer == AppAnswer::Done;
                        let answer = ToApp::Answer { id, answer };
                        if is_done {
                            self.end(channel, &answer).await;
                            return false;
                        }

                        if !self.send(channel, &answer).await {
                            return false;
                        }
                    } else if message.read::<FromApp>().is_err()
                        && let Some(answer) = answer_unread(&message)
                        && !self.send(channel, &answer).await
                    {
                        return false;
                    }
                }
                _ = changed.changed() => {}
                () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => {
                    self.end(channel, &ToApp::Expired).await;
                    return false;
                }
            }
        }
    }

    /// Sends an app all that it may keep, then what changes, for as long as it may.
    async fn serve_app(
        &self,
        channel: ChannelId,
        machine: Option<&MachineId>,
        key: &AppKey,
        mut messages: mpsc::UnboundedReceiver<RawJson>,
    ) {
        if !self.send(channel, &ToApp::Connected).await {
            return;
        }

        let mut changed = self.changed.subscribe();
        let mut groups_changed = self.groups_changed.subscribe();
        let mut places = self.places_for(machine).await;
        let mut copies = Copies::default();
        let mut is_applied = true;
        let mut is_complete = false;
        let mut told = None;
        let mut answers: VecDeque<ToApp> = VecDeque::new();
        loop {
            changed.mark_unchanged();
            loop {
                let (refusal, is_read, is_in_reach, next) = {
                    let memories = self.memories();
                    let reach = memories.reach();
                    let refusal = match reach {
                        Some(Reach::NoNetwork) => Some(ToApp::NoNetwork),
                        Some(_) if !may_use(memories.store.everything(), key) => {
                            Some(ToApp::NotConnected)
                        }
                        _ => None,
                    };
                    let known = memories.read().ok();
                    let is_read = known.is_some();
                    let known = known.filter(|_| refusal.is_none() && is_applied);
                    let next = known.and_then(|(store, groups)| {
                        let everything = store.everything();
                        let access = store.knows_access().then_some(&everything.access);
                        let rules = view::rules(access, groups, &places);
                        copies.next(rules, &view::copies(everything, &places))
                    });
                    (refusal, is_read, reach == Some(Reach::InReach), next)
                };
                if let Some(refusal) = refusal {
                    return self.end(channel, &refusal).await;
                }

                if !is_read || !is_applied {
                    break;
                }

                let message = if let Some(message) = next {
                    is_applied = !matches!(message, ToApp::Update { .. });
                    message
                } else if !is_complete {
                    is_complete = true;
                    ToApp::Complete
                } else if told != Some(is_in_reach) {
                    told = Some(is_in_reach);
                    ToApp::InReach(is_in_reach)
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
                        Ok(FromApp::Applied) => is_applied = true,
                        Ok(FromApp::Ask { id, request }) => {
                            let is_disconnect = request == AppRequest::Disconnect;
                            let answer = self.answer_app(key, request, &places).await;
                            let is_done = is_disconnect && answer == AppAnswer::Done;
                            let answer = ToApp::Answer { id, answer };
                            if is_done {
                                return self.end(channel, &answer).await;
                            }

                            answers.push_back(answer);
                        }
                        _ if is_of_window(&message) => return self.close(channel).await,
                        Ok(FromApp::Connect { .. }) => {
                            eprintln!("A connected app asked to connect again");
                        }
                        Err(_) => answers.extend(answer_unread(&message)),
                    }
                }
                _ = changed.changed() => {}
                _ = groups_changed.changed() => places = self.places_for(machine).await,
            }
        }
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
                        Ok(FromWindow::Open) => {}
                        Ok(FromWindow::Applied) => is_applied = true,
                        Ok(FromWindow::Ask { id, request }) => {
                            let reply = self.answer(&request, &places).await;
                            answers.push_back(ToWindow::Answer { id, reply });
                        }
                        Err(_) if message.read::<FromApp>().is_ok() => {
                            return self.close(channel).await;
                        }
                        Err(_) => {
                            eprintln!("A window sent something that this version does not know");
                            if let Some((id, message)) = refuse_unread(&message, "id", "Memories") {
                                let reply = refused(message);
                                answers.push_back(ToWindow::Answer { id, reply });
                            }
                        }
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

    async fn send(&self, channel: ChannelId, message: &impl Serialize) -> bool {
        let Ok(message) = RawJson::of(message) else {
            return false;
        };
        let send = app::Command::Send { channel, message };
        self.runtime.request(Command::App(send)).await.is_ok()
    }

    /// Sends the last message of a channel and closes it.
    async fn end(&self, channel: ChannelId, message: &ToApp) {
        self.send(channel, message).await;
        self.close(channel).await;
    }

    async fn close(&self, channel: ChannelId) {
        let close = app::Command::CloseChannel { channel };
        let _ = self.runtime.request(Command::App(close)).await;
    }

    async fn answer(&self, request: &Request, places: &BTreeSet<Place>) -> Reply {
        self.wait_until_read().await;
        let is_allowed = request.places().iter().all(|place| places.contains(place));
        if !is_allowed {
            let message = "This computer may not use that group".to_owned();
            return refused(message);
        }

        let saved = self.save(|store, _| {
            let everything = visible(store.everything(), places);
            let update = person::update(&everything, request.clone(), now())?;
            let known = &store.everything().memories;
            let is_hidden =
                |id: &MemoryId| known.contains_key(id) && !everything.memories.contains_key(id);
            if update.memories.keys().any(is_hidden) {
                let message = "Nothing was saved, because this ID is already in use";
                return Err(Problem::from(message).into());
            }

            Ok(((), update))
        });
        match saved.await {
            Ok(()) => Reply::Done,
            Err(Failed::Unsure(Problem(message))) => Reply::Refused(Refused {
                message,
                is_unsure: true,
            }),
            Err(Failed::Problem(Problem(message)) | Failed::Unavailable(Problem(message))) => {
                refused(message)
            }
            Err(Failed::AskFirst) => unreachable!("only agents are asked about"),
        }
    }

    /// Whether the app may still save is part of what is decided, so that a
    /// request never gets ahead of a disconnect on this machine.
    async fn answer_app(
        &self,
        key: &AppKey,
        request: AppRequest,
        places: &BTreeSet<Place>,
    ) -> AppAnswer {
        self.wait_until_read().await;
        let saved = self.save(|store, groups| {
            let everything = store.everything();
            match &request {
                AppRequest::Remember(remember) => {
                    check_app(store, key)?;
                    let index = store.index();
                    let saved = tools::remember_from_app(
                        everything,
                        index,
                        groups,
                        places,
                        remember,
                        now(),
                    )?;
                    Ok(saved)
                }
                AppRequest::Import { memories } => {
                    check_app(store, key)?;
                    let everything = visible(everything, places);
                    let mut draft = Draft::new(&everything, now(), By::Person);
                    let outcomes = memories.iter().map(|memory| {
                        if !places.contains(&memory.place) {
                            let message = "This computer may not use that group".to_owned();
                            return Outcome::Refused { message };
                        }

                        draft.import(memory.clone().into())
                    });
                    let outcomes = outcomes.collect();
                    Ok((AppAnswer::Imported(outcomes), draft.finish()))
                }
                AppRequest::Used {
                    chat,
                    group,
                    memories,
                } => {
                    check_app(store, key)?;
                    let update =
                        tools::used_by_app(everything, places, *group, *chat, memories, now());
                    Ok((AppAnswer::Done, update))
                }
                AppRequest::Disconnect => {
                    let app = key.clone();
                    let request = Request::DisconnectApp { app };
                    let update = person::update(everything, request, now())?;
                    Ok((AppAnswer::Done, update))
                }
            }
        });
        match saved.await {
            Ok(answer) => answer,
            Err(Failed::AskFirst) => AppAnswer::AskFirst,
            Err(Failed::Problem(Problem(message))) => AppAnswer::Refused { message },
            Err(Failed::Unavailable(Problem(message)) | Failed::Unsure(Problem(message))) => {
                AppAnswer::Unavailable { message }
            }
        }
    }
}

fn refused(message: String) -> Reply {
    Reply::Refused(Refused {
        message,
        is_unsure: false,
    })
}

fn may_use(everything: &Everything, key: &AppKey) -> bool {
    let app = everything.apps.get(key);
    app.is_some_and(|app| app.allowed.is_some())
}

/// Without knowing who may read what, nothing is answered.
fn check_access(store: &Store) -> Result<(), Failed> {
    if store.knows_access() {
        return Ok(());
    }

    Err(Failed::Unavailable(Problem::from(
        "This machine has an older version of Memories, which cannot tell who may read what. Update Mycelium there",
    )))
}

/// Whether the app may save now.
fn check_app(store: &Store, key: &AppKey) -> Result<(), Failed> {
    check_access(store)?;
    if may_use(store.everything(), key) {
        return Ok(());
    }

    Err(Problem::from("This app is no longer connected").into())
}

/// Whether it is a message that only a window sends.
fn is_of_window(message: &RawJson) -> bool {
    message.read::<FromApp>().is_err() && message.read::<FromWindow>().is_ok()
}

/// What an app is told about a request that this version does not know. It keeps what it
/// wanted to save, and tries again later.
fn answer_unread(message: &RawJson) -> Option<ToApp> {
    eprintln!("A connected app sent something that this version does not know");
    let (id, message) = refuse_unread(message, "id", "Memories")?;
    let answer = AppAnswer::Unavailable { message };
    Some(ToApp::Answer { id, answer })
}

/// Why something was not saved.
enum Failed {
    /// Only for what an agent does.
    AskFirst,
    /// Something is wrong with what was asked.
    Problem(Problem),
    /// It cannot be saved for now.
    Unavailable(Problem),
    /// It may have been saved all the same.
    Unsure(Problem),
}

impl From<Problem> for Failed {
    fn from(problem: Problem) -> Self {
        Self::Problem(problem)
    }
}

impl From<StoreError> for Failed {
    fn from(error: StoreError) -> Self {
        Self::Unavailable(Problem(format!("Nothing was saved, because {error}")))
    }
}

impl From<RequestError> for Failed {
    fn from(error: RequestError) -> Self {
        Self::Unavailable(Problem(error.to_string()))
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
            Failed::Problem(Problem(message)) | Failed::Unavailable(Problem(message)) => {
                Self::Failed(message)
            }
            Failed::Unsure(_) => Self::Failed(UNSURE_FOR_AGENTS.to_owned()),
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
                check_access(store)?;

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
    let groups = settings.iter().filter_map(|(id, value)| match id {
        SettingId::Group(Some(id)) => {
            let group: Group = value.read().ok()?;
            let is_here = machine.is_some_and(|machine| is_open_to(&settings, machine, &group));
            let name = group.name;
            Some((*id, KnownGroup { name, is_here }))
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

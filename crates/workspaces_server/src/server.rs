use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::future::BoxFuture;
use runtime_client::app::{Runtime, refuse_unread};
use runtime_protocol::{
    app::{self, ChannelId, Event, Expects, OpenedBy, Terminal},
    command::{ChatSummary, Command, FollowFrom, FromServer, Reply},
    id::{AppId, ChatId, GroupId, MachineId, PromptId, Tag, Timestamp},
    raw::RawJson,
};
use serde_json::json;
use tokio::{
    sync::{Notify, mpsc, oneshot, watch},
    time::{sleep, timeout},
};
use workspaces_protocol::{
    APP, TAG,
    message::{self, FromWindow, ToWindow},
    record::{Item, Key},
};

use crate::{
    Clock,
    answers::Talk,
    git::{Git, Turns},
    problem::Problem,
    store::{Records, json, place_of},
    tools::AgentTools,
    window::{Window, folder_of},
};

/// How much of a chat is read to find what its agent answered last.
const NEWEST_ENTRIES: u32 = 2_000;

/// Shorter than an agent waits for its tool.
const LONGEST_ANSWER: Duration = Duration::from_secs(40);

/// How long a window or an agent waits for a chat that this server has not heard of yet.
const LONGEST_UNKNOWN: Duration = Duration::from_secs(10);

/// How long work that failed is left before it is tried again.
pub const LONGEST_WAIT: Duration = Duration::from_secs(30);

/// Until something happened, or this much time went by.
pub async fn wait(notify: &Notify, longest: Duration) {
    drop(timeout(longest, notify.notified()).await);
}

/// Clones share everything.
#[derive(Clone)]
pub struct Server {
    pub runtime: Runtime,
    pub clock: Clock,
    pub state: Arc<Mutex<State>>,
    pub wake: Arc<Wake>,
    /// Told whenever a chat may do something else than before.
    pub rules: watch::Sender<()>,
}

/// Tells each part that works on its own to look again.
#[derive(Default)]
pub struct Wake {
    pub goals: Notify,
    pub schedules: Notify,
    pub workflows: Notify,
    pub talks: Notify,
}

#[derive(Default)]
pub struct State {
    /// `None` in no network.
    pub machine: Option<MachineId>,
    pub in_reach: bool,
    /// Every record was read since the server started or joined.
    pub is_read: bool,
    pub records: Records,
    pub chats: HashMap<ChatId, ChatSummary>,
    /// What was said in the chats that this server follows.
    pub talks: HashMap<ChatId, Talk>,
    /// Chats that were deleted since the server started.
    pub gone: HashSet<ChatId>,
    windows: BTreeMap<ChannelId, Open>,
    /// Goes up when groups may be open to other machines. An answer from before is old.
    network_changes: u64,
    /// Channels to the servers of other machines, with what they are asked.
    asked: HashMap<ChannelId, oneshot::Sender<Result<message::Reply, String>>>,
    /// Lets one change at a time into a repository.
    repositories: HashMap<ChatId, Arc<Turns>>,
}

struct Open {
    by: OpenedBy,
    requests: mpsc::UnboundedSender<FromWindow>,
    /// Whether it may see the group, for each group asked about so far. `None`
    /// until it follows the records.
    groups: Option<BTreeMap<Option<GroupId>, bool>>,
}

impl Server {
    pub fn new(runtime: Runtime, clock: Clock) -> Self {
        Self {
            runtime,
            clock,
            state: Arc::default(),
            wake: Arc::default(),
            rules: watch::Sender::new(()),
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn now(&self) -> Timestamp {
        (self.clock)()
    }

    pub async fn listen(&self, mut messages: mpsc::UnboundedReceiver<FromServer>) {
        while let Some(message) = messages.recv().await {
            match message {
                FromServer::App(event) => self.hear(event).await,
                FromServer::ChatChanged(chat) => {
                    let mut state = self.state();
                    state.gone.remove(&chat.chat);
                    state.chats.insert(chat.chat, chat);
                    drop(state);
                    self.wake_all();
                }
                FromServer::ChatGone { chat } => {
                    let mut state = self.state();
                    state.chats.remove(&chat);
                    state.gone.insert(chat);
                    state.talks.remove(&chat);
                    state.repositories.remove(&chat);
                    drop(state);
                    self.wake_all();
                }
                FromServer::Entries { chat, entries } => {
                    let has_ended_turn = {
                        let mut state = self.state();
                        let talk = state.talks.get_mut(&chat);
                        talk.is_some_and(|talk| talk.hear(&entries))
                    };
                    self.wake.talks.notify_waiters();
                    if has_ended_turn {
                        self.wake_all();
                    }
                }
                FromServer::Rewound { chat, .. } => {
                    if let Some(talk) = self.state().talks.get_mut(&chat) {
                        *talk = Talk::rewound();
                    }
                }
                FromServer::NetworkChanged => {
                    self.state().network_changes += 1;
                    self.check_windows().await;
                    self.rules.send_replace(());
                }
                _ => {}
            }
        }
    }

    fn wake_all(&self) {
        self.wake.talks.notify_waiters();
        self.wake.goals.notify_one();
        self.wake.schedules.notify_one();
        self.wake.workflows.notify_one();
        self.rules.send_replace(());
    }

    async fn hear(&self, event: Event) {
        match event {
            Event::Started(started) => {
                let has_store = started.network.is_some();
                let machine = started.network.map(|network| network.machine);
                let mut state = self.state();
                state.machine = machine;
                state.is_read = false;
                state.talks.clear();
                let gone = state.records.clear();
                for (group, key) in gone {
                    state.tell_followers(group, &ToWindow::Gone { group, key }, &self.runtime);
                }

                drop(state);
                self.report_reach(has_store);
                let server = self.clone();
                tokio::spawn(async move { server.start(has_store).await });
            }
            Event::Record(record) => {
                let Some(place) = place_of(&record.address) else {
                    return;
                };
                let (group, key) = place.clone();
                let is_mark = matches!(record.value.read::<bool>(), Ok(true));
                if matches!(key, Key::Artefacts(_)) && !is_mark {
                    let (server, version) = (self.clone(), record.version);
                    tokio::spawn(async move {
                        let mark = RawJson::of(&true).expect("a mark is always valid JSON");
                        let change = app::Change {
                            address: key.address(group),
                            value: Some(mark),
                            expects: Expects::Version(version),
                        };
                        while let Err(problem) = server.write(vec![change.clone()]).await {
                            if problem.is_change() {
                                return;
                            }

                            eprintln!(
                                "An old sign-in to Artefacts could not be replaced: {problem}"
                            );
                            if problem.is_final() {
                                return;
                            }

                            sleep(LONGEST_WAIT).await;
                        }
                    });
                    return;
                }

                self.check_group(group).await;
                let item = Item::read(&key, &record.value);
                let mut state = self.state();
                state.records.put(place, record.value);
                if let Ok(Some(item)) = item {
                    let message = ToWindow::Item { group, key, item };
                    state.tell_followers(group, &message, &self.runtime);
                }

                drop(state);
                self.wake_all();
            }
            Event::RecordGone { address, .. } => {
                let Some((group, key)) = place_of(&address) else {
                    return;
                };
                let mut state = self.state();
                state.records.remove(&(group, key.clone()));
                state.tell_followers(group, &ToWindow::Gone { group, key }, &self.runtime);
                drop(state);
                self.wake_all();
            }
            Event::StoreInReach(in_reach) => {
                self.report_reach(in_reach);
                self.wake_all();
            }
            Event::ChannelOpened { channel, by } => self.open(channel, by),
            Event::Message { channel, message } => self.receive(channel, &message),
            Event::ChannelClosed { channel, reason } => {
                let mut state = self.state();
                state.windows.remove(&channel);
                if let Some(answer) = state.asked.remove(&channel) {
                    let reason = reason.unwrap_or_else(|| "The other machine hung up".to_owned());
                    drop(answer.send(Err(reason)));
                }
            }
        }
    }

    fn report_reach(&self, in_reach: bool) {
        let mut state = self.state();
        state.in_reach = in_reach;
        for (channel, window) in &state.windows {
            if window.groups.is_some() {
                send(&self.runtime, *channel, &ToWindow::InReach(in_reach));
            }
        }
    }

    /// Starts to follow the chats, and the records if there are any.
    async fn start(&self, has_store: bool) {
        let tags = BTreeSet::from([Tag::new(TAG)]);
        let follow = Command::App(app::Command::Follow {
            scope: None,
            prefix: String::new(),
        });
        let (chats, network) = tokio::join!(
            self.runtime.request(Command::FollowChats { tags }),
            self.runtime.request(Command::FollowNetwork),
        );
        if let Ok(Reply::Chats(chats)) = chats {
            let mut state = self.state();
            for chat in chats {
                state.chats.insert(chat.chat, chat);
            }

            drop(state);
            self.rules.send_replace(());
        }

        if let Err(problem) = network {
            eprintln!("The network cannot be followed: {problem}");
        }

        if has_store {
            match self.runtime.request(follow).await {
                Ok(_) => self.state().is_read = true,
                Err(problem) => eprintln!("The records cannot be followed: {problem}"),
            }
        }

        self.wake_all();
    }

    fn open(&self, channel: ChannelId, by: OpenedBy) {
        if by == OpenedBy::Mcp {
            let server = self.clone();
            tokio::spawn(async move {
                let tools = Arc::new(AgentTools::new(server.clone()));
                server.runtime.serve_tools(channel, tools).await;
            });
            return;
        }

        let (requests, received) = mpsc::unbounded_channel();
        let window = Window::new(self.clone(), channel, by.clone());
        self.state().windows.insert(
            channel,
            Open {
                by,
                requests,
                groups: None,
            },
        );
        tokio::spawn(window.serve(received));
    }

    fn receive(&self, channel: ChannelId, message: &RawJson) {
        let mut state = self.state();
        if state.asked.contains_key(&channel) {
            if let Ok(ToWindow::Answer { result, .. }) = message.read()
                && let Some(answer) = state.asked.remove(&channel)
            {
                drop(answer.send(result));
            }

            return;
        }

        let Some(window) = state.windows.get(&channel) else {
            return;
        };
        if let Ok(request) = message.read::<FromWindow>() {
            drop(window.requests.send(request));
            return;
        }

        eprintln!("A window sent something that this version does not know");
        if let Some((id, words)) = refuse_unread(message, "id", "Workspaces") {
            let result = Err(words);
            self.send(channel, &ToWindow::Answer { id, result });
        }
    }

    pub fn send(&self, channel: ChannelId, message: &ToWindow) {
        send(&self.runtime, channel, message);
    }

    /// Sends every record that the window may see, and each change from now on.
    pub async fn let_follow(&self, channel: ChannelId) {
        if let Some(window) = self.state().windows.get_mut(&channel) {
            window.groups.get_or_insert_default();
        }

        let groups: BTreeSet<_> = {
            let state = self.state();
            state.records.iter().map(|((group, _), _)| *group).collect()
        };
        for group in groups {
            self.check_group(group).await;
        }

        let state = self.state();
        self.send(channel, &ToWindow::InReach(state.in_reach));
        let groups: BTreeSet<_> = state.records.iter().map(|((group, _), _)| *group).collect();
        if let Some(window) = state.windows.get(&channel) {
            for group in groups.into_iter().filter(|group| window.sees(*group)) {
                state.send_group(channel, group, &self.runtime);
            }
        }
    }

    /// Finds out which windows may see a group, unless that is known.
    async fn check_group(&self, group: Option<GroupId>) {
        let unknown: Vec<(ChannelId, OpenedBy)> = {
            let state = self.state();
            let windows = state.windows.iter().filter(|(_, window)| {
                let groups = window.groups.as_ref();
                groups.is_some_and(|groups| !groups.contains_key(&group))
            });
            windows
                .map(|(channel, window)| (*channel, window.by.clone()))
                .collect()
        };
        for (channel, by) in unknown {
            loop {
                let before = self.state().network_changes;
                let may_see = self.may_see(&by, group).await;
                let mut state = self.state();
                if state.network_changes != before {
                    continue;
                }

                let window = state.windows.get_mut(&channel);
                if let Some(groups) = window.and_then(|window| window.groups.as_mut()) {
                    groups.insert(group, may_see);
                }

                break;
            }
        }
    }

    pub async fn may_see(&self, by: &OpenedBy, group: Option<GroupId>) -> bool {
        match by {
            OpenedBy::Window(machine) => self.is_open_to(machine.as_ref(), group).await,
            OpenedBy::Server(machine) => self.is_open_to(Some(machine), group).await,
            OpenedBy::Phone { phone, through } => {
                self.is_open_to(Some(phone), group).await
                    && self.is_open_to(Some(through), group).await
            }
            OpenedBy::Mcp => false,
        }
    }

    async fn is_open_to(&self, machine: Option<&MachineId>, group: Option<GroupId>) -> bool {
        let may = self.runtime.may_open(machine, group).await;
        may.unwrap_or(false)
    }

    /// Groups may be open to other machines now.
    async fn check_windows(&self) {
        let known: Vec<(ChannelId, OpenedBy, Option<GroupId>, bool)> = {
            let state = self.state();
            let windows = state.windows.iter().flat_map(|(channel, window)| {
                let groups = window.groups.iter().flatten();
                groups.map(|(group, may_see)| (*channel, window.by.clone(), *group, *may_see))
            });
            windows.collect()
        };
        for (channel, by, group, could_see) in known {
            let may_see = self.may_see(&by, group).await;
            if may_see == could_see {
                continue;
            }

            let mut state = self.state();
            let window = state.windows.get_mut(&channel);
            if let Some(groups) = window.and_then(|window| window.groups.as_mut()) {
                groups.insert(group, may_see);
                state.send_group(channel, group, &self.runtime);
            }
        }
    }

    /// Whether the chat's folder and agent are on this machine.
    pub fn is_here(&self, chat: &ChatSummary) -> bool {
        chat.machine == self.state().machine
    }

    pub fn chat(&self, chat: ChatId) -> Option<ChatSummary> {
        self.state().chats.get(&chat).cloned()
    }

    /// Returns once it is known whether the folder of the chat is on this machine, or
    /// when that takes too long.
    pub async fn learn_folder(&self, chat: ChatId) {
        self.learn(|state| state.knows_folder(chat)).await;
    }

    /// The chat if it is a chat of Workspaces. One that this server has not heard
    /// of yet is waited for, but not for ever.
    pub async fn learn_chat(&self, chat: ChatId) -> Option<ChatSummary> {
        self.learn(|state| state.chats.contains_key(&chat) || state.gone.contains(&chat))
            .await;
        self.chat(chat)
    }

    async fn learn(&self, is_known: impl Fn(&State) -> bool) {
        let mut changes = self.rules.subscribe();
        let known = changes.wait_for(|()| is_known(&self.state()));
        drop(timeout(LONGEST_UNKNOWN, known).await);
    }

    pub async fn command(&self, command: Command) -> Result<Reply, Problem> {
        let reply = self.runtime.request(command).await?;
        Ok(reply)
    }

    /// Sends text to a chat. A repeat with the same ID is not a second message.
    pub async fn send_text(
        &self,
        chat: ChatId,
        prompt: PromptId,
        text: &str,
    ) -> Result<(), Problem> {
        let content = json(&json!([{ "type": "text", "text": text }]))?;
        self.command(Command::SendPrompt {
            chat,
            prompt,
            content,
        })
        .await?;
        Ok(())
    }

    /// Starts to listen to a chat, unless this server does so already.
    pub async fn follow(&self, chat: ChatId) -> Result<(), Problem> {
        {
            let mut state = self.state();
            if state.talks.contains_key(&chat) {
                return Ok(());
            }

            state.talks.insert(chat, Talk::default());
        }

        let command = Command::Follow {
            chat,
            from: FollowFrom::Newest(NEWEST_ENTRIES),
        };
        match self.command(command).await {
            Ok(Reply::Following { newest, .. }) => {
                if let Some(talk) = self.state().talks.get_mut(&chat) {
                    talk.expect(newest);
                }

                self.wake.talks.notify_waiters();
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(problem) => {
                self.state().talks.remove(&chat);
                Err(problem)
            }
        }
    }

    pub async fn prepare(
        &self,
        chat: ChatId,
        command: Option<Vec<String>>,
    ) -> Result<Terminal, Problem> {
        let command = Command::App(app::Command::PrepareTerminal { chat, command });
        match self.command(command).await? {
            Reply::App(app::Reply::Terminal(terminal)) => Ok(terminal),
            _ => Err(Problem::Terminal("Runtime gave no program".to_owned())),
        }
    }

    pub fn git(&self, chat: ChatId) -> Git {
        let server = self.clone();
        let turns = self.state().repositories.entry(chat).or_default().clone();
        let prepare = Arc::new(move |command| {
            let server = server.clone();
            let prepare: BoxFuture<'static, _> = Box::pin(async move {
                let prepared = server.prepare(chat, Some(command)).await;
                prepared.map_err(|problem| problem.to_string())
            });
            prepare
        });
        Git::new(prepare, turns)
    }

    /// Asks the server of another machine one thing, if `phone` is given for that phone.
    pub async fn ask_machine(
        &self,
        machine: MachineId,
        request: message::Request,
        phone: Option<&MachineId>,
    ) -> Result<message::Reply, Problem> {
        let request = match phone {
            Some(phone) => message::Request::ForPhone {
                phone: phone.clone(),
                request: Box::new(request),
            },
            None => request,
        };
        let open = Command::App(app::Command::OpenChannel {
            app: AppId::new(APP),
            machine: Some(machine),
        });
        let Reply::App(app::Reply::ChannelOpened { channel }) = self.command(open).await? else {
            return Err(Problem::other("The other machine cannot be reached"));
        };
        let (answer, answered) = oneshot::channel();
        self.state().asked.insert(channel, answer);
        let message = json(&FromWindow { id: 0, request })?;
        let sent = self
            .command(Command::App(app::Command::Send { channel, message }))
            .await;
        let result = match sent {
            Ok(_) => timeout(LONGEST_ANSWER, answered).await,
            Err(problem) => {
                self.state().asked.remove(&channel);
                return Err(problem);
            }
        };
        let close = Command::App(app::Command::CloseChannel { channel });
        drop(self.runtime.request(close));
        self.state().asked.remove(&channel);
        match result {
            Ok(Ok(result)) => result.map_err(Problem::Other),
            _ => Err(Problem::other("The other machine did not answer")),
        }
    }
}

impl State {
    fn knows_folder(&self, chat: ChatId) -> bool {
        let Some(summary) = self.chats.get(&chat) else {
            return self.gone.contains(&chat);
        };
        if summary.machine == self.machine {
            return folder_of(summary).is_some();
        }

        summary.machine.is_some()
    }

    fn tell_followers(&self, group: Option<GroupId>, message: &ToWindow, runtime: &Runtime) {
        for (channel, window) in &self.windows {
            if window.sees(group) {
                send(runtime, *channel, message);
            }
        }
    }

    /// Sends the records of a group, or takes them back if the window may no
    /// longer see them.
    fn send_group(&self, channel: ChannelId, group: Option<GroupId>, runtime: &Runtime) {
        let window = self.windows.get(&channel);
        let may_see = window.is_some_and(|window| window.sees(group));
        let records = self.records.iter();
        for ((group, key), value) in records.filter(|((of, _), _)| *of == group) {
            let (group, key) = (*group, key.clone());
            let message = match Item::read(&key, value) {
                Ok(Some(item)) if may_see => ToWindow::Item { group, key, item },
                Ok(Some(_)) => ToWindow::Gone { group, key },
                _ => continue,
            };
            send(runtime, channel, &message);
        }
    }
}

impl Open {
    fn sees(&self, group: Option<GroupId>) -> bool {
        let groups = self.groups.as_ref();
        groups.is_some_and(|groups| groups.get(&group) == Some(&true))
    }
}

fn send(runtime: &Runtime, channel: ChannelId, message: &ToWindow) {
    match RawJson::of(message) {
        Ok(message) => {
            let command = Command::App(app::Command::Send { channel, message });
            drop(runtime.request(command));
        }
        Err(problem) => eprintln!("A message could not be written: {problem}"),
    }
}

//! The control plane's half of MCP servers: runs `runtime_mcp`, answers what it
//! asks from the ledger, and connects it to the chats of every machine.

use std::{
    any::Any,
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use runtime_import::{KnownServer, is_same_server};
use runtime_ledger::{Facts, Ledger, LedgerError, Refusal};
use runtime_protocol::{
    app::{ChannelId, OpenedBy},
    command::{CommandError, ErrorReason},
    id::{AppId, ChatId, MachineId, McpServerId, Tag, Term, Timestamp},
    mcp::{
        self, Answer as ToolAnswer, AppServer, CallFilter, CallPages, CallPosition, ChatOpened,
        CheckedTool, ConnectionId, EarlierLogin, ForRouters, FromMcp, HttpServer, InternalApp,
        MOST_CALLS_AT_ONCE, McpSecrets, McpServer, MissingCalls, MissingReason, PersonAnswer,
        PersonState, ProgramServer, Question, RecordedCall, RegisteredClient, RemainingSignIn,
        RouterStatus, Secret, ServerKind, ServerState, ServerStatus, ToMcp, ToolCall,
    },
    raw::RawJson,
    settings::{self, McpServerKind, Role, Rule, SettingId},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    runtime::Handle,
    sync::{OwnedMutexGuard, mpsc, oneshot},
    task::{AbortHandle, JoinSet},
    time::{Duration, Instant, sleep, timeout},
};

use uuid::Uuid;

use super::{
    ASK_AGAIN, ASK_NO_OTHER_AFTER, Answer, ChannelEnd, Network, Place, Priority, Stream,
    TAKE_REQUEST_WITHIN, ToOther, accounts, ask,
    instructions::{named_groups, proven_name},
    internal, is_worth_asking_another, not_allowed, not_changed, out_of_contact, owned_chat,
    read_message, rules, write_message,
};
use crate::refusal::refusal;

mod person;

pub(super) const TOOLS: &str = "tools";
pub(super) const LOCK_LOGIN: &str = "lock_login";
pub(super) const LIST_MCP_SERVERS: &str = "list_mcp_servers";
pub(super) const FIND_ADDRESSES: &str = "find_addresses";
pub(super) const MCP: &str = "mcp";
pub(super) const PERSON_CHANNEL: &str = "person_channel";
const MOST_PERSONS_OF_A_MACHINE: usize = 16;
const MOST_PERSONS: usize = 64;
const SERVERS_STOPPED: &str = "The MCP servers stopped on the control plane";
/// How often a secret is read again after another change came first.
pub(super) const CHANGE_AGAIN: u32 = 5;
/// A router sends a mention again only on its next connection, and an account that was just
/// added takes a moment to reach the ledger.
const STORE_MENTION_AGAIN: u32 = 60;
const MESSAGES_WAITING: usize = 256;
const LOCAL_BUFFER: usize = 64 * 1024;
/// `runtime_mcp` takes up to ten seconds for programs that do not want to stop.
const TOOLS_STOP_WITHIN: Duration = Duration::from_secs(15);
pub(super) const NODE_LISTS_CALLS_WITHIN: Duration = Duration::from_secs(3);
const NODE_TRIES_AGAIN_WITHIN: Duration = Duration::from_secs(3);
/// What a router is told about the machines that reach it.
const MOST_MACHINES_NAMED: usize = 20;
const LONGEST_MACHINE_NAME: usize = 100;
/// Another node can become the ledger's leader without a change to the ledger.
const LOOK_WHO_LEADS_EVERY: Duration = Duration::from_secs(10);
/// `runtime_mcp` would send its requests, with the logins in them, there.
const PROXY_VARIABLES: [&str; 4] = ["http_proxy", "https_proxy", "all_proxy", "no_proxy"];

/// A chat's machine asks for the tools of the agent that runs there.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OpenTools {
    pub chat: ChatId,
    pub term: Term,
    pub answer_within_ms: u64,
    /// The chat's title, or its harness.
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub tags: Option<BTreeSet<Tag>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToChat {
    /// One MCP message for the agent.
    Message(RawJson),
    /// Whether this call may go ahead, for a person to say.
    Ask { id: u64, call: ToolCall },
    /// The answer is no longer needed.
    Withdraw { id: u64 },
    /// An app's tool gave the person a line to read in the chat.
    Noted { app: AppId, text: String },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromChat {
    /// One MCP message from the agent.
    Message(RawJson),
    Answered {
        id: u64,
        answer: PersonAnswer,
    },
}

/// A chat's connection to the control plane node that serves its tools.
pub struct ToolsStream {
    pub from: FromTools,
    pub to: ToTools,
}

pub struct FromTools(Box<dyn AsyncRead + Send + Unpin>);

impl FromTools {
    /// Fails once the node is gone. Loses a message if it is dropped before that.
    pub async fn next(&mut self) -> Result<ToChat> {
        Ok(serde_json::from_slice(&read_message(&mut self.0).await?)?)
    }
}

pub struct ToTools(Box<dyn AsyncWrite + Send + Unpin>);

impl ToTools {
    pub async fn send(&mut self, message: &FromChat) -> Result<()> {
        write_message(&mut self.0, &serde_json::to_vec(message)?).await
    }
}

impl ToolsStream {
    fn new(
        read: impl AsyncRead + Send + Unpin + 'static,
        write: impl AsyncWrite + Send + Unpin + 'static,
    ) -> Self {
        Self {
            from: FromTools(Box::new(read)),
            to: ToTools(Box::new(write)),
        }
    }

    async fn accepted(mut self) -> Result<Answer<Self>> {
        let allowed = read_message(&mut self.from.0).await?;
        let allowed: Answer<()> = serde_json::from_slice(&allowed)?;
        Ok(allowed.map(|()| self))
    }
}

impl Network {
    /// Every MCP server of the network, with its tools.
    pub async fn mcp_servers(&self) -> Answer<Vec<ServerStatus>> {
        let place = self.place()?;
        match place.mcp_servers() {
            Err(error) if is_worth_asking_another(&error) => {
                place.ask_control_plane(LIST_MCP_SERVERS, &()).await
            }
            answer => answer,
        }
    }

    /// Every MCP server and account of a router that groups can have rules for, with its
    /// name. A server has an address here only if it is one of these: what a person entered
    /// for it never leaves the control plane.
    pub async fn servers_at(&self, addresses: Vec<Secret>) -> Answer<Vec<(String, KnownServer)>> {
        let servers = self.mcp_servers().await?;
        let names = self
            .settings()?
            .into_iter()
            .filter_map(|(id, value)| match id {
                SettingId::McpServer(id) => {
                    Some((id, value.read::<settings::McpServer>().ok()?.name))
                }
                _ => None,
            });
        let mut names: BTreeMap<_, _> = names.collect();
        let place = self.place()?;
        let found = match place.find_addresses(&addresses) {
            Err(error) if is_worth_asking_another(&error) => {
                place.ask_control_plane(FIND_ADDRESSES, &addresses).await
            }
            answer => answer,
        };
        let mut found = found?;
        let servers = servers.into_iter();
        let servers = servers.filter(|it| it.app.is_none() && it.router.is_none());
        let servers = servers.map(|it| {
            let name = match &it.account {
                Some(account) if account.name.trim().is_empty() => account.service.clone(),
                Some(account) => account.name.clone(),
                None => names.remove(&it.server).unwrap_or_default(),
            };
            let known = KnownServer {
                id: it.server,
                address: found.remove(&it.server),
                service: it.account.map(|account| account.service),
            };
            (name, known)
        });
        Ok(servers.collect())
    }

    pub async fn mcp(&self, request: mcp::Request) -> Answer<mcp::Reply> {
        if is_for_one_node(&request) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "Only a control plane node can ask for the calls of one node",
            ));
        }

        let place = self.place()?;
        let began = Instant::now();
        let answer = place.mcp(place.mesh.machine(), request.clone()).await;
        let may_ask_another = began.elapsed() < ASK_NO_OTHER_AFTER;
        match answer {
            Err(error) if may_ask_another && is_worth_asking_another(&error) => match &request {
                mcp::Request::ListCalls(CallFilter {
                    pages: Some(CallPages::Network(before)),
                    ..
                }) => {
                    let is_older_page = before.is_some();
                    place.ask_for_network_calls(&request, is_older_page).await
                }
                _ => place.ask_control_plane(MCP, &request).await,
            },
            answer => answer,
        }
    }

    /// Finds a control plane node that serves the chat's tools.
    pub async fn open_tools(&self, open: OpenTools) -> Answer<ToolsStream> {
        let place = self.place()?;
        let mut result = Err(out_of_contact());
        if place.takes_part() {
            let (ours, theirs) = tokio::io::duplex(LOCAL_BUFFER);
            let (read, write) = tokio::io::split(theirs);
            let (serving, open) = (place.clone(), open.clone());
            tokio::spawn(async move {
                let me = serving.mesh.machine();
                serving.serve_tools(me, open, read, write).await
            });
            let (read, write) = tokio::io::split(ours);
            match ToolsStream::new(read, write).accepted().await {
                Ok(Err(error)) if is_worth_asking_another(&error) => result = Err(error),
                Ok(answer) => return answer,
                Err(_) => {}
            }
        }

        for node in self.other_control_plane_nodes() {
            let opened = async {
                let opened = place.mesh.open(&node, TOOLS, Priority::Normal);
                let mut stream = opened.await?;
                write_message(&mut stream.send, &serde_json::to_vec(&open)?).await?;
                let Stream { send, recv } = stream;
                ToolsStream::new(recv, send).accepted().await
            };
            match timeout(TAKE_REQUEST_WITHIN, opened).await {
                Ok(Ok(Err(error))) if is_worth_asking_another(&error) => result = Err(error),
                Ok(Ok(answer)) => return answer,
                Ok(Err(_)) | Err(_) => {}
            }
        }

        result
    }
}

/// What this node knows about its `runtime_mcp`.
#[derive(Default)]
pub(super) struct Tools {
    /// `None` if this machine does not have the program.
    program: Option<PathBuf>,
    state: Mutex<State>,
    /// Used by the ledger's leader only: who may change each login.
    logins: Mutex<HashMap<McpServerId, Arc<tokio::sync::Mutex<()>>>>,
}

#[derive(Default)]
struct State {
    /// Set while the program runs and knows the servers.
    process: Option<mpsc::Sender<ToMcp>>,
    /// Never used twice, for connections and requests.
    last_id: u64,
    /// What the program last said about each server.
    servers: BTreeMap<McpServerId, ServerStatus>,
    chats: HashMap<ConnectionId, Connected>,
    requests: HashMap<u64, oneshot::Sender<Result<mcp::Reply, String>>>,
    /// Questions that wait for a person, each with the chat it was sent to.
    asked: HashMap<u64, ConnectionId>,
    /// What the program sends to the servers of apps.
    to_apps: HashMap<ChannelId, mpsc::UnboundedSender<RawJson>>,
    locking: HashMap<u64, AbortHandle>,
    /// The newest instructions of each server, until the ledger has them.
    keeping: HashMap<McpServerId, AbortHandle>,
    /// The newest list of accounts of each router that gave one.
    accounts: BTreeMap<McpServerId, Vec<ServerStatus>>,
    /// Records the newest list of each router in the ledger.
    recording: HashMap<McpServerId, AbortHandle>,
    /// What was entered and saved for each server when a person disconnected Runtime there.
    disconnected: HashMap<McpServerId, (McpSecrets, Option<String>)>,
    /// The logins that the program may change now.
    locked: HashMap<McpServerId, LockedLogin>,
    /// The channels on which windows use a server as a person.
    persons: HashMap<ChannelId, Person>,
}

struct Person {
    machine: MachineId,
    /// `None` until messages can be passed to the window.
    window: Option<Window>,
}

struct Window {
    to: ToOther,
    /// Dropped with the channel, which ends its task.
    _open: oneshot::Sender<()>,
}

struct Connected {
    machine: MachineId,
    open: OpenTools,
    to_chat: mpsc::Sender<ToChat>,
}

/// What the ledger had when the login was locked.
#[derive(Clone, Default)]
struct LockedLogin {
    address: Option<Secret>,
    saved: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedLogin {
    /// Only ever sent to the address it was given for.
    SignedIn {
        address: Secret,
        login: Secret,
        /// A token that was entered by hand is not used beside this login.
        #[serde(default)]
        replaces_token: bool,
        /// A new ID each time a kept login is used again, so that a sign-in from before
        /// cannot take its place.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        put_back: Option<Uuid>,
    },
    /// A new ID each time, so that a sign-in from before cannot take its place.
    SignedOut(Uuid),
}

/// The logins of a server that others replaced, and what a person has to know about them.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Earlier {
    /// Kept until `runtime_mcp` has tried to end them. The newest comes last.
    logins: Vec<EarlierLogin>,
    remains: Option<RemainingSignIn>,
}

impl Earlier {
    fn keep(&mut self, login: EarlierLogin) {
        self.logins.retain(|kept| *kept != login);
        self.logins.push(login);
    }
}

impl Tools {
    pub(super) fn new(program: PathBuf) -> Self {
        Self {
            program: program.is_file().then_some(program),
            ..Self::default()
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn process(&self) -> Answer<mpsc::Sender<ToMcp>> {
        let process = self.state().process.clone();
        if let Some(process) = process {
            return Ok(process);
        }

        if self.program.is_none() {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The program runtime_mcp is missing on the control plane. Install Mycelium Runtime there again",
            ));
        }

        Err(starting())
    }

    async fn lock(&self, server: McpServerId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut logins = self.logins.lock().unwrap_or_else(PoisonError::into_inner);
            logins.entry(server).or_default().clone()
        };
        lock.lock_owned().await
    }
}

/// Ends every connection and request when the program stops, or this machine
/// leaves the network.
struct Stopping<'a>(&'a Tools);

impl Drop for Stopping<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        let channels: Vec<_> = state.persons.keys().copied().collect();
        for channel in channels {
            state.close_person(channel, SERVERS_STOPPED);
        }

        let last_id = state.last_id;
        *state = State {
            last_id,
            ..State::default()
        };
    }
}

/// Forgets a chat's connection, however it ends.
struct Leaving<'a>(&'a Tools, ConnectionId);

impl Drop for Leaving<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.chats.remove(&self.1);
        state.asked.retain(|_, asked| *asked != self.1);
    }
}

/// `runtime_mcp` stops its programs once its input ends, also if this server is
/// gone by then.
struct Running(Option<Child>);

impl Drop for Running {
    fn drop(&mut self) {
        if let (Some(process), Ok(runtime)) = (self.0.take(), Handle::try_current()) {
            runtime.spawn(wait_for_end(process));
        }
    }
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Whether it is on its way. A chat that does not read what it gets loses
    /// its connection, and opens another.
    fn send_to_chat(&mut self, connection: ConnectionId, message: ToChat) -> bool {
        let chat = self.chats.get(&connection);
        let is_sent = chat.is_some_and(|chat| chat.to_chat.try_send(message).is_ok());
        if !is_sent {
            self.chats.remove(&connection);
        }

        is_sent
    }

    fn close_person(&mut self, channel: ChannelId, reason: &str) {
        let person = self.persons.remove(&channel);
        if let Some(window) = person.and_then(|person| person.window) {
            window.to.close(Some(reason.to_owned()));
        }
    }
}

impl Place {
    pub(super) async fn keep_tools(self: Arc<Self>) {
        let (Some(ledger), Some(program)) = (&self.ledger, &self.tools.program) else {
            return;
        };
        loop {
            let mut process = Command::new(program);
            process.arg("serve").arg("--audit").arg(self.calls_file());
            for name in PROXY_VARIABLES {
                process.env_remove(name).env_remove(name.to_uppercase());
            }

            let ended = self.run_tools(ledger, process).await;
            if let Err(error) = ended {
                eprintln!("The MCP servers stopped and start again: {error:#}");
            }

            sleep(ASK_AGAIN).await;
        }
    }

    fn calls_file(&self) -> PathBuf {
        self.file
            .with_file_name(format!("tool-calls-{}.db", self.mesh.machine()))
    }

    async fn run_tools(self: &Arc<Self>, ledger: &Ledger, mut process: Command) -> Result<()> {
        let _stopping = Stopping(&self.tools);
        let mut process = process
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("runtime_mcp could not be started")?;
        let input = process.stdin.take().context("runtime_mcp has no input")?;
        let output = process.stdout.take().context("runtime_mcp has no output")?;
        let mut running = Running(Some(process));
        let (to_process, messages) = mpsc::channel(MESSAGES_WAITING);
        let ended = tokio::select! {
            ended = write_lines(input, messages) => ended,
            ended = self.hear_tools(output, &to_process) => ended,
            ended = self.tell_servers(ledger, &to_process) => ended,
        };
        self.routing.tell_reached_servers(Vec::new());
        if let Some(process) = running.0.take() {
            wait_for_end(process).await;
        }

        ended
    }

    /// Tells the program of each change to the servers, or to what groups may use.
    async fn tell_servers(&self, ledger: &Ledger, to_process: &mpsc::Sender<ToMcp>) -> Result<()> {
        let mut changes = ledger.changes();
        let mut installed = self.servers.installed();
        let mut routing = self.routing.follow();
        let mut own = self.routing.follow_own();
        let mut links = self.mesh.links();
        let mut told_routers = None;
        let mut told = None;
        let mut told_settings = None;
        let mut told_groups = None;
        loop {
            let facts = ledger.facts()?;
            let for_routers = self.for_routers(&facts);
            if told_routers.as_ref() != Some(&for_routers) {
                let message = ToMcp::ForRouters(for_routers.clone());
                to_process.send(message).await?;
                told_routers = Some(for_routers);
            }

            let mut servers = usable_servers(&facts);
            self.sign_calls(&facts, &mut servers);
            servers.extend(self.app_servers(&installed.borrow_and_update()));
            if told.as_ref() != Some(&servers) {
                to_process.send(ToMcp::Servers(servers.clone())).await?;
                told = Some(servers);
            }

            let groups = self.leads().then(|| named_groups(&facts));
            if told_groups.as_ref() != Some(&groups) {
                let follow = ToMcp::FollowInstructions(groups.clone());
                to_process.send(follow).await?;
                told_groups = Some(groups);
            }

            if told_settings.as_ref() != Some(&facts.settings) {
                to_process.send(ToMcp::RulesChanged).await?;
                told_settings = Some(facts.settings.clone());
            }

            self.tools
                .state()
                .process
                .get_or_insert_with(|| to_process.clone());
            tokio::select! {
                changed = timeout(LOOK_WHO_LEADS_EVERY, changes.next()) => {
                    if matches!(changed, Ok(false)) {
                        bail!("the ledger was closed");
                    }
                }
                _ = installed.changed() => {}
                _ = routing.changed() => {}
                _ = own.changed() => {}
                _ = links.changed() => {}
            }
        }
    }

    fn for_routers(&self, facts: &Facts) -> ForRouters {
        let state = self.tools.state();
        let mut for_routers = ForRouters {
            groups: named_groups(facts),
            ..ForRouters::default()
        };
        for (id, setting) in &facts.settings {
            let SettingId::McpServer(id) = id else {
                continue;
            };
            let kind = setting.read::<settings::McpServer>().ok();
            let Some(McpServerKind::Http { mentions, .. }) = kind.map(|setting| setting.kind)
            else {
                continue;
            };
            if mentions {
                for_routers.mentions.insert(*id);
            }

            let names = self.reached_through(facts, *id, &state.servers);
            for_routers.machines.insert(*id, names);
        }

        for_routers
    }

    /// The names of the control plane nodes that reach the server, as far as this one knows.
    fn reached_through(
        &self,
        facts: &Facts,
        server: McpServerId,
        own: &BTreeMap<McpServerId, ServerStatus>,
    ) -> Vec<String> {
        let links = self.mesh.links().borrow().clone();
        let nodes = facts.machines().filter_map(|(id, machine)| {
            let machine = machine.filter(|machine| machine.role == Role::ControlPlane)?;
            Some((id, machine.name))
        });
        let reaching = nodes.filter(|(node, _)| {
            if *node == self.mesh.machine() {
                own.get(&server).is_some_and(|it| is_reached(&it.state))
            } else {
                links.contains_key(*node) && self.routing.reaches(node, server)
            }
        });
        let mut names: Vec<String> = reaching
            .map(|(_, name)| name.chars().take(LONGEST_MACHINE_NAME).collect())
            .collect();
        names.sort();
        names.truncate(MOST_MACHINES_NAMED);
        names
    }

    /// The installed apps, each as a server whose calls are signed.
    fn app_servers(&self, installed: &BTreeMap<AppId, String>) -> Vec<McpServer> {
        let Some(signing) = self.signing() else {
            return Vec::new();
        };
        let servers = installed.iter().map(|(app, name)| McpServer {
            id: McpServerId::of_app(app),
            name: name.clone(),
            kind: ServerKind::App(AppServer {
                app: app.clone(),
                network: signing.network.clone(),
                key: signing.key.clone(),
            }),
        });
        servers.collect()
    }

    async fn hear_tools(
        self: &Arc<Self>,
        output: ChildStdout,
        to_process: &mpsc::Sender<ToMcp>,
    ) -> Result<()> {
        let mut lines = BufReader::new(output).lines();
        let mut answering = JoinSet::new();
        loop {
            let line = tokio::select! {
                line = lines.next_line() => line?.context("runtime_mcp ended")?,
                Some(_) = answering.join_next() => continue,
            };
            let message = serde_json::from_str(&line);
            // The line itself can hold a login.
            let message = message.map_err(|error| {
                anyhow::anyhow!("runtime_mcp sent something unknown: {:?}", error.classify())
            })?;
            self.hear_tool_message(message, to_process, &mut answering);
        }
    }

    pub(super) fn hear_tool_message(
        self: &Arc<Self>,
        message: FromMcp,
        to_process: &mpsc::Sender<ToMcp>,
        answering: &mut JoinSet<()>,
    ) {
        let mut state = self.tools.state();
        match message {
            FromMcp::ToAgent {
                connection,
                message,
            } => {
                state.send_to_chat(connection, ToChat::Message(message));
            }
            FromMcp::Ask { id, question } => {
                if let Question::AskPerson { connection, call } = question {
                    let call = for_any_version(call);
                    if state.send_to_chat(connection, ToChat::Ask { id, call }) {
                        state.asked.insert(id, connection);
                        return;
                    }

                    let answer = ToolAnswer::Person(PersonAnswer::NobodyToAsk);
                    let to_process = to_process.clone();
                    answering.spawn(async move {
                        let _ = to_process.send(ToMcp::Answer { id, answer }).await;
                    });
                    return;
                }

                let holds_lock = matches!(question, Question::LockLogin { .. });
                let (place, to_process) = (self.clone(), to_process.clone());
                let task = answering.spawn(async move {
                    let (answer, held) = place.answer_tools(question).await;
                    let _ = to_process.send(ToMcp::Answer { id, answer }).await;
                    if held.is_some() {
                        std::future::pending().await
                    }
                });
                if holds_lock {
                    state.locking.insert(id, task);
                }
            }
            FromMcp::Withdraw { id } => {
                if let Some(locking) = state.locking.remove(&id) {
                    locking.abort();
                }

                if let Some(connection) = state.asked.remove(&id) {
                    state.send_to_chat(connection, ToChat::Withdraw { id });
                }
            }
            FromMcp::Reply { id, result } => {
                if let Some(waiting) = state.requests.remove(&id) {
                    let _ = waiting.send(result);
                }
            }
            FromMcp::Instructions {
                server,
                address,
                instructions,
            } => {
                state.disconnected.remove(&server);
                let place = self.clone();
                let keeping = answering.spawn(async move {
                    while place
                        .keep_instructions(server, &address, &instructions)
                        .await
                        .is_err()
                    {
                        sleep(ASK_AGAIN).await;
                    }
                });
                if let Some(earlier) = state.keeping.insert(server, keeping) {
                    earlier.abort();
                }
            }
            FromMcp::InstructionsDisconnected { server, address } => {
                let facts = self.facts().ok();
                let now = facts.and_then(|facts| entered_and_login(&facts, server));
                if let Some(now) = now.filter(|(it, _)| it.address.as_ref() == Some(&address)) {
                    state.disconnected.insert(server, now);
                }
            }
            FromMcp::ToPerson { channel, message } => {
                let person = state.persons.get(&channel);
                let window = person.and_then(|person| person.window.as_ref());
                if window.is_some_and(|window| !window.to.send(message)) {
                    state.close_person(channel, "The window was too slow to take its messages");
                }
            }
            FromMcp::ClosePerson { channel, reason } => {
                state.close_person(channel, &reason);
            }
            FromMcp::OpenApp { channel, app } => {
                let (to_app, messages) = mpsc::unbounded_channel();
                state.to_apps.insert(channel, to_app);
                let (place, to_process) = (self.clone(), to_process.clone());
                answering.spawn(async move {
                    let ended = place
                        .connect_app(channel, &app, messages, &to_process)
                        .await;
                    place.tools.state().to_apps.remove(&channel);
                    if let Err(reason) = ended {
                        let closed = ToMcp::AppClosed { channel, reason };
                        let _ = to_process.send(closed).await;
                    }
                });
            }
            FromMcp::ToApp { channel, message } => {
                if let Some(to_app) = state.to_apps.get(&channel) {
                    let _ = to_app.send(message);
                }
            }
            FromMcp::CloseApp { channel } => {
                state.to_apps.remove(&channel);
            }
            FromMcp::Noted {
                connection,
                app,
                text,
            } => {
                state.send_to_chat(connection, ToChat::Noted { app, text });
            }
            FromMcp::AccountsChanged { router, accounts } => {
                state.accounts.insert(router, accounts.clone());
                let place = self.clone();
                let recording = answering.spawn(async move {
                    loop {
                        let status = place.tools.state().servers.get(&router).cloned();
                        let status = status.and_then(|status| status.router);
                        let recorded = place.record_accounts(router, &accounts, status);
                        if recorded.await.is_ok() {
                            return;
                        }

                        sleep(ASK_AGAIN).await;
                    }
                });
                if let Some(earlier) = state.recording.insert(router, recording) {
                    earlier.abort();
                }

                drop(state);
                self.routing.server_changed();
            }
            FromMcp::Mentioned { router, mention } => {
                let (place, to_process) = (self.clone(), to_process.clone());
                answering.spawn(async move {
                    let mut attempts = 0;
                    while let Err(error) = place.store_mention(router, &mention).await {
                        attempts += 1;
                        let is_out_of_contact = error.reason == ErrorReason::Unavailable;
                        if !is_out_of_contact && attempts >= STORE_MENTION_AGAIN {
                            eprintln!(
                                "A mention was not stored and comes again: {}",
                                error.message
                            );
                            return;
                        }

                        sleep(ASK_AGAIN).await;
                    }

                    let mention = mention.id;
                    let stored = ToMcp::MentionStored { router, mention };
                    let _ = to_process.send(stored).await;
                });
            }
            FromMcp::ServerChanged(status) => {
                state.servers.insert(status.server, status);
                let reached = state.servers.values();
                let reached = reached.filter(|it| is_reached(&it.state));
                let reached = reached.map(|it| it.server).collect();
                drop(state);
                self.routing.tell_reached_servers(reached);
                self.routing.server_changed();
            }
        }
    }

    /// Carries MCP between the program and the server of an app, until the program closes
    /// the channel. Fails with the reason if the other end does.
    async fn connect_app(
        &self,
        channel: ChannelId,
        app: &AppId,
        mut messages: mpsc::UnboundedReceiver<RawJson>,
        to_process: &mpsc::Sender<ToMcp>,
    ) -> Result<(), Option<String>> {
        let opened = self.servers.open(app, OpenedBy::Mcp).await;
        let ChannelEnd {
            to_other,
            mut from_other,
        } = opened.map_err(|error| Some(error.message))?;
        loop {
            let (message, _room) = tokio::select! {
                message = messages.recv() => {
                    let Some(message) = message else {
                        to_other.close(None);
                        return Ok(());
                    };
                    if let Err(error) = ToOther::check(&message) {
                        match refused_request(&message, &error.message) {
                            Some(answer) => (answer, None),
                            None => continue,
                        }
                    } else if to_other.send(message) {
                        continue;
                    } else {
                        return Err(Some("It is too slow to take its messages".to_owned()));
                    }
                }
                next = from_other.next() => next?,
            };
            let message = ToMcp::FromApp { channel, message };
            if to_process.send(message).await.is_err() {
                return Ok(());
            }
        }
    }

    /// The answer, and the right that comes with it for as long as it is kept.
    async fn answer_tools(&self, question: Question) -> (ToolAnswer, Option<Box<dyn Any + Send>>) {
        let answer = match question {
            Question::CheckTools { connection, tools } => {
                let rules = self.check_tools(connection, &tools);
                Ok(ToolAnswer::Rules(
                    rules.unwrap_or_else(|_| vec![Rule::Deny; tools.len()]),
                ))
            }
            Question::LockLogin { server, address } => match self.lock_login(server, address).await
            {
                Ok((login, held)) => {
                    let facts = self.facts();
                    let earlier_logins = facts.map(|facts| logins_to_end(&facts, server));
                    let locked = ToolAnswer::LoginLocked {
                        login,
                        earlier_logins: earlier_logins.unwrap_or_default(),
                    };
                    return (locked, Some(held));
                }
                Err(error) => Err(error),
            },
            Question::SaveLogin {
                server,
                login,
                is_new_sign_in,
            } => {
                let saved = self.save_login(server, login, is_new_sign_in).await;
                saved.map(|()| ToolAnswer::LoginSaved)
            }
            Question::ForgetLogin {
                server,
                address,
                login,
                remains,
            } => {
                let login = EarlierLogin { address, login };
                let forgotten = self.forget_login(server, login, remains).await;
                forgotten.map(|()| ToolAnswer::LoginSaved)
            }
            Question::AskPerson { .. } => Ok(ToolAnswer::Person(PersonAnswer::NobodyToAsk)),
        };
        let answer = answer.unwrap_or_else(|error| ToolAnswer::Failed(error.message));
        (answer, None)
    }

    pub(super) fn check_tools(
        &self,
        connection: ConnectionId,
        tools: &[CheckedTool],
    ) -> Answer<Vec<Rule>> {
        let (machine, open) = {
            let state = self.tools.state();
            let connected = state.chats.get(&connection).ok_or_else(starting)?;
            (connected.machine.clone(), connected.open.clone())
        };
        let facts = self.facts()?;
        let chat = owned_chat(&facts, open.chat, open.term)?;
        let rules = rules(&facts.settings);
        let access = rules.identify(&machine, &chat, open.term);
        let access = access.map_err(not_allowed)?;
        let tools = tools.iter();
        Ok(tools
            .map(|CheckedTool { tool, kind }| {
                let server = SettingId::McpServer(tool.server);
                let is_known = kind.is_some()
                    || facts.settings.contains_key(&server)
                    || accounts::is_account(&facts, tool.server);
                if !is_known {
                    return Rule::Deny;
                }

                access.tool(tool.server, &tool.tool, *kind, false)
            })
            .collect())
    }

    /// Waits until no other node may change this login. The ledger's leader
    /// keeps the order. Fails if the person has replaced `address` since.
    async fn lock_login(
        &self,
        server: McpServerId,
        address: Secret,
    ) -> Answer<(Option<Secret>, Box<dyn Any + Send>)> {
        let leader = self.ledger()?.leader().ok_or_else(out_of_contact)?;
        let held: Box<dyn Any + Send> = if leader == *self.mesh.machine() {
            Box::new(self.tools.lock(server).await)
        } else {
            let asked = async {
                let opened = self.mesh.open(&leader, LOCK_LOGIN, Priority::Normal);
                let mut stream = opened.await?;
                write_message(&mut stream.send, &serde_json::to_vec(&server)?).await?;
                let saved = read_message(&mut stream.recv).await?;
                let saved: Answer<Option<String>> = serde_json::from_slice(&saved)?;
                anyhow::Ok((saved, stream))
            };
            let (saved, stream) = asked.await.map_err(|_| out_of_contact())?;
            saved?;
            Box::new(stream)
        };
        let facts = self.facts_with_login(server).await?;
        let entered = entered(&facts, server)?.and_then(|secrets| secrets.address);
        if entered.as_ref() != Some(&address) {
            return Err(refusal(
                ErrorReason::Conflict,
                "The server's address was changed. Sign in again",
            ));
        }

        let saved = facts.secrets.get(&login_name(server)).cloned();
        let login = login_for(Some(&address), saved.as_deref());
        let locked = LockedLogin {
            address: Some(address),
            saved,
        };
        self.tools.state().locked.insert(server, locked);
        Ok((login, held))
    }

    /// What the ledger says, with every change to this login up to now.
    async fn facts_with_login(&self, server: McpServerId) -> Answer<Arc<Facts>> {
        let facts = self.facts()?;
        let name = login_name(server);
        let Some(saved) = facts.secrets.get(&name) else {
            return Ok(facts);
        };
        let unchanged = self.ledger()?.set_secret(&name, Some(saved), Some(saved));
        let unchanged = unchanged.await;
        if !came_second(&unchanged) {
            unchanged.map_err(not_changed)?;
        }

        self.facts()
    }

    /// Lets another control plane node change a login, until it closes the stream.
    pub(super) async fn lend_login(&self, node: &MachineId, server: McpServerId, stream: Stream) {
        let Stream { mut send, mut recv } = stream;
        if !self.leads() || !self.control_plane().contains(node) {
            return;
        }

        let hung_up = async move {
            let _ = recv.read_u8().await;
        };
        let lending = async {
            let _held = self.tools.lock(server).await;
            let facts = self.facts();
            let saved = facts.map(|facts| facts.secrets.get(&login_name(server)).cloned());
            let Ok(saved) = serde_json::to_vec(&saved) else {
                return;
            };
            if write_message(&mut send, &saved).await.is_ok() {
                std::future::pending().await
            }
        };
        tokio::select! {
            () = hung_up => {}
            () = lending => {}
        }
    }

    /// Only for the login that was locked: one that a person replaced or removed
    /// meanwhile stays as it is. A new sign-in keeps the login that it replaces, and takes
    /// the place of a token that was entered by hand.
    async fn save_login(
        &self,
        server: McpServerId,
        login: Secret,
        is_new_sign_in: bool,
    ) -> Answer<()> {
        let locked = self.tools.state().locked.get(&server).cloned();
        let LockedLogin { address, saved } = locked.unwrap_or_default();
        let (Some(address), Some(saved)) = (address, saved) else {
            return Err(internal("The login was not locked"));
        };
        let name = login_name(server);
        let facts = self.facts_with_login(server).await?;
        if facts.secrets.get(&name) != Some(&saved) {
            return Err(not_changed(Refusal::SecretChanged.into()));
        }

        let used = in_use(Some(&saved)).filter(|(used, _)| used.address == address);
        let replaces_token = is_new_sign_in || used.as_ref().is_some_and(|(_, it)| *it);
        if is_new_sign_in && let Some((used, _)) = used {
            self.change_earlier(server, |earlier| earlier.keep(used.clone()))
                .await?;
        }

        let next = SavedLogin::SignedIn {
            address: address.clone(),
            login,
            replaces_token,
            put_back: None,
        };
        let next = super::json(&next)?.as_str().to_owned();
        let set = self.ledger()?.set_secret(&name, Some(&saved), Some(&next));
        set.await.map_err(not_changed)?;
        let locked = LockedLogin {
            address: Some(address),
            saved: Some(next),
        };
        self.tools.state().locked.insert(server, locked);
        if is_new_sign_in {
            let _ = self.remove_token(&facts, server).await;
        }

        Ok(())
    }

    /// Forgets a login that `runtime_mcp` tried to end. If it is in use, the server is signed
    /// out, but not if `remains` says that the login still works: then a person has put it back in
    /// use meanwhile, and it stays.
    async fn forget_login(
        &self,
        server: McpServerId,
        login: EarlierLogin,
        remains: Option<RemainingSignIn>,
    ) -> Answer<()> {
        let facts = self.facts_with_login(server).await?;
        if !facts.settings.contains_key(&SettingId::McpServer(server)) {
            return Ok(());
        }

        let name = login_name(server);
        let saved = facts.secrets.get(&name).map(String::as_str);
        if let Some((used, replaces_token)) = in_use(saved)
            && used == login
        {
            if remains.is_some() {
                return Ok(());
            }

            let next = super::json(&SavedLogin::SignedOut(Uuid::now_v7()))?;
            let set = self
                .ledger()?
                .set_secret(&name, saved, Some(next.as_str()))
                .await;
            if !came_second(&set) {
                set.map_err(not_changed)?;
                if replaces_token {
                    self.remove_token(&facts, server).await?;
                }
            }
        }

        self.change_earlier(server, |earlier| {
            earlier.logins.retain(|kept| *kept != login);
            if remains.is_some() {
                earlier.remains.clone_from(&remains);
            }
        })
        .await
    }

    /// Changes what is kept about a server's earlier logins, also if others change it at
    /// the same time. Nothing is kept for a server that was removed.
    async fn change_earlier(
        &self,
        server: McpServerId,
        change: impl Fn(&mut Earlier),
    ) -> Answer<()> {
        let ledger = self.ledger()?;
        let name = earlier_name(server);
        let mut attempts = 0;
        loop {
            let facts = self.facts()?;
            let before = facts.secrets.get(&name).map(String::as_str);
            let now = earlier_of(&facts, server);
            let mut next = now.clone();
            change(&mut next);
            if next == now {
                return Ok(());
            }

            let next = super::json(&next)?;
            let set = ledger.set_secret(&name, before, Some(next.as_str())).await;
            if came_second(&set) && attempts < CHANGE_AGAIN {
                attempts += 1;
                continue;
            }

            set.map_err(not_changed)?;
            let facts = self.facts()?;
            if !facts.settings.contains_key(&SettingId::McpServer(server)) {
                let forgotten = ledger.set_secret(&name, None, None);
                forgotten.await.map_err(not_changed)?;
            }

            return Ok(());
        }
    }

    pub(super) fn mcp_servers(&self) -> Answer<Vec<ServerStatus>> {
        let facts = self.facts()?;
        self.tools.process()?;
        let mut lost = self.lost_mentions().unwrap_or_default();
        let state = self.tools.state();
        let servers = facts.settings.keys().filter_map(|id| match id {
            SettingId::McpServer(id) => Some(*id),
            _ => None,
        });
        let installed = self.servers.installed();
        let installed = installed.borrow();
        let apps = installed.iter().map(|(app, name)| {
            let id = McpServerId::of_app(app);
            let known = state.servers.get(&id).cloned();
            known.unwrap_or_else(|| ServerStatus {
                app: Some(InternalApp {
                    app: app.clone(),
                    name: name.clone(),
                }),
                ..status(id, ServerState::Connecting)
            })
        });
        Ok(servers
            .flat_map(|id| {
                let now = entered_and_login(&facts, id);
                let mut status = match server(&facts, id) {
                    Ok(_) => {
                        let known = state.servers.get(&id).cloned();
                        known.unwrap_or_else(|| status(id, ServerState::Connecting))
                    }
                    Err(error) => status(id, ServerState::Invalid(error.message)),
                };
                if now.is_some() && state.disconnected.get(&id) == now.as_ref() {
                    status.state = ServerState::NeedsLogin;
                }

                let saved = facts.settings.get(&SettingId::Instructions(id));
                let saved = saved.and_then(|saved| saved.read::<mcp::Instructions>().ok());
                status.has_saved_instructions = saved.is_some_and(|saved| {
                    let mut texts = saved.groups.values().chain([&saved.for_all]);
                    texts.any(|text| !text.trim().is_empty())
                });
                status.has_client_secret = now.is_some_and(|(it, _)| it.client_secret.is_some());
                status.old_sign_in_remains = earlier_of(&facts, id).remains;
                let kept = accounts::kept_of(&facts, id);
                let heard = state.accounts.get(&id).map(Vec::as_slice);
                if heard.is_none() && status.router.is_none() {
                    status.router = kept.as_ref().map(|kept| RouterStatus {
                        page: kept.page.clone(),
                        offers_mentions: kept.offers_mentions,
                        mentions_need_sign_in: false,
                        last_answered_at: None,
                        reached_through: Vec::new(),
                    });
                }

                if let Some(router) = &mut status.router {
                    router.reached_through = self.reached_through(&facts, id, &state.servers);
                }

                let mut of_accounts = kept.map_or_else(Vec::new, |kept| {
                    accounts::account_statuses(id, &kept, heard, &status.state)
                });
                for account in &mut of_accounts {
                    account.lost_mentions = lost.remove(&account.server);
                }

                std::iter::once(status).chain(of_accounts)
            })
            .chain(apps)
            .collect())
    }

    /// The servers that are at one of these addresses, each with that address.
    pub(super) fn find_addresses(
        &self,
        addresses: &[Secret],
    ) -> Answer<BTreeMap<McpServerId, Secret>> {
        let facts = self.facts()?;
        let servers = facts.settings.keys().filter_map(|id| match id {
            SettingId::McpServer(id) => Some(*id),
            _ => None,
        });
        let found = servers.filter_map(|id| {
            let own = entered(&facts, id).ok()??.address?;
            let found = addresses.iter().find(|it| is_same_server(it, &own))?;
            Some((id, found.clone()))
        });
        Ok(found.collect())
    }

    /// Signs in to a server or lists its calls for `caller`, the machine that asks.
    pub(super) async fn mcp(
        &self,
        caller: &MachineId,
        request: mcp::Request,
    ) -> Answer<mcp::Reply> {
        let is_try_again = matches!(request, mcp::Request::TryAgain { .. });
        if is_try_again && caller != self.mesh.machine() && self.control_plane().contains(caller) {
            return self.ask_tools(request).await;
        }

        if !(is_for_one_node(&request) && self.control_plane().contains(caller)) {
            rules(&self.facts()?.settings)
                .may_change_settings(caller)
                .map_err(not_allowed)?;
        }

        if is_try_again {
            return self.try_again_on_every_node(request).await;
        }

        if let mcp::Request::CloseSignInNotice { server } = request {
            self.change_earlier(server, |earlier| earlier.remains = None)
                .await?;
            return Ok(mcp::Reply::Done);
        }

        if let mcp::Request::ListCalls(filter) = &request
            && let Some(CallPages::Network(before)) = &filter.pages
        {
            let calls = self.calls_of_network(filter, before.as_ref()).await;
            return Ok(calls);
        }

        self.ask_tools(request).await
    }

    /// Has every control plane node in reach try the server again, because each has a
    /// connection of its own. Fails only if none did.
    async fn try_again_on_every_node(&self, request: mcp::Request) -> Answer<mcp::Reply> {
        let links = self.mesh.links().borrow().clone();
        let mut nodes = self.control_plane();
        nodes.retain(|node| node == self.mesh.machine() || links.contains_key(node));
        let asked = nodes.into_iter().map(|node| {
            let request = request.clone();
            async move {
                let answer = async {
                    if node == *self.mesh.machine() {
                        return Some(self.ask_tools(request).await);
                    }

                    ask(&self.mesh, &node, MCP, &request).await
                };
                let answer = timeout(NODE_TRIES_AGAIN_WITHIN, answer).await;
                answer.ok().flatten()
            }
        });
        let answers: Vec<Answer<mcp::Reply>> =
            join_all(asked).await.into_iter().flatten().collect();
        if answers.contains(&Ok(mcp::Reply::Done)) {
            return Ok(mcp::Reply::Done);
        }

        answers
            .into_iter()
            .next()
            .unwrap_or_else(|| Err(out_of_contact()))
    }

    /// Asks the control plane nodes one after another for the calls of the network.
    /// A node with an older version lists only its own, so the next one is asked too.
    async fn ask_for_network_calls(
        &self,
        request: &mcp::Request,
        is_older_page: bool,
    ) -> Answer<mcp::Reply> {
        let mut result = Err(out_of_contact());
        let mut only_its_own = None;
        for node in self.control_plane() {
            let answer: Option<Answer<mcp::Reply>> = ask(&self.mesh, &node, MCP, request).await;
            match answer {
                Some(Ok(mcp::Reply::Calls(calls))) => only_its_own = Some((node, calls)),
                Some(Err(error)) if is_worth_asking_another(&error) => result = Err(error),
                Some(answer) => return answer,
                None => {}
            }
        }

        let Some((node, mut calls)) = only_its_own else {
            return result;
        };
        if is_older_page {
            calls.clear();
        }

        for call in &mut calls {
            call.node = Some(node.clone());
        }

        let missing = vec![MissingCalls {
            node,
            reason: MissingReason::OnlyItsOwn,
        }];
        Ok(mcp::Reply::NetworkCalls { calls, missing })
    }

    /// Lists the calls of every control plane node, and names those that did not.
    async fn calls_of_network(
        &self,
        filter: &CallFilter,
        before: Option<&CallPosition>,
    ) -> mcp::Reply {
        let limit = filter.limit.min(MOST_CALLS_AT_ONCE);
        let asked = self.control_plane().into_iter().map(|node| async move {
            let request = mcp::Request::ListCalls(CallFilter {
                pages: Some(older_on_node(before, &node)),
                limit,
                ..filter.clone()
            });
            let answer = async {
                if node == *self.mesh.machine() {
                    return Some(self.ask_tools(request).await);
                }

                ask(&self.mesh, &node, MCP, &request).await
            };
            let answer = timeout(NODE_LISTS_CALLS_WITHIN, answer).await;
            (node, answer)
        });
        let mut calls = Vec::new();
        let mut missing = Vec::new();
        for (node, answer) in join_all(asked).await {
            let reason = match answer {
                Ok(Some(Ok(mcp::Reply::NetworkCalls { calls: its, .. }))) => {
                    calls.extend(its.into_iter().map(|call| RecordedCall {
                        node: Some(node.clone()),
                        ..call
                    }));
                    continue;
                }
                Ok(Some(Ok(mcp::Reply::Calls(_)))) => MissingReason::OlderVersion,
                _ => MissingReason::NotAnswered,
            };
            missing.push(MissingCalls { node, reason });
        }

        calls.sort_by(|one, other| {
            let by_time = other.at.cmp(&one.at);
            let by_node = by_time.then_with(|| one.node.cmp(&other.node));
            by_node.then_with(|| other.id.cmp(&one.id))
        });
        calls.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
        mcp::Reply::NetworkCalls { calls, missing }
    }

    /// Has the `runtime_mcp` of this node answer.
    async fn ask_tools(&self, request: mcp::Request) -> Answer<mcp::Reply> {
        let process = self.tools.process()?;
        let (reply, replied) = oneshot::channel();
        let id = {
            let mut state = self.tools.state();
            let id = state.next_id();
            state.requests.insert(id, reply);
            id
        };
        let sent = process.send(ToMcp::Request { id, request }).await;
        sent.map_err(|_| starting())?;
        let result = replied.await.map_err(|_| starting())?;
        result.map_err(|message| refusal(ErrorReason::InvalidRequest, message))
    }

    /// Sets what a person entered for a server. See [`Place::replace_secrets`].
    pub(super) async fn set_mcp_secrets(
        &self,
        server: McpServerId,
        secrets: Option<McpSecrets>,
    ) -> Answer<()> {
        let is_set_up = self
            .facts()?
            .settings
            .contains_key(&SettingId::McpServer(server));
        if !is_set_up && secrets.is_some() {
            return Err(unknown_server());
        }

        self.replace_secrets(server, None, secrets).await
    }

    /// Keeps everything else that was entered for the server. Its login stays too, unless
    /// `replaces_login` is set: see [`Place::replace_secrets`].
    pub(super) async fn change_mcp_secrets(
        &self,
        server: McpServerId,
        replaces_login: bool,
        change: impl FnOnce(&mut McpSecrets),
    ) -> Answer<()> {
        let facts = self.facts()?;
        if !facts.settings.contains_key(&SettingId::McpServer(server)) {
            return Err(unknown_server());
        }

        let mut secrets = entered(&facts, server)?.unwrap_or_default();
        change(&mut secrets);
        let name = secrets_name(server);
        let before = facts.secrets.get(&name).map(String::as_str);
        if replaces_login {
            return self.replace_secrets(server, before, Some(secrets)).await;
        }

        let next = super::json(&secrets)?;
        let set = self
            .ledger()?
            .set_secret(&name, before, Some(next.as_str()));
        set.await.map_err(not_changed)
    }

    /// Writes what was entered for the server, over `before` if that is set. The login in use
    /// is kept to be ended, and no sign-in that began before can be saved. Without a token,
    /// the newest kept login for the address is used again. If the write fails, the server
    /// stays signed in.
    async fn replace_secrets(
        &self,
        server: McpServerId,
        before: Option<&str>,
        secrets: Option<McpSecrets>,
    ) -> Answer<()> {
        let next = secrets.as_ref().map(super::json).transpose()?;
        let ledger = self.ledger()?;
        let (used, signed_out) = self.sign_out(server).await?;
        let name = secrets_name(server);
        let set = ledger.set_secret(&name, before, next.as_ref().map(RawJson::as_str));
        if let Err(error) = set.await {
            if let Some((used, replaces_token)) = used {
                let _ = self
                    .put_back(server, &signed_out, used, replaces_token)
                    .await;
            }

            return Err(not_changed(error));
        }

        let name = login_name(server);
        let Some(secrets) = secrets else {
            let forgotten = ledger.set_secret(&name, None, None);
            forgotten.await.map_err(not_changed)?;
            return self
                .change_earlier(server, |earlier| earlier.logins.clear())
                .await;
        };
        let (_, signed_out) = self.sign_out(server).await?;

        let facts = self.facts()?;
        let address = secrets.address.filter(|_| secrets.token.is_none());
        let kept = earlier_of(&facts, server).logins.into_iter();
        let back = kept
            .rev()
            .find(|kept| Some(&kept.address) == address.as_ref());
        match back {
            Some(back) => self.put_back(server, &signed_out, back, false).await,
            None => Ok(()),
        }
    }

    /// Uses a kept login again, unless something else took the place of `signed_out`.
    async fn put_back(
        &self,
        server: McpServerId,
        signed_out: &str,
        login: EarlierLogin,
        replaces_token: bool,
    ) -> Answer<()> {
        let next = super::json(&SavedLogin::SignedIn {
            address: login.address.clone(),
            login: login.login.clone(),
            replaces_token,
            put_back: Some(Uuid::now_v7()),
        })?;
        let name = login_name(server);
        let set = self
            .ledger()?
            .set_secret(&name, Some(signed_out), Some(next.as_str()))
            .await;
        if came_second(&set) {
            return Ok(());
        }

        set.map_err(not_changed)?;
        self.change_earlier(server, |earlier| {
            earlier.logins.retain(|kept| *kept != login);
        })
        .await
    }

    /// Signs the server out, after keeping the login that was in use. Returns that login,
    /// whether it takes the place of an entered token, and what is saved now.
    async fn sign_out(
        &self,
        server: McpServerId,
    ) -> Answer<(Option<(EarlierLogin, bool)>, String)> {
        let ledger = self.ledger()?;
        let name = login_name(server);
        let next = super::json(&SavedLogin::SignedOut(Uuid::now_v7()))?;
        let mut attempts = 0;
        loop {
            let facts = self.facts()?;
            let saved = facts.secrets.get(&name).map(String::as_str);
            let used = in_use(saved);
            if let Some((used, _)) = &used {
                self.change_earlier(server, |earlier| earlier.keep(used.clone()))
                    .await?;
            }

            let set = ledger.set_secret(&name, saved, Some(next.as_str())).await;
            if came_second(&set) && attempts < CHANGE_AGAIN {
                attempts += 1;
                continue;
            }

            set.map_err(not_changed)?;
            return Ok((used, next.as_str().to_owned()));
        }
    }

    /// Removes the token that a person had entered in `facts`, and keeps everything else. What
    /// was entered since then stays.
    async fn remove_token(&self, facts: &Facts, server: McpServerId) -> Answer<()> {
        let secrets = entered(facts, server)?.filter(|secrets| secrets.token.is_some());
        let Some(mut secrets) = secrets else {
            return Ok(());
        };
        secrets.token = None;
        let (name, next) = (secrets_name(server), super::json(&secrets)?);
        let before = facts.secrets.get(&name).map(String::as_str);
        let set = self
            .ledger()?
            .set_secret(&name, before, Some(next.as_str()))
            .await;
        if came_second(&set) {
            return Ok(());
        }

        set.map_err(not_changed)
    }

    /// Connects a chat of `machine` to its tools until either side hangs up.
    pub(super) async fn serve_tools(
        &self,
        machine: &MachineId,
        open: OpenTools,
        mut read: impl AsyncRead + Unpin,
        mut write: impl AsyncWrite + Unpin,
    ) -> Result<()> {
        let opened = self.connect_chat(machine, open);
        let allowed = opened.as_ref().map(drop);
        let allowed = serde_json::to_vec(&allowed)?;
        let Ok((opened, to_process, mut to_chat)) = opened else {
            return write_message(&mut write, &allowed).await;
        };
        let connection = opened.connection;
        let _leaving = Leaving(&self.tools, connection);
        write_message(&mut write, &allowed).await?;
        to_process.send(ToMcp::ChatOpened(opened)).await?;
        let reading = async {
            loop {
                let message = serde_json::from_slice(&read_message(&mut read).await?)?;
                let message = match message {
                    FromChat::Message(message) => ToMcp::FromAgent {
                        connection,
                        message,
                    },
                    FromChat::Answered { id, answer } => {
                        let mut state = self.tools.state();
                        if state.asked.get(&id) != Some(&connection) {
                            continue;
                        }

                        state.asked.remove(&id);
                        let answer = ToolAnswer::Person(answer);
                        ToMcp::Answer { id, answer }
                    }
                };
                to_process.send(message).await?;
            }
        };
        let writing = async {
            while let Some(message) = to_chat.recv().await {
                write_message(&mut write, &serde_json::to_vec(&message)?).await?;
            }

            anyhow::Ok(())
        };
        let ended: Result<()> = tokio::select! {
            ended = reading => ended,
            ended = writing => ended,
        };
        to_process.send(ToMcp::ChatClosed { connection }).await?;
        ended
    }

    pub(super) fn connect_chat(
        &self,
        machine: &MachineId,
        open: OpenTools,
    ) -> Answer<(ChatOpened, mpsc::Sender<ToMcp>, mpsc::Receiver<ToChat>)> {
        let process = self.tools.process()?;
        let facts = self.facts()?;
        let chat = owned_chat(&facts, open.chat, open.term)?;
        let rules = rules(&facts.settings);
        rules
            .identify(machine, &chat, open.term)
            .map_err(not_allowed)?;
        let (to_chat, messages) = mpsc::channel(MESSAGES_WAITING);
        let mut state = self.tools.state();
        let opened = ChatOpened {
            connection: ConnectionId(state.next_id()),
            chat: open.chat,
            group: chat.group,
            worker: machine.clone(),
            agent: open.agent.clone(),
            answer_within_ms: open.answer_within_ms,
            tags: open.tags.clone(),
        };
        let connected = Connected {
            machine: machine.clone(),
            open,
            to_chat,
        };
        state.chats.insert(opened.connection, connected);
        Ok((opened, process, messages))
    }
}

/// Asks one node for what comes after `before` in the list of all control plane nodes.
pub(super) fn older_on_node(before: Option<&CallPosition>, node: &MachineId) -> CallPages {
    let (at, id) = match before {
        None => (Timestamp(u64::MAX), u64::MAX),
        Some(before) => {
            let id = match node.cmp(&before.node) {
                Ordering::Less => 0,
                Ordering::Equal => before.id,
                Ordering::Greater => u64::MAX,
            };
            (before.at, id)
        }
    };
    CallPages::Node { at, id }
}

fn is_for_one_node(request: &mcp::Request) -> bool {
    matches!(
        request,
        mcp::Request::ListCalls(CallFilter {
            pages: Some(CallPages::Node { .. }),
            ..
        })
    )
}

async fn wait_for_end(mut process: Child) {
    if timeout(TOOLS_STOP_WITHIN, process.wait()).await.is_err() {
        let _ = process.kill().await;
    }
}

/// Answers a request that is not passed on. `None` if nobody waits for an answer.
fn refused_request(message: &RawJson, reason: &str) -> Option<RawJson> {
    #[derive(Deserialize)]
    struct Request {
        id: serde_json::Value,
        #[serde(rename = "method")]
        _method: String,
    }

    let Request { id, .. } = message.read().ok()?;
    let error = json!({ "code": -32600, "message": reason });
    RawJson::of(&json!({ "jsonrpc": "2.0", "id": id, "error": error })).ok()
}

async fn write_lines(mut input: ChildStdin, mut messages: mpsc::Receiver<ToMcp>) -> Result<()> {
    while let Some(message) = messages.recv().await {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        input.write_all(&line).await?;
    }

    Ok(())
}

pub(super) fn secret_names(server: McpServerId) -> [String; 4] {
    [
        secrets_name(server),
        login_name(server),
        proven_name(server),
        earlier_name(server),
    ]
}

fn secrets_name(server: McpServerId) -> String {
    format!("mcp/{server}")
}

fn login_name(server: McpServerId) -> String {
    format!("mcp/{server}/login")
}

fn earlier_name(server: McpServerId) -> String {
    format!("mcp/{server}/earlier_logins")
}

/// A record that is missing or cannot be read counts as empty.
fn earlier_of(facts: &Facts, server: McpServerId) -> Earlier {
    let saved = facts.secrets.get(&earlier_name(server));
    let saved = saved.and_then(|saved| serde_json::from_str(saved).ok());
    saved.unwrap_or_default()
}

/// The logins that `runtime_mcp` has to end. The one in use is not among them.
fn logins_to_end(facts: &Facts, server: McpServerId) -> Vec<EarlierLogin> {
    let used = in_use(facts.secrets.get(&login_name(server)).map(String::as_str));
    let mut logins = earlier_of(facts, server).logins;
    logins.retain(|kept| used.as_ref().is_none_or(|(used, _)| used != kept));
    logins
}

/// Whether another change to the secret came first.
fn came_second(set: &Result<(), LedgerError>) -> bool {
    matches!(set, Err(LedgerError::Refused(Refusal::SecretChanged)))
}

pub(super) fn entered(facts: &Facts, server: McpServerId) -> Answer<Option<McpSecrets>> {
    let entered = facts.secrets.get(&secrets_name(server));
    let entered = entered
        .map(|entered| serde_json::from_str(entered))
        .transpose();
    entered.map_err(|_| internal("What was entered for this server cannot be read. Enter it again"))
}

/// The login in what is saved, and whether it takes the place of an entered token.
fn in_use(saved: Option<&str>) -> Option<(EarlierLogin, bool)> {
    match serde_json::from_str(saved?).ok()? {
        SavedLogin::SignedIn {
            address,
            login,
            replaces_token,
            ..
        } => Some((EarlierLogin { address, login }, replaces_token)),
        SavedLogin::SignedOut(_) => None,
    }
}

fn login_for(address: Option<&Secret>, saved: Option<&str>) -> Option<Secret> {
    let (used, _) = in_use(saved)?;
    (Some(&used.address) == address).then_some(used.login)
}

/// What a person entered for the server, and the login saved for it.
fn entered_and_login(facts: &Facts, server: McpServerId) -> Option<(McpSecrets, Option<String>)> {
    let entered = entered(facts, server).ok().flatten()?;
    let saved = facts.secrets.get(&login_name(server)).cloned();
    Some((entered, saved))
}

pub(super) fn usable_servers(facts: &Facts) -> Vec<McpServer> {
    let servers = facts.settings.keys().filter_map(|id| match id {
        SettingId::McpServer(id) => server(facts, *id).ok(),
        _ => None,
    });
    servers.collect()
}

/// A server with everything that `runtime_mcp` needs to use it.
fn server(facts: &Facts, id: McpServerId) -> Answer<McpServer> {
    let setting = facts.settings.get(&SettingId::McpServer(id));
    let setting = setting.and_then(|setting| setting.read::<settings::McpServer>().ok());
    let settings::McpServer { name, kind } = setting
        .ok_or_else(|| internal("This server's settings cannot be read. Enter them again"))?;
    let McpSecrets {
        address,
        headers,
        token,
        client_secret,
        environment,
    } = entered(facts, id)?.unwrap_or_default();
    let kind = match kind {
        McpServerKind::Http {
            allow_private_addresses,
            client_id,
            mentions: _,
        } => {
            let address = address.ok_or_else(|| {
                refusal(
                    ErrorReason::Unavailable,
                    "This server has no address. Enter it in the server's settings",
                )
            })?;
            let saved = facts.secrets.get(&login_name(id)).map(String::as_str);
            let replaces_token =
                in_use(saved).is_some_and(|(used, replaces)| replaces && used.address == address);
            ServerKind::Http(HttpServer {
                login: login_for(Some(&address), saved),
                address,
                allow_private_addresses,
                headers,
                token: token.filter(|_| !replaces_token),
                client: client_id.map(|client_id| RegisteredClient {
                    client_id,
                    client_secret,
                }),
                signing: None,
                network: None,
                earlier_logins: logins_to_end(facts, id),
                accounts: accounts::kept_of(facts, id)
                    .map(|kept| kept.accounts.into_keys().collect())
                    .unwrap_or_default(),
            })
        }
        McpServerKind::Program { command, arguments } => ServerKind::Program(ProgramServer {
            command,
            arguments,
            environment,
        }),
    };
    Ok(McpServer { id, name, kind })
}

/// Whether a server in this state answers this node.
fn is_reached(state: &ServerState) -> bool {
    matches!(
        state,
        ServerState::Ready | ServerState::NeedsLogin | ServerState::NeedsPermissions { .. }
    )
}

pub(super) fn status(server: McpServerId, state: ServerState) -> ServerStatus {
    ServerStatus {
        server,
        app: None,
        shown_address: None,
        state,
        tools: Vec::new(),
        skipped: Vec::new(),
        offers_instructions: false,
        has_saved_instructions: false,
        is_client_refused: false,
        has_client_secret: false,
        signed_in_for: None,
        person: None,
        old_sign_in_remains: None,
        router: None,
        account: None,
        lost_mentions: None,
    }
}

fn unknown_server() -> CommandError {
    refusal(
        ErrorReason::InvalidRequest,
        "This MCP server is not among the settings",
    )
}

fn starting() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "The MCP servers are starting. Try again in a moment",
    )
}

/// A machine with Mycelium Runtime 0.5.0 does not know of other accounts, but it does ask
/// again for each call that an app asks about.
fn for_any_version(mut call: ToolCall) -> ToolCall {
    call.app_asks |= !call.other_accounts.is_empty();
    call
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::{command::SecretChange, settings::Role};
    use tempfile::TempDir;

    use super::*;

    pub const LONG_ENOUGH: std::time::Duration = std::time::Duration::from_secs(60);

    pub async fn open() -> (Network, TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let opened = Network::open(folder.path(), PathBuf::new(), false, "1.0.0");
        let (network, _arriving) = opened.await.unwrap();
        (network, folder)
    }

    /// The control plane node atlas, and orion with this role.
    pub async fn atlas_and_orion(role: Role) -> [(Network, TempDir); 2] {
        let (atlas, orion) = (open().await, open().await);
        atlas.0.create("atlas".to_owned()).await.unwrap();
        atlas_and_another(&atlas.0, &orion.0, "orion", role).await;
        [atlas, orion]
    }

    pub async fn atlas_and_another(atlas: &Network, other: &Network, name: &str, role: Role) {
        let mut invitation = atlas.invite().unwrap();
        let code = invitation.code().to_string();
        let joining = async { Ok(invitation.next().await.unwrap()) };
        let (found, joining) = tokio::try_join!(other.find(&code, None), joining).unwrap();
        let admitted = atlas.admit(joining, name.to_owned(), role);
        tokio::try_join!(admitted, other.join(found)).unwrap();
    }

    async fn allow_to_change_settings(atlas: &Network, other: &Network) {
        let machine = other.machine().unwrap();
        let id = SettingId::Machine(machine);
        let settings = atlas.settings().unwrap();
        let (_, value) = settings.iter().find(|(it, _)| *it == id).unwrap();
        let mut value: settings::Machine = value.read().unwrap();
        value.can_change_settings = true;
        let changes = vec![(id, Some(RawJson::of(&value).unwrap()))];
        atlas.change_settings(changes, Vec::new()).await.unwrap();
    }

    /// An MCP server without an address.
    pub async fn add_server(network: &Network) -> McpServerId {
        let server = McpServerId::generate();
        let setting = settings::McpServer {
            name: "notes".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
                mentions: false,
            },
        };
        let setting = RawJson::of(&setting).unwrap();
        let changes = vec![(SettingId::McpServer(server), Some(setting))];
        network.change_settings(changes, Vec::new()).await.unwrap();
        server
    }

    /// Two control plane nodes and an MCP server that has an address.
    pub async fn two_nodes() -> ([(Network, TempDir); 2], McpServerId) {
        let [atlas, orion] = atlas_and_orion(Role::ControlPlane).await;
        let server = add_server(&atlas.0).await;
        enter(&atlas.0, server, "https://one.example.com/mcp").await;
        ([atlas, orion], server)
    }

    /// Takes the place of `runtime_mcp`, and hears what this node tells it.
    pub fn stand_in(place: &Place) -> (mpsc::Sender<ToMcp>, mpsc::Receiver<ToMcp>) {
        let (to_mcp, heard) = mpsc::channel(MESSAGES_WAITING);
        place.tools.state().process = Some(to_mcp.clone());
        (to_mcp, heard)
    }

    async fn sign_in(place: &Place, server: McpServerId, login: &str) {
        let (_, _held) = lock(place, server).await;
        let saved = place.save_login(server, Secret::new(login), true);
        saved.await.unwrap();
    }

    async fn enter_token(network: &Network, server: McpServerId, token: Option<&str>) {
        let token = token.map(Secret::new);
        let change = SecretChange::McpToken { server, token };
        network.set_secret(change).await.unwrap();
    }

    /// What `runtime_mcp` gets for the one server.
    fn told(place: &Place) -> HttpServer {
        let mut servers = usable_servers(&place.facts().unwrap());
        match servers.pop().map(|server| server.kind) {
            Some(ServerKind::Http(http)) => http,
            other => panic!("{other:?} is not an HTTP server"),
        }
    }

    fn earlier(address: &str, login: &str) -> EarlierLogin {
        EarlierLogin {
            address: Secret::new(address),
            login: Secret::new(login),
        }
    }

    fn still_works() -> RemainingSignIn {
        RemainingSignIn {
            origin: "https://one.example.com".to_owned(),
            removed_at: None,
        }
    }

    /// What a person reads about a login that could not be ended.
    fn mark(place: &Place) -> Option<RemainingSignIn> {
        let mut servers = place.mcp_servers().unwrap();
        servers.pop().and_then(|server| server.old_sign_in_remains)
    }

    pub async fn enter(network: &Network, server: McpServerId, address: &str) {
        let secrets = McpSecrets {
            address: Some(Secret::new(address)),
            ..McpSecrets::default()
        };
        let secrets = Some(secrets);
        let change = SecretChange::McpServer { server, secrets };
        network.set_secret(change).await.unwrap();
    }

    /// Waits until this node knows the address too.
    async fn lock(place: &Place, server: McpServerId) -> (Option<Secret>, Box<dyn Any + Send>) {
        let locking = async {
            loop {
                let facts = place.facts().unwrap();
                if let Some(address) = entered(&facts, server).unwrap().and_then(|it| it.address)
                    && let Ok(locked) = place.lock_login(server, address).await
                {
                    return locked;
                }

                tokio::task::yield_now().await;
            }
        };
        timeout(LONG_ENOUGH, locking).await.unwrap()
    }

    async fn hear(heard: &mut mpsc::Receiver<ToMcp>) -> ToMcp {
        timeout(LONG_ENOUGH, heard.recv()).await.unwrap().unwrap()
    }

    async fn next_for_routers(
        heard: &mut mpsc::Receiver<ToMcp>,
        is_wanted: impl Fn(&ForRouters) -> bool,
    ) -> ForRouters {
        loop {
            if let ToMcp::ForRouters(told) = hear(heard).await
                && is_wanted(&told)
            {
                return told;
            }
        }
    }

    fn server_status(server: McpServerId, state: ServerState) -> FromMcp {
        FromMcp::ServerChanged(status(server, state))
    }

    #[test]
    fn an_older_machine_asks_again_for_each_call_that_acts_on_other_accounts() {
        let call = |other_accounts| ToolCall {
            tool: mcp::ToolId {
                server: McpServerId::generate(),
                tool: "move_message".to_owned(),
            },
            server_name: "Studio mail".to_owned(),
            title: None,
            description: None,
            arguments: RawJson::of(&json!({})).unwrap(),
            app_asks: false,
            other_accounts,
        };

        assert!(for_any_version(call(vec!["Sam mail".to_owned()])).app_asks);
        assert!(!for_any_version(call(Vec::new())).app_asks);
    }

    #[tokio::test]
    async fn routers_are_told_before_the_servers_and_again_after_each_change() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let (to_mcp, mut heard) = mpsc::channel(MESSAGES_WAITING);
        let telling = (place.clone(), to_mcp.clone());
        let telling = tokio::spawn(async move {
            let (place, to_mcp) = telling;
            let ledger = place.ledger.as_ref().unwrap();
            place.tell_servers(ledger, &to_mcp).await
        });

        let ToMcp::ForRouters(first) = hear(&mut heard).await else {
            panic!("the routers were not told first");
        };
        assert!(first.groups.is_empty() && first.mentions.is_empty());
        assert_eq!(first.machines, BTreeMap::from([(server, Vec::new())]));
        assert!(matches!(hear(&mut heard).await, ToMcp::Servers(_)));

        accounts::tests::set_router(&atlas.0, server, true).await;
        next_for_routers(&mut heard, |told| told.mentions.contains(&server)).await;

        let group = settings::Group {
            name: "Work".to_owned(),
            ..super::super::no_group(BTreeSet::new())
        };
        let id = SettingId::Group(Some(runtime_protocol::id::GroupId::generate()));
        let changes = vec![(id, Some(RawJson::of(&group).unwrap()))];
        atlas.0.change_settings(changes, Vec::new()).await.unwrap();
        let told = next_for_routers(&mut heard, |told| !told.groups.is_empty()).await;
        assert_eq!(told.groups.len(), 1);
        assert_eq!(told.groups[0].name, "Work");

        let mut answering = JoinSet::new();
        let ready = server_status(server, ServerState::Ready);
        place.hear_tool_message(ready, &to_mcp, &mut answering);
        let names = |told: &ForRouters| told.machines.get(&server).cloned();
        next_for_routers(&mut heard, |told| {
            names(told) == Some(vec!["atlas".to_owned()])
        })
        .await;

        let gone = server_status(server, ServerState::Connecting);
        place.hear_tool_message(gone, &to_mcp, &mut answering);
        next_for_routers(&mut heard, |told| names(told) == Some(Vec::new())).await;
        telling.abort();
    }

    #[tokio::test]
    async fn a_mention_that_comes_before_its_account_is_stored_once_the_account_is_known() {
        let (atlas, _folder) = open().await;
        atlas.create("atlas".to_owned()).await.unwrap();
        let router = accounts::tests::add_router(&atlas, true).await;
        let group = settings::Group {
            name: "Work".to_owned(),
            ..super::super::no_group(BTreeSet::new())
        };
        let group_id = runtime_protocol::id::GroupId::generate();
        let id = SettingId::Group(Some(group_id));
        let changes = vec![(id, Some(RawJson::of(&group).unwrap()))];
        atlas.change_settings(changes, Vec::new()).await.unwrap();
        let account = McpServerId::generate();
        let mention = crate::mentions::tests::mention(account, group_id, "beans?");
        let place = atlas.place().unwrap();
        let (to_mcp, mut heard) = mpsc::channel(MESSAGES_WAITING);
        let mut answering = JoinSet::new();
        assert!(place.store_mention(router, &mention).await.is_err());

        let mentioned = FromMcp::Mentioned {
            router,
            mention: Box::new(mention.clone()),
        };
        place.hear_tool_message(mentioned, &to_mcp, &mut answering);
        tokio::task::yield_now().await;
        accounts::tests::record(&atlas, router, &[account]).await;

        let ToMcp::MentionStored {
            mention: stored, ..
        } = hear(&mut heard).await
        else {
            panic!("the mention was not accepted");
        };
        assert_eq!(stored, mention.id);
    }

    /// Answers the request that the program of this node gets.
    async fn answer_request(place: &Place, heard: &mut mpsc::Receiver<ToMcp>) {
        let ToMcp::Request { id, request } = hear(heard).await else {
            panic!("expected a request");
        };
        assert!(matches!(request, mcp::Request::TryAgain { .. }));
        let waiting = place.tools.state().requests.remove(&id).unwrap();
        waiting.send(Ok(mcp::Reply::Done)).unwrap();
    }

    #[tokio::test]
    async fn trying_again_at_a_worker_reaches_both_control_plane_nodes_once() {
        let [atlas, orion] = atlas_and_orion(Role::ControlPlane).await;
        let willow = open().await;
        atlas_and_another(&atlas.0, &willow.0, "willow", Role::Worker).await;
        let server = add_server(&atlas.0).await;
        let places = [&atlas.0, &orion.0].map(|node| node.place().unwrap());
        let mut heard = places.each_ref().map(|place| stand_in(place).1);
        let request = mcp::Request::TryAgain { server };
        let ask = async || {
            loop {
                match willow.0.mcp(request.clone()).await {
                    Err(error) if error.reason == ErrorReason::Unavailable => {
                        tokio::task::yield_now().await;
                    }
                    answer => return answer,
                }
            }
        };

        let refused = timeout(LONG_ENOUGH, ask()).await.unwrap();

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
        assert!(heard.iter_mut().all(|heard| heard.try_recv().is_err()));
        allow_to_change_settings(&atlas.0, &willow.0).await;
        let [first, second] = &mut heard;
        let answering = async {
            tokio::join!(
                answer_request(&places[0], first),
                answer_request(&places[1], second)
            )
        };
        let asked = async {
            loop {
                if let Ok(reply) = ask().await {
                    return reply;
                }

                tokio::task::yield_now().await;
            }
        };
        let both = async { tokio::join!(asked, answering) };
        let (reply, _) = timeout(LONG_ENOUGH, both).await.unwrap();

        assert_eq!(reply, mcp::Reply::Done);
        assert!(heard.iter_mut().all(|heard| heard.try_recv().is_err()));
    }

    #[tokio::test]
    async fn a_worker_cannot_ask_a_control_plane_node_for_its_calls() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let [atlas, orion] = [&atlas.0, &orion.0].map(|node| node.place().unwrap());
        let request = mcp::Request::ListCalls(CallFilter {
            limit: 1,
            pages: Some(CallPages::Node {
                at: Timestamp(u64::MAX),
                id: u64::MAX,
            }),
            ..CallFilter::default()
        });

        let asking = async {
            loop {
                let node = atlas.mesh.machine();
                let answer: Option<Answer<mcp::Reply>> =
                    ask(&orion.mesh, node, MCP, &request).await;
                if let Some(answer) = answer {
                    return answer;
                }

                tokio::task::yield_now().await;
            }
        };
        let answer = timeout(LONG_ENOUGH, asking).await.unwrap();

        assert_eq!(answer.unwrap_err().reason, ErrorReason::NotAllowed);
    }

    #[tokio::test]
    async fn a_node_gets_the_login_that_the_other_one_saved_once_that_one_is_done() {
        let ([atlas, orion], server) = two_nodes().await;
        let [atlas, orion] = [&atlas.0, &orion.0].map(|node| node.place().unwrap());
        let (login, held) = lock(&atlas, server).await;
        assert_eq!(login, None);

        let waiting = lock(&orion, server);
        tokio::pin!(waiting);
        let saving = atlas.save_login(server, Secret::new("made-up-1"), false);
        tokio::select! {
            biased;
            _ = &mut waiting => panic!("both nodes had the lock"),
            saved = saving => saved.unwrap(),
        }
        drop(held);
        let (login, held) = waiting.await;

        assert_eq!(login, Some(Secret::new("made-up-1")));
        let saved = orion.save_login(server, Secret::new("made-up-2"), false);
        saved.await.unwrap();
        drop(held);
        let (login, _held) = lock(&atlas, server).await;
        assert_eq!(login, Some(Secret::new("made-up-2")));
    }

    #[tokio::test]
    async fn a_first_sign_in_is_not_saved_once_its_server_was_entered_again_or_removed() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let (_, held) = lock(&place, server).await;
        enter(&atlas.0, server, "https://one.example.com/mcp").await;
        let saved = place
            .save_login(server, Secret::new("made-up"), false)
            .await;
        saved.unwrap_err();
        drop(held);

        let (login, _held) = lock(&place, server).await;
        assert_eq!(login, None);
        let removed = vec![(SettingId::McpServer(server), None)];
        atlas.0.change_settings(removed, Vec::new()).await.unwrap();
        let saved = place
            .save_login(server, Secret::new("made-up"), false)
            .await;
        saved.unwrap_err();
        assert!(
            !place
                .facts()
                .unwrap()
                .secrets
                .contains_key(&login_name(server))
        );
    }

    #[tokio::test]
    async fn a_login_never_goes_to_an_address_that_was_entered_later() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let (_, held) = lock(&place, server).await;

        enter(&atlas.0, server, "https://two.example.com/mcp").await;
        let saved = place
            .save_login(server, Secret::new("made-up"), false)
            .await;
        saved.unwrap_err();
        drop(held);

        let (login, _held) = lock(&place, server).await;
        assert_eq!(login, None);
        let servers = usable_servers(&place.facts().unwrap());
        assert!(matches!(&servers[0].kind, ServerKind::Http(http) if http.login.is_none()));
    }

    #[tokio::test]
    async fn a_sign_in_that_began_at_an_earlier_address_does_not_go_on() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let before = Secret::new("https://one.example.com/mcp");
        let (_, held) = place.lock_login(server, before.clone()).await.unwrap();
        drop(held);
        enter(&atlas.0, server, "https://two.example.com/mcp").await;

        let refused = place.lock_login(server, before).await.map(drop);

        assert_eq!(refused.unwrap_err().reason, ErrorReason::Conflict);
    }

    #[tokio::test]
    async fn a_new_sign_in_keeps_the_old_login_until_it_is_forgotten() {
        let ([atlas, orion], server) = two_nodes().await;
        let [atlas_place, orion_place] = [&atlas.0, &orion.0].map(|node| node.place().unwrap());
        let _stand_ins = [&atlas_place, &orion_place].map(|place| stand_in(place));
        sign_in(&atlas_place, server, "made-up-1").await;
        sign_in(&atlas_place, server, "made-up-2").await;
        let old = earlier("https://one.example.com/mcp", "made-up-1");
        assert_eq!(
            told(&atlas_place).earlier_logins,
            std::slice::from_ref(&old)
        );

        let question = Question::LockLogin {
            server,
            address: old.address.clone(),
        };
        let (locked, held) = atlas_place.answer_tools(question).await;
        let newest = ToolAnswer::LoginLocked {
            login: Some(Secret::new("made-up-2")),
            earlier_logins: vec![old.clone()],
        };
        assert_eq!(locked, newest);
        drop(held);

        let remains = still_works();
        let question = Question::ForgetLogin {
            server,
            address: old.address,
            login: old.login,
            remains: Some(remains.clone()),
        };
        let (answer, _) = atlas_place.answer_tools(question).await;

        assert_eq!(answer, ToolAnswer::LoginSaved);
        assert!(told(&atlas_place).earlier_logins.is_empty());
        assert_eq!(told(&atlas_place).login, Some(Secret::new("made-up-2")));
        let both_have = async |wanted: Option<RemainingSignIn>| {
            let arrived = async {
                while mark(&atlas_place) != wanted || mark(&orion_place) != wanted {
                    tokio::task::yield_now().await;
                }
            };
            timeout(LONG_ENOUGH, arrived).await.unwrap();
        };
        both_have(Some(remains)).await;

        let close = mcp::Request::CloseSignInNotice { server };
        let closed = atlas_place.mcp(atlas_place.mesh.machine(), close).await;

        assert_eq!(closed, Ok(mcp::Reply::Done));
        both_have(None).await;
    }

    #[tokio::test]
    async fn a_changed_address_keeps_the_login_and_going_back_brings_it_back() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up").await;
        let old = earlier("https://one.example.com/mcp", "made-up");

        enter(&atlas.0, server, "https://two.example.com/mcp").await;
        assert_eq!(told(&place).login, None);
        assert_eq!(told(&place).earlier_logins, [old]);

        enter(&atlas.0, server, "https://one.example.com/mcp").await;
        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        assert!(told(&place).earlier_logins.is_empty());
    }

    #[tokio::test]
    async fn saving_the_same_address_again_without_a_token_keeps_the_login() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up").await;

        enter(&atlas.0, server, "https://one.example.com/mcp").await;

        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        assert!(told(&place).earlier_logins.is_empty());
    }

    #[tokio::test]
    async fn a_login_that_an_entered_token_replaced_comes_back_without_the_token() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up").await;
        let old = earlier("https://one.example.com/mcp", "made-up");

        enter_token(&atlas.0, server, Some("made-up-token")).await;
        assert_eq!(told(&place).login, None);
        assert_eq!(told(&place).token, Some(Secret::new("made-up-token")));
        assert_eq!(told(&place).earlier_logins, [old]);

        enter_token(&atlas.0, server, None).await;
        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        assert!(told(&place).earlier_logins.is_empty());
    }

    #[tokio::test]
    async fn a_login_that_is_kept_while_in_use_is_not_ended_and_is_forgotten_in_both_places() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up").await;
        let used = earlier("https://one.example.com/mcp", "made-up");
        let kept = place.change_earlier(server, |earlier| earlier.keep(used.clone()));
        kept.await.unwrap();
        assert!(told(&place).earlier_logins.is_empty());

        place.forget_login(server, used, None).await.unwrap();

        assert_eq!(told(&place).login, None);
        assert!(told(&place).earlier_logins.is_empty());
    }

    #[tokio::test]
    async fn a_login_that_came_back_into_use_while_it_could_not_be_ended_stays() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let _stand_in = stand_in(&place);
        sign_in(&place, server, "made-up").await;
        enter(&atlas.0, server, "https://two.example.com/mcp").await;
        let being_ended = told(&place).earlier_logins.remove(0);
        enter(&atlas.0, server, "https://one.example.com/mcp").await;

        let forgotten = place.forget_login(server, being_ended, Some(still_works()));
        forgotten.await.unwrap();

        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        assert_eq!(mark(&place), None);
    }

    #[tokio::test]
    async fn a_cancelled_sign_in_that_could_not_be_ended_is_only_marked() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let _stand_in = stand_in(&place);
        sign_in(&place, server, "made-up-1").await;
        sign_in(&place, server, "made-up-2").await;
        let cancelled = earlier("https://one.example.com/mcp", "made-up-3");

        let forgotten = place.forget_login(server, cancelled, Some(still_works()));
        forgotten.await.unwrap();

        let kept = earlier("https://one.example.com/mcp", "made-up-1");
        assert_eq!(told(&place).login, Some(Secret::new("made-up-2")));
        assert_eq!(told(&place).earlier_logins, [kept]);
        assert_eq!(mark(&place), Some(still_works()));
    }

    #[tokio::test]
    async fn a_token_that_cannot_be_saved_leaves_the_server_signed_in() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up").await;
        let secrets = McpSecrets {
            address: Some(Secret::new("https://one.example.com/mcp")),
            token: Some(Secret::new("made-up-token")),
            ..McpSecrets::default()
        };

        let refused = place.replace_secrets(server, Some("changed since"), Some(secrets));
        refused.await.unwrap_err();

        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        assert_eq!(told(&place).token, None);
        assert!(told(&place).earlier_logins.is_empty());
    }

    #[tokio::test]
    async fn a_sign_in_that_ends_after_its_server_was_removed_keeps_no_login() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        sign_in(&place, server, "made-up-1").await;
        let (_, _held) = lock(&place, server).await;
        let removed = vec![(SettingId::McpServer(server), None)];
        atlas.0.change_settings(removed, Vec::new()).await.unwrap();

        let saved = place.save_login(server, Secret::new("made-up-2"), true);
        saved.await.unwrap_err();
        let late = earlier("https://one.example.com/mcp", "made-up-1");
        let kept = place.change_earlier(server, |earlier| earlier.keep(late.clone()));
        kept.await.unwrap();

        let facts = place.facts().unwrap();
        let mut names = secret_names(server).into_iter();
        assert!(names.all(|name| !facts.secrets.contains_key(&name)));
    }

    #[tokio::test]
    async fn an_entered_token_is_not_sent_after_a_new_sign_in() {
        let ([atlas, _orion], server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        enter_token(&atlas.0, server, Some("made-up-token")).await;

        sign_in(&place, server, "made-up").await;

        assert_eq!(told(&place).token, None);
        assert_eq!(told(&place).login, Some(Secret::new("made-up")));
        let facts = place.facts().unwrap();
        assert_eq!(entered(&facts, server).unwrap().unwrap().token, None);
    }

    #[tokio::test]
    async fn no_login_is_lost_if_a_token_is_entered_while_a_sign_in_is_saved() {
        let cases = [(false, false), (false, true), (true, false), (true, true)];
        for (is_entered_elsewhere, had_token) in cases {
            let ([atlas, orion], server) = two_nodes().await;
            let [here, there] = [&atlas.0, &orion.0].map(|node| node.place().unwrap());
            sign_in(&here, server, "made-up-1").await;
            sign_in(&here, server, "made-up-2").await;
            if had_token {
                enter_token(&atlas.0, server, Some("made-up-old-token")).await;
            }

            let login_at = |place: &Place| {
                let facts = place.facts().unwrap();
                facts.secrets.get(&login_name(server)).cloned()
            };
            let arrived = async {
                while login_at(&there) != login_at(&here) {
                    tokio::task::yield_now().await;
                }
            };
            timeout(LONG_ENOUGH, arrived).await.unwrap();
            let (network, place) = if is_entered_elsewhere {
                (&orion.0, &there)
            } else {
                (&atlas.0, &here)
            };
            let (_, _held) = lock(&here, server).await;

            let token = Some(Secret::new("made-up-token"));
            let change = SecretChange::McpToken {
                server,
                token: token.clone(),
            };
            let (saved, entered) = tokio::join!(
                here.save_login(server, Secret::new("made-up-3"), true),
                network.set_secret(change),
            );

            let now = told(place);
            if entered.is_ok() {
                assert_eq!((now.token, &now.login), (token, &None));
            } else {
                let login = Some(Secret::new("made-up-3"));
                assert_eq!((now.token, &now.login), (None, &login));
            }

            let kept = now.earlier_logins.iter().map(|kept| &kept.login);
            let known: BTreeSet<_> = kept.chain(&now.login).map(Secret::expose).collect();
            let mut wanted = BTreeSet::from(["made-up-1", "made-up-2"]);
            if saved.is_ok() {
                wanted.insert("made-up-3");
            }

            assert_eq!(known, wanted);
        }
    }

    #[tokio::test]
    async fn an_http_server_gets_the_networks_id_and_public_key_but_not_the_private_one() {
        let ([atlas, _orion], _server) = two_nodes().await;
        let place = atlas.0.place().unwrap();
        let facts = place.facts().unwrap();
        let mut servers = usable_servers(&facts);

        place.sign_calls(&facts, &mut servers);

        let signing = place.signing().unwrap();
        let private: serde_json::Value = serde_json::from_str(signing.key.expose()).unwrap();
        let ServerKind::Http(http) = &servers[0].kind else {
            panic!("not an HTTP server");
        };
        let network = http.network.as_ref().unwrap();
        assert_eq!(network.network, signing.network);
        assert!(!network.public_key.is_empty());
        assert_eq!(http.signing, None);
        let sent = serde_json::to_string(&servers).unwrap();
        assert!(!sent.contains(private["d"].as_str().unwrap()));
    }

    #[test]
    fn a_request_that_is_too_long_gets_an_answer_and_a_notification_gets_none() {
        let request = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{}}"#;
        let request = RawJson::parse(request.to_owned()).unwrap();
        let answer = refused_request(&request, "too long").unwrap();
        let answer: serde_json::Value = answer.read().unwrap();
        assert_eq!(answer["id"], 7);
        assert_eq!(answer["error"]["message"], "too long");

        let told = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let told = RawJson::parse(told.to_owned()).unwrap();
        assert!(refused_request(&told, "too long").is_none());
    }
}

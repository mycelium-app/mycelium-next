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
use runtime_ledger::{Facts, Ledger};
use runtime_protocol::{
    app::{ChannelId, OpenedBy},
    command::{CommandError, ErrorReason},
    id::{AppId, ChatId, MachineId, McpServerId, Tag, Term, Timestamp},
    mcp::{
        self, Answer as ToolAnswer, AppServer, CallFilter, CallPages, CallPosition, ChatOpened,
        CheckedTool, ConnectionId, FromMcp, HttpServer, InternalApp, MOST_CALLS_AT_ONCE,
        McpSecrets, McpServer, MissingCalls, MissingReason, PersonAnswer, ProgramServer, Question,
        RecordedCall, RegisteredClient, Secret, ServerKind, ServerState, ServerStatus, ToMcp,
        ToolCall,
    },
    raw::RawJson,
    settings::{self, McpServerKind, Rule, SettingId},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    runtime::Handle,
    sync::{OwnedMutexGuard, mpsc, oneshot},
    task::{AbortHandle, JoinSet},
    time::{Duration, sleep, timeout},
};

use uuid::Uuid;

use super::{
    ASK_AGAIN, Answer, ChannelEnd, Network, Place, Priority, Stream, TAKE_REQUEST_WITHIN, ToOther,
    ask,
    instructions::{named_groups, proven_name},
    internal, is_worth_asking_another, not_allowed, not_changed, out_of_contact, owned_chat,
    read_message, rules, write_message,
};
use crate::refusal::refusal;

pub(super) const TOOLS: &str = "tools";
pub(super) const LOCK_LOGIN: &str = "lock_login";
pub(super) const LIST_MCP_SERVERS: &str = "list_mcp_servers";
pub(super) const MCP: &str = "mcp";
const MESSAGES_WAITING: usize = 256;
const LOCAL_BUFFER: usize = 64 * 1024;
/// `runtime_mcp` takes up to ten seconds for programs that do not want to stop.
const TOOLS_STOP_WITHIN: Duration = Duration::from_secs(15);
const NODE_LISTS_CALLS_WITHIN: Duration = Duration::from_secs(3);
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

    pub async fn mcp(&self, request: mcp::Request) -> Answer<mcp::Reply> {
        if is_for_one_node(&request) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "Only a control plane node can ask for the calls of one node",
            ));
        }

        let place = self.place()?;
        match place.mcp(place.mesh.machine(), request.clone()).await {
            Err(error) if is_worth_asking_another(&error) => match &request {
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
        if place.ledger.is_some() {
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
    /// What was entered for each server when a person disconnected Runtime there.
    disconnected: HashMap<McpServerId, McpSecrets>,
    /// The logins that the program may change now.
    locked: HashMap<McpServerId, LockedLogin>,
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
    SignedIn { address: Secret, login: Secret },
    /// A new ID each time, so that a sign-in from before cannot take its place.
    SignedOut(Uuid),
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
        if self.program.is_none() {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The program runtime_mcp is missing on the control plane. Install Mycelium Runtime there again",
            ));
        }

        self.state().process.clone().ok_or_else(starting)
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
        if let Some(process) = running.0.take() {
            wait_for_end(process).await;
        }

        ended
    }

    /// Tells the program of each change to the servers, or to what groups may use.
    async fn tell_servers(&self, ledger: &Ledger, to_process: &mpsc::Sender<ToMcp>) -> Result<()> {
        let mut changes = ledger.changes();
        let mut installed = self.servers.installed();
        let mut told = None;
        let mut told_settings = None;
        let mut told_groups = None;
        loop {
            let facts = ledger.facts()?;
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
            }
        }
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

    fn hear_tool_message(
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
                let secrets = facts.and_then(|facts| entered(&facts, server).ok().flatten());
                if let Some(secrets) = secrets.filter(|it| it.address.as_ref() == Some(&address)) {
                    state.disconnected.insert(server, secrets);
                }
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
            FromMcp::ServerChanged(status) => {
                state.servers.insert(status.server, status);
                drop(state);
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
                Ok((login, held)) => return (ToolAnswer::LoginLocked { login }, Some(held)),
                Err(error) => Err(error),
            },
            Question::SaveLogin { server, login } => {
                let saved = self.save_login(server, login).await;
                saved.map(|()| ToolAnswer::LoginSaved)
            }
            Question::AskPerson { .. } => Ok(ToolAnswer::Person(PersonAnswer::NobodyToAsk)),
        };
        let answer = answer.unwrap_or_else(|error| ToolAnswer::Failed(error.message));
        (answer, None)
    }

    fn check_tools(&self, connection: ConnectionId, tools: &[CheckedTool]) -> Answer<Vec<Rule>> {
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
            .map(|CheckedTool { tool, kind }| access.tool(tool.server, &tool.tool, *kind, false))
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
        let (saved, held): (Option<String>, Box<dyn Any + Send>) = if leader == *self.mesh.machine()
        {
            let held = self.tools.lock(server).await;
            let saved = self.facts()?.secrets.get(&login_name(server)).cloned();
            (saved, Box::new(held))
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
            (saved?, Box::new(stream))
        };
        let facts = self.facts()?;
        let entered = entered(&facts, server)?.and_then(|secrets| secrets.address);
        if entered.as_ref() != Some(&address) {
            return Err(refusal(
                ErrorReason::Conflict,
                "The server's address was changed. Sign in again",
            ));
        }

        let login = login_for(Some(&address), saved.as_deref());
        let locked = LockedLogin {
            address: Some(address),
            saved,
        };
        self.tools.state().locked.insert(server, locked);
        Ok((login, held))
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
    /// meanwhile stays as it is.
    async fn save_login(&self, server: McpServerId, login: Secret) -> Answer<()> {
        let locked = self.tools.state().locked.get(&server).cloned();
        let LockedLogin { address, saved } = locked.unwrap_or_default();
        let (Some(address), Some(saved)) = (address, saved) else {
            return Err(internal("The login was not locked"));
        };
        let next = SavedLogin::SignedIn {
            address: address.clone(),
            login,
        };
        let next = super::json(&next)?.as_str().to_owned();
        let name = login_name(server);
        let set = self.ledger()?.set_secret(&name, Some(&saved), Some(&next));
        set.await.map_err(not_changed)?;
        let locked = LockedLogin {
            address: Some(address),
            saved: Some(next),
        };
        self.tools.state().locked.insert(server, locked);
        Ok(())
    }

    pub(super) fn mcp_servers(&self) -> Answer<Vec<ServerStatus>> {
        let facts = self.facts()?;
        self.tools.process()?;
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
            .map(|id| {
                let secrets = entered(&facts, id).ok().flatten();
                let mut status = match server(&facts, id) {
                    Ok(_) => {
                        let known = state.servers.get(&id).cloned();
                        known.unwrap_or_else(|| status(id, ServerState::Connecting))
                    }
                    Err(error) => status(id, ServerState::Invalid(error.message)),
                };
                if secrets.is_some() && state.disconnected.get(&id) == secrets.as_ref() {
                    status.state = ServerState::NeedsLogin;
                }

                let saved = facts.settings.get(&SettingId::Instructions(id));
                let saved = saved.and_then(|saved| saved.read::<mcp::Instructions>().ok());
                status.has_saved_instructions = saved.is_some_and(|saved| {
                    let mut texts = saved.groups.values().chain([&saved.for_all]);
                    texts.any(|text| !text.trim().is_empty())
                });
                status.has_client_secret = secrets.is_some_and(|it| it.client_secret.is_some());
                status
            })
            .chain(apps)
            .collect())
    }

    /// Signs in to a server or lists its calls for `caller`, the machine that asks.
    pub(super) async fn mcp(
        &self,
        caller: &MachineId,
        request: mcp::Request,
    ) -> Answer<mcp::Reply> {
        if !(is_for_one_node(&request) && self.control_plane().contains(caller)) {
            rules(&self.facts()?.settings)
                .may_change_settings(caller)
                .map_err(not_allowed)?;
        }

        if let mcp::Request::ListCalls(filter) = &request
            && let Some(CallPages::Network(before)) = &filter.pages
        {
            let calls = self.calls_of_network(filter, before.as_ref()).await;
            return Ok(calls);
        }

        self.ask_tools(request).await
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
            let request = mcp::Request::ListCalls(CallFilter {
                pages: Some(CallPages::Node { at, id }),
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

    /// Sets what a person entered for a server, and signs it out. It does so again
    /// afterwards, for a sign-in that began in between with what was there before.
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

        let secrets = secrets.map(|secrets| super::json(&secrets)).transpose()?;
        let ledger = self.ledger()?;
        let set = async |name: String, next: Option<&RawJson>| {
            let set = ledger.set_secret(&name, None, next.map(RawJson::as_str));
            set.await.map_err(not_changed)
        };
        let signed_out = || super::json(&SavedLogin::SignedOut(Uuid::now_v7()));
        set(login_name(server), Some(&signed_out()?)).await?;
        set(secrets_name(server), secrets.as_ref()).await?;
        let signed_out = secrets.is_some().then(signed_out).transpose()?;
        set(login_name(server), signed_out.as_ref()).await
    }

    /// Keeps everything else that was entered for the server, and its login.
    pub(super) async fn change_mcp_secrets(
        &self,
        server: McpServerId,
        change: impl FnOnce(&mut McpSecrets),
    ) -> Answer<()> {
        let facts = self.facts()?;
        if !facts.settings.contains_key(&SettingId::McpServer(server)) {
            return Err(unknown_server());
        }

        let mut secrets = entered(&facts, server)?.unwrap_or_default();
        change(&mut secrets);
        let (name, next) = (secrets_name(server), super::json(&secrets)?);
        let before = facts.secrets.get(&name).map(String::as_str);
        let set = self
            .ledger()?
            .set_secret(&name, before, Some(next.as_str()));
        set.await.map_err(not_changed)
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

    fn connect_chat(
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

pub(super) fn secret_names(server: McpServerId) -> [String; 3] {
    [
        secrets_name(server),
        login_name(server),
        proven_name(server),
    ]
}

fn secrets_name(server: McpServerId) -> String {
    format!("mcp/{server}")
}

fn login_name(server: McpServerId) -> String {
    format!("mcp/{server}/login")
}

pub(super) fn entered(facts: &Facts, server: McpServerId) -> Answer<Option<McpSecrets>> {
    let entered = facts.secrets.get(&secrets_name(server));
    let entered = entered
        .map(|entered| serde_json::from_str(entered))
        .transpose();
    entered.map_err(|_| internal("What was entered for this server cannot be read. Enter it again"))
}

fn login_for(address: Option<&Secret>, saved: Option<&str>) -> Option<Secret> {
    match serde_json::from_str(saved?).ok()? {
        SavedLogin::SignedIn { address: of, login } if Some(&of) == address => Some(login),
        _ => None,
    }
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
        } => {
            let address = address.ok_or_else(|| {
                refusal(
                    ErrorReason::Unavailable,
                    "This server has no address. Enter it in the server's settings",
                )
            })?;
            let saved = facts.secrets.get(&login_name(id));
            ServerKind::Http(HttpServer {
                login: login_for(Some(&address), saved.map(String::as_str)),
                address,
                allow_private_addresses,
                headers,
                token,
                client: client_id.map(|client_id| RegisteredClient {
                    client_id,
                    client_secret,
                }),
                signing: None,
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

fn status(server: McpServerId, state: ServerState) -> ServerStatus {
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

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::{command::SecretChange, settings::Role};
    use tempfile::TempDir;

    use super::*;

    pub const LONG_ENOUGH: std::time::Duration = std::time::Duration::from_secs(60);

    pub async fn open() -> (Network, TempDir) {
        let folder = tempfile::tempdir().unwrap();
        let opened = Network::open(folder.path(), PathBuf::new(), false);
        let (network, _arriving) = opened.await.unwrap();
        (network, folder)
    }

    /// The control plane node atlas, and orion with this role.
    pub async fn atlas_and_orion(role: Role) -> [(Network, TempDir); 2] {
        let (atlas, orion) = (open().await, open().await);
        atlas.0.create("atlas".to_owned()).await.unwrap();
        let mut invitation = atlas.0.invite().unwrap();
        let code = invitation.code().to_string();
        let joining = async { Ok(invitation.next().await.unwrap()) };
        let (found, joining) = tokio::try_join!(orion.0.find(&code, None), joining).unwrap();
        let admitted = atlas.0.admit(joining, "orion".to_owned(), role);
        tokio::try_join!(admitted, orion.0.join(found)).unwrap();
        [atlas, orion]
    }

    /// Two control plane nodes and an MCP server that has an address.
    pub async fn two_nodes() -> ([(Network, TempDir); 2], McpServerId) {
        let [atlas, orion] = atlas_and_orion(Role::ControlPlane).await;
        let server = McpServerId::generate();
        let setting = settings::McpServer {
            name: "notes".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
            },
        };
        let setting = RawJson::of(&setting).unwrap();
        let changes = vec![(SettingId::McpServer(server), Some(setting))];
        atlas.0.change_settings(changes, Vec::new()).await.unwrap();
        enter(&atlas.0, server, "https://one.example.com/mcp").await;
        ([atlas, orion], server)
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
        let saving = atlas.save_login(server, Secret::new("made-up-1"));
        tokio::select! {
            biased;
            _ = &mut waiting => panic!("both nodes had the lock"),
            saved = saving => saved.unwrap(),
        }
        drop(held);
        let (login, held) = waiting.await;

        assert_eq!(login, Some(Secret::new("made-up-1")));
        let saved = orion.save_login(server, Secret::new("made-up-2"));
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
        let saved = place.save_login(server, Secret::new("made-up")).await;
        saved.unwrap_err();
        drop(held);

        let (login, _held) = lock(&place, server).await;
        assert_eq!(login, None);
        let removed = vec![(SettingId::McpServer(server), None)];
        atlas.0.change_settings(removed, Vec::new()).await.unwrap();
        let saved = place.save_login(server, Secret::new("made-up")).await;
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
        let saved = place.save_login(server, Secret::new("made-up")).await;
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

#![allow(dead_code)]

pub mod app;
pub mod router;
pub mod sign_in;
pub mod web;

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::Path,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use app::PretendApp;
use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, McpServerId},
    mcp::{
        Answer, CallFilter, ChatOpened, ConnectionId, EarlierLogin, FromMcp, HttpServer, McpServer,
        PersonAnswer, ProgramServer, Question, RecordedCall, RemainingSignIn, Reply, Request,
        Secret, ServerKind, ServerState, ServerStatus, ToMcp, ToolCall, ToolId,
    },
    raw::RawJson,
    settings::Rule,
    signed_call::{self, Call, Checked, PrivateKey},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    time::timeout,
};

/// The network that signs calls in tests.
pub const NETWORK: &str = "atlas";
const PATIENCE: Duration = Duration::from_secs(30);

/// Plays `runtime_server`: starts the program, answers its questions about
/// rules and logins, and keeps everything else for the test to look at.
pub struct Runtime {
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    pub unread: VecDeque<FromMcp>,
    next_request: u64,
    pub rules: BTreeMap<String, Rule>,
    pub ledger: Ledger,
    pub app: PretendApp,
    pub chat: ChatOpened,
    /// Each tool that a rule was asked for.
    pub checked: Vec<String>,
    /// Every line the program wrote.
    pub written: Vec<String>,
}

/// The part of the ledger that holds one server's login.
#[derive(Default)]
pub struct Ledger {
    /// Set once a person entered another address than the server started with.
    pub new_address: Option<Secret>,
    pub login: Option<Secret>,
    pub refuses_saving: bool,
    pub refuses_forgetting: bool,
    /// Set to save each change and still answer that it failed.
    pub loses_save_answers: bool,
    /// Set so that nobody gets the lock any more once a save was refused.
    pub stops_locking: bool,
    /// The question that got the lock.
    pub locked_by: Option<u64>,
    pub times_locked: u32,
    pub earlier_logins: Vec<EarlierLogin>,
    /// Set to send the list of servers again after each change, as `runtime_server`
    /// does. Holds the only server.
    pub publishes: Option<McpServer>,
    /// Set to send that list before the answer to a change, not after it.
    pub publishes_first: bool,
    /// `is_new_sign_in` of each login that was saved.
    pub saves: Vec<bool>,
    /// Questions for the lock that wait for it, when the list is published: a server
    /// that was replaced can still hold it.
    waiting_for_lock: VecDeque<u64>,
}

impl Runtime {
    pub async fn start(audit: &Path, servers: Vec<McpServer>) -> Self {
        Self::start_with(audit, servers, &[]).await
    }

    pub async fn start_with(
        audit: &Path,
        servers: Vec<McpServer>,
        variables: &[(&str, &Path)],
    ) -> Self {
        Self::start_program(audit, servers, variables, &[]).await
    }

    pub async fn start_program(
        audit: &Path,
        servers: Vec<McpServer>,
        variables: &[(&str, &Path)],
        arguments: &[&str],
    ) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_runtime_mcp"))
            .arg("serve")
            .arg("--audit")
            .arg(audit)
            .args(arguments)
            .env("RUNTIME_OWN_VARIABLE", "private")
            .envs(variables.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut runtime = Self {
            input: process.stdin.take().unwrap(),
            output: BufReader::new(process.stdout.take().unwrap()).lines(),
            process,
            unread: VecDeque::new(),
            next_request: 1,
            rules: BTreeMap::new(),
            ledger: Ledger::default(),
            app: PretendApp::default(),
            chat: ChatOpened {
                connection: ConnectionId(1),
                chat: ChatId::generate(),
                agent: "Sam".to_owned(),
                group: Some(GroupId::generate()),
                worker: MachineId::new("willow"),
                answer_within_ms: 60_000,
                tags: None,
            },
            checked: Vec::new(),
            written: Vec::new(),
        };
        runtime.send(ToMcp::Servers(servers)).await;
        runtime
    }

    pub async fn open_chat(&mut self) {
        let chat = self.chat.clone();
        self.send(ToMcp::ChatOpened(chat)).await;
    }

    pub async fn send(&mut self, message: ToMcp) {
        let mut line = serde_json::to_string(&message).unwrap();
        line.push('\n');
        self.input.write_all(line.as_bytes()).await.unwrap();
    }

    /// The first message that `pick` accepts, also among those that came earlier.
    pub async fn wait_for<T>(&mut self, pick: impl Fn(&FromMcp) -> Option<T>) -> T {
        let waiting = async {
            loop {
                let found = self.unread.iter().enumerate();
                let found = found
                    .filter_map(|(at, message)| Some((at, pick(message)?)))
                    .next();
                if let Some((at, value)) = found {
                    self.unread.remove(at);
                    return value;
                }

                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("it still runs");
                let message = serde_json::from_str(&line).unwrap();
                self.written.push(line);
                self.take_in(message).await;
            }
        };
        let waited = timeout(PATIENCE, waiting).await;
        waited.unwrap_or_else(|_| panic!("it never came. Unread: {:#?}", self.unread))
    }

    /// What `other` gives, while the questions of the program are answered.
    pub async fn answer_until<T>(&mut self, other: impl Future<Output = T>) -> T {
        tokio::select! {
            value = other => value,
            () = self.wait_for(|_| None) => unreachable!("nothing is picked"),
        }
    }

    /// Leaves out what the program wrote so far when waiting for a message.
    pub async fn forget_earlier(&mut self) {
        self.all_calls().await;
        self.unread.clear();
    }

    async fn take_in(&mut self, message: FromMcp) {
        if let Some(answer) = self.app.take_in(&message) {
            self.send(answer).await;
            return;
        }

        let (id, answer) = match message {
            FromMcp::Ask {
                id,
                question: Question::CheckTools { tools, .. },
            } => {
                self.checked
                    .extend(tools.iter().map(|tool| tool.tool.tool.clone()));
                let rule = |tool: &ToolId| {
                    let of_owner = format!("{}/{}", tool.server, tool.tool);
                    let rule = self.rules.get(&of_owner);
                    let rule = rule.or_else(|| self.rules.get(&tool.tool));
                    rule.copied().unwrap_or(Rule::Deny)
                };
                let rules = tools.iter().map(|tool| rule(&tool.tool)).collect();
                (id, Answer::Rules(rules))
            }
            FromMcp::Ask {
                id,
                question: Question::LockLogin { address, .. },
            } if self
                .ledger
                .new_address
                .as_ref()
                .is_some_and(|entered| *entered != address) =>
            {
                (id, Answer::Failed("the address was changed".to_owned()))
            }
            FromMcp::Ask {
                id,
                question: Question::LockLogin { .. },
            } => {
                if self.ledger.locked_by.is_some() && self.ledger.publishes.is_some() {
                    self.ledger.waiting_for_lock.push_back(id);
                    return;
                }

                assert_eq!(self.ledger.locked_by, None, "it asks once at a time");
                self.give_lock(id).await;
                return;
            }
            FromMcp::Ask {
                id,
                question: ref question @ (Question::SaveLogin { .. } | Question::ForgetLogin { .. }),
            } => {
                let is_save = matches!(question, Question::SaveLogin { .. });
                let is_refused = if is_save {
                    self.ledger.refuses_saving
                } else {
                    self.ledger.refuses_forgetting
                };
                if is_refused {
                    if self.ledger.stops_locking {
                        let elsewhere = Secret::new("https://two.example.com/mcp");
                        self.ledger.new_address = Some(elsewhere);
                    }

                    (id, Answer::Failed("no quorum".to_owned()))
                } else if self.ledger.loses_save_answers {
                    self.change_ledger(question);
                    self.publish().await;
                    (id, Answer::Failed("no answer".to_owned()))
                } else {
                    self.change_ledger(question);
                    if self.ledger.publishes_first {
                        self.publish().await;
                    }

                    let answer = Answer::LoginSaved;
                    self.send(ToMcp::Answer { id, answer }).await;
                    if !self.ledger.publishes_first {
                        self.publish().await;
                    }

                    self.unread.push_back(message);
                    return;
                }
            }
            FromMcp::Withdraw { id } if self.ledger.locked_by == Some(id) => {
                self.give_up_lock().await;
                return;
            }
            FromMcp::Withdraw { id } if self.ledger.waiting_for_lock.contains(&id) => {
                self.ledger
                    .waiting_for_lock
                    .retain(|waiting| *waiting != id);
                return;
            }
            other => {
                self.unread.push_back(other);
                return;
            }
        };
        self.send(ToMcp::Answer { id, answer }).await;
    }

    /// Keeps the lock from the program until [`Runtime::give_up_lock`].
    pub async fn hold_lock(&mut self) {
        let giving_up = async {
            while self.ledger.locked_by.is_some() {
                self.all_calls().await;
            }
        };
        timeout(PATIENCE, giving_up).await.unwrap();
        self.ledger.locked_by = Some(u64::MAX);
    }

    /// Waits until the program has asked for the lock that is held.
    pub async fn lock_is_asked_for(&mut self) {
        let asking = async {
            while self.ledger.waiting_for_lock.is_empty() {
                self.all_calls().await;
            }
        };
        timeout(PATIENCE, asking).await.unwrap();
    }

    pub async fn give_up_lock(&mut self) {
        self.ledger.locked_by = None;
        if let Some(next) = self.ledger.waiting_for_lock.pop_front() {
            self.give_lock(next).await;
        }
    }

    async fn give_lock(&mut self, id: u64) {
        self.ledger.locked_by = Some(id);
        self.ledger.times_locked += 1;
        let answer = Answer::LoginLocked {
            login: self.ledger.login.clone(),
            earlier_logins: self.ledger.earlier_logins.clone(),
        };
        self.send(ToMcp::Answer { id, answer }).await;
    }

    fn change_ledger(&mut self, question: &Question) {
        let ledger = &mut self.ledger;
        match question {
            Question::SaveLogin {
                login,
                is_new_sign_in,
                ..
            } => {
                ledger.saves.push(*is_new_sign_in);
                let address = ledger.publishes.as_mut().map(|server| {
                    let settings = http_settings(server);
                    if *is_new_sign_in {
                        settings.token = None;
                    }

                    settings.address.clone()
                });
                let replaced = ledger.login.replace(login.clone());
                if let (true, Some(address), Some(login)) = (*is_new_sign_in, address, replaced) {
                    ledger.earlier_logins.push(EarlierLogin { address, login });
                }
            }
            Question::ForgetLogin { login, remains, .. } => {
                ledger
                    .earlier_logins
                    .retain(|earlier| earlier.login != *login);
                if remains.is_none() {
                    ledger.login.take_if(|current| current == login);
                }
            }
            _ => {}
        }
    }

    pub async fn publish(&mut self) {
        let Some(mut server) = self.ledger.publishes.clone() else {
            return;
        };
        let settings = http_settings(&mut server);
        settings.login = self.ledger.login.clone();
        settings.earlier_logins = self.ledger.earlier_logins.clone();
        self.send(ToMcp::Servers(vec![server])).await;
    }

    /// The statuses of `server` among the lines from `from` on.
    pub fn told_since(&self, from: usize, server: &str) -> Vec<ServerStatus> {
        let messages = self.written[from..].iter();
        let messages = messages.map(|line| serde_json::from_str(line).unwrap());
        messages
            .filter_map(|message| match message {
                FromMcp::ServerChanged(status) if status.server == server_id(server) => {
                    Some(status)
                }
                _ => None,
            })
            .collect()
    }

    /// The next sign-in that the program asks to forget, and what remains of it.
    pub async fn forgets(&mut self) -> (Secret, Option<RemainingSignIn>) {
        self.wait_for(|message| match message {
            FromMcp::Ask {
                question: Question::ForgetLogin { login, remains, .. },
                ..
            } => Some((login.clone(), remains.clone())),
            _ => None,
        })
        .await
    }

    /// Waits until a login that holds `text` was saved.
    pub async fn saved_with(&mut self, text: &str) {
        self.wait_for(|message| match message {
            FromMcp::Ask {
                question: Question::SaveLogin { login, .. },
                ..
            } => login.expose().contains(text).then_some(()),
            _ => None,
        })
        .await
    }

    pub async fn status(
        &mut self,
        server: &str,
        pick: impl Fn(&ServerState) -> bool,
    ) -> ServerStatus {
        self.status_where(server, |status| pick(&status.state))
            .await
    }

    pub async fn status_where(
        &mut self,
        server: &str,
        pick: impl Fn(&ServerStatus) -> bool,
    ) -> ServerStatus {
        self.wait_for(|message| match message {
            FromMcp::ServerChanged(status)
                if status.server == server_id(server) && pick(status) =>
            {
                Some(status.clone())
            }
            _ => None,
        })
        .await
    }

    pub async fn ready(&mut self, server: &str) -> ServerStatus {
        self.status(server, |state| *state == ServerState::Ready)
            .await
    }

    pub async fn agent_sends(&mut self, message: Value) {
        let connection = self.chat.connection;
        let message = RawJson::of(&message).unwrap();
        self.send(ToMcp::FromAgent {
            connection,
            message,
        })
        .await;
    }

    pub async fn agent_gets(&mut self, pick: impl Fn(&Value) -> bool) -> Value {
        self.wait_for(|message| match message {
            FromMcp::ToAgent { message, .. } => {
                let message: Value = message.read().unwrap();
                pick(&message).then_some(message)
            }
            _ => None,
        })
        .await
    }

    pub async fn response(&mut self, id: u64) -> Value {
        self.agent_gets(|message| message["id"] == id).await
    }

    pub async fn list_tools(&mut self) -> Vec<String> {
        let id = self.next_id();
        self.agent_sends(json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" }))
            .await;
        let response = self.response(id).await;
        let tools = response["result"]["tools"].as_array().unwrap().iter();
        tools
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Sends a call without waiting for its result, and returns its ID.
    pub async fn begin_call(&mut self, tool: &str) -> u64 {
        self.begin_call_with(tool, json!({ "path": "notes.md" }))
            .await
    }

    pub async fn begin_call_with(&mut self, tool: &str, arguments: Value) -> u64 {
        let id = self.next_id();
        self.agent_sends(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments,
                "_meta": { "progressToken": id },
            },
        }))
        .await;
        id
    }

    /// The text the agent gets, and whether it is an error.
    pub async fn finish_call(&mut self, id: u64) -> (String, bool) {
        let response = self.response(id).await;
        let result = &response["result"];
        let text = result["content"][0]["text"].as_str();
        let text = text.unwrap_or_else(|| panic!("no text in {response}"));
        (text.to_owned(), result["isError"] == true)
    }

    pub async fn call(&mut self, tool: &str) -> (String, bool) {
        let id = self.begin_call(tool).await;
        self.finish_call(id).await
    }

    pub async fn call_until_it_works(&mut self, tool: &str) {
        let trying = async { while self.call(tool).await.1 {} };
        timeout(PATIENCE, trying).await.unwrap();
    }

    pub async fn asked_person(&mut self) -> (u64, ToolCall) {
        self.wait_for(|message| match message {
            FromMcp::Ask {
                id,
                question: Question::AskPerson { call, .. },
            } => Some((*id, call.clone())),
            _ => None,
        })
        .await
    }

    pub async fn answer_person(&mut self, id: u64, answer: PersonAnswer) {
        let answer = Answer::Person(answer);
        self.send(ToMcp::Answer { id, answer }).await;
    }

    pub async fn request(&mut self, request: Request) -> Result<Reply, String> {
        let id = self.begin_request(request).await;
        self.reply(id).await
    }

    /// Sends a request without waiting for its reply, and returns its ID.
    pub async fn begin_request(&mut self, request: Request) -> u64 {
        let id = self.next_id();
        self.send(ToMcp::Request { id, request }).await;
        id
    }

    pub async fn reply(&mut self, id: u64) -> Result<Reply, String> {
        self.wait_for(|message| match message {
            FromMcp::Reply { id: of, result } if *of == id => Some(result.clone()),
            _ => None,
        })
        .await
    }

    pub async fn calls(&mut self, filter: CallFilter) -> Vec<RecordedCall> {
        match self.request(Request::ListCalls(filter)).await {
            Ok(Reply::Calls(calls)) => calls,
            other => panic!("{other:?}"),
        }
    }

    pub async fn all_calls(&mut self) -> Vec<RecordedCall> {
        self.calls(CallFilter {
            limit: 100,
            ..CallFilter::default()
        })
        .await
    }

    /// Closes the program's input, as a server that stops does.
    pub async fn stop(self) {
        let Self {
            mut process, input, ..
        } = self;
        drop(input);
        let status = timeout(PATIENCE, process.wait()).await.unwrap().unwrap();
        assert!(status.success());
    }

    fn next_id(&mut self) -> u64 {
        self.next_request += 1;
        self.next_request
    }
}

pub fn signing_key() -> Secret {
    let vectors = include_str!("../../../runtime_protocol/tests/signed-call-vectors.json");
    let vectors: Value = serde_json::from_str(vectors).unwrap();
    Secret::new(vectors["privateKeyForTestsOnly"].to_string())
}

/// What the signature of a call says, if it is valid for exactly this call.
pub fn check_signature(params: &Value, audience: &str) -> Option<Checked> {
    let signature = params["_meta"][signed_call::KEY].as_str()?;
    let arguments = RawJson::of(&params["arguments"]).unwrap();
    let call = Call {
        network: NETWORK,
        audience,
        tool: params["name"].as_str()?,
        arguments: Some(&arguments),
    };
    let public = PrivateKey::from_jwk(&signing_key()).unwrap().public_jwk();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    signed_call::check(&call, &public, signature, now.as_secs())
}

/// The same ID for the same name.
pub fn server_id(name: &str) -> McpServerId {
    let digits: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
    let digits = format!("{digits:0<32}");
    digits[..32].parse().unwrap()
}

pub fn http_server(name: &str, address: &str) -> McpServer {
    McpServer {
        id: server_id(name),
        name: name.to_owned(),
        kind: ServerKind::Http(HttpServer {
            signing: None,
            address: Secret::new(address),
            allow_private_addresses: true,
            headers: BTreeMap::new(),
            token: None,
            client: None,
            login: None,
            network: None,
            earlier_logins: Vec::new(),
            accounts: BTreeSet::new(),
        }),
    }
}

pub fn http_settings(server: &mut McpServer) -> &mut HttpServer {
    match &mut server.kind {
        ServerKind::Http(settings) => settings,
        _ => panic!("not an HTTP server"),
    }
}

pub fn program_server(name: &str, script: &str, environment: &[(&str, &str)]) -> McpServer {
    let secret = |(name, value): &(&str, &str)| ((*name).to_owned(), Secret::new(*value));
    McpServer {
        id: server_id(name),
        name: name.to_owned(),
        kind: ServerKind::Program(ProgramServer {
            command: "sh".to_owned(),
            arguments: vec!["-c".to_owned(), script.to_owned()],
            environment: environment.iter().map(secret).collect(),
        }),
    }
}

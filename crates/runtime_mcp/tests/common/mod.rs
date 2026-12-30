#![allow(dead_code)]

pub mod app;
pub mod web;

use std::{
    collections::{BTreeMap, VecDeque},
    path::Path,
    process::Stdio,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use app::PretendApp;
use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, McpServerId},
    mcp::{
        Answer, CallFilter, ChatOpened, ConnectionId, FromMcp, HttpServer, McpServer, PersonAnswer,
        ProgramServer, Question, RecordedCall, Reply, Request, Secret, ServerKind, ServerState,
        ServerStatus, ToMcp, ToolCall,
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
    unread: VecDeque<FromMcp>,
    next_request: u64,
    pub rules: BTreeMap<String, Rule>,
    pub ledger: Ledger,
    pub app: PretendApp,
    pub chat: ChatOpened,
    /// Each tool that a rule was asked for.
    pub checked: Vec<String>,
}

/// The part of the ledger that holds one server's login.
#[derive(Default)]
pub struct Ledger {
    /// Set once a person entered another address than the server started with.
    pub new_address: Option<Secret>,
    pub login: Option<Secret>,
    pub refuses_saving: bool,
    /// The question that got the lock.
    pub locked_by: Option<u64>,
    pub times_locked: u32,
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
        let mut process = Command::new(env!("CARGO_BIN_EXE_runtime_mcp"))
            .arg("serve")
            .arg("--audit")
            .arg(audit)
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
                self.take_in(message).await;
            }
        };
        let waited = timeout(PATIENCE, waiting).await;
        waited.unwrap_or_else(|_| panic!("it never came. Unread: {:#?}", self.unread))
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
                let rule = |tool: &str| self.rules.get(tool).copied().unwrap_or(Rule::Deny);
                let rules = tools.iter().map(|tool| rule(&tool.tool.tool)).collect();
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
                assert_eq!(self.ledger.locked_by, None, "it asks once at a time");
                self.ledger.locked_by = Some(id);
                self.ledger.times_locked += 1;
                let login = self.ledger.login.clone();
                (id, Answer::LoginLocked { login })
            }
            FromMcp::Ask {
                id,
                question: Question::SaveLogin { login, .. },
            } => {
                if self.ledger.refuses_saving {
                    (id, Answer::Failed("no quorum".to_owned()))
                } else {
                    self.ledger.login = Some(login);
                    (id, Answer::LoginSaved)
                }
            }
            FromMcp::Withdraw { id } if self.ledger.locked_by == Some(id) => {
                self.ledger.locked_by = None;
                return;
            }
            other => {
                self.unread.push_back(other);
                return;
            }
        };
        self.send(ToMcp::Answer { id, answer }).await;
    }

    pub async fn status(
        &mut self,
        server: &str,
        pick: impl Fn(&ServerState) -> bool,
    ) -> ServerStatus {
        self.wait_for(|message| match message {
            FromMcp::ServerChanged(status)
                if status.server == server_id(server) && pick(&status.state) =>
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
        let id = self.next_id();
        self.agent_sends(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": { "path": "notes.md" },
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
        let id = self.next_id();
        self.send(ToMcp::Request { id, request }).await;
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

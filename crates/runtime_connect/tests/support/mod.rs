//! The program under test, and a stand-in for the server it talks to.
#![allow(dead_code)]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use agent_client_protocol::{v1::schema as v1, v2::schema as v2};
use runtime_protocol::{
    client::socket_in,
    command::{
        ChatSummary, Command, CommandError, ErrorReason, FollowFrom, FromClient, FromServer, Reply,
        VERSION,
    },
    id::{ChatId, Mark, Position, PromptId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, ChatCreated, ChatFolder, Entry, Event, PromptAccepted, PromptQueued,
        Status, TurnEnded, TurnOutcome,
    },
    raw::RawJson,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{UnixListener, UnixStream},
    process::{Child, ChildStdin, ChildStdout},
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(20);

/// Fails the test instead of hanging it.
async fn soon<T>(what: &str, future: impl Future<Output = T>) -> T {
    let result = timeout(PATIENCE, future).await;
    result.unwrap_or_else(|_| panic!("waited too long for {what}"))
}

#[derive(Default)]
struct Chats {
    logs: HashMap<ChatId, Vec<Entry>>,
    followers: Vec<(ChatId, UnboundedSender<FromServer>)>,
    rewinds: u64,
    refuse_next: Option<fn(&Command) -> bool>,
    is_newer_version: bool,
    /// How many entries the next follow gets before the server goes quiet.
    cut_next_history: Option<usize>,
}

/// Keeps logs in memory, and leaves it to the test to say what agents do.
pub struct Runtime {
    folder: TempDir,
    chats: Arc<Mutex<Chats>>,
    commands: UnboundedReceiver<Command>,
    sender: UnboundedSender<Command>,
    server: Option<JoinHandle<()>>,
}

impl Runtime {
    pub fn stopped() -> Self {
        let (sender, commands) = mpsc::unbounded_channel();
        Self {
            folder: TempDir::new().unwrap(),
            chats: Arc::default(),
            commands,
            sender,
            server: None,
        }
    }

    pub fn start() -> Self {
        let mut runtime = Self::stopped();
        runtime.restart();
        runtime
    }

    pub fn folder(&self) -> &Path {
        self.folder.path()
    }

    fn socket(&self) -> PathBuf {
        socket_in(self.folder.path())
    }

    pub fn restart(&mut self) {
        let listener = UnixListener::bind(self.socket()).unwrap();
        let (chats, sender) = (self.chats.clone(), self.sender.clone());
        self.server = Some(tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                connections.spawn(serve(stream, chats.clone(), sender.clone()));
            }
        }));
    }

    pub async fn stop(&mut self) {
        let server = self.server.take().unwrap();
        server.abort();
        let _ = server.await;
        self.chats.lock().unwrap().followers.clear();
        std::fs::remove_file(self.socket()).unwrap();
    }

    /// The next command, other than following and listing, which the stand-in handles.
    pub async fn command(&mut self) -> Command {
        let command = soon("a command", self.commands.recv()).await;
        command.unwrap()
    }

    pub async fn prompt(&mut self) -> (PromptId, RawJson) {
        match self.command().await {
            Command::SendPrompt {
                prompt, content, ..
            } => (prompt, content),
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    pub fn no_more_commands(&mut self) {
        let command = self.commands.try_recv();
        assert!(command.is_err(), "unexpected {command:?}");
    }

    pub fn new_chat(&self) -> ChatId {
        let chat = ChatId::generate();
        create(&mut self.chats.lock().unwrap(), chat, "/work");
        chat
    }

    pub fn log(&self, chat: ChatId, event: impl Into<Event>) -> Mark {
        append(&mut self.chats.lock().unwrap(), chat, &event.into())
    }

    pub fn agent_says(&self, chat: ChatId, message: &str) -> Mark {
        self.log(chat, acp(AcpSide::Agent, message))
    }

    /// Runtime asks a person something, or takes it back.
    pub fn asks(&self, chat: ChatId, message: &str) -> Mark {
        self.log(chat, acp(AcpSide::Runtime, message))
    }

    pub fn update(&self, chat: ChatId, update: &Value) {
        let params = json!({ "sessionId": "harness-1", "update": update });
        let message = json!({ "jsonrpc": "2.0", "method": "session/update", "params": params });
        self.agent_says(chat, &message.to_string());
    }

    pub fn says(&self, chat: ChatId, message: &str, text: &str) {
        self.update(chat, &chunk("agent_message_chunk", message, text));
    }

    pub fn client_says(&self, chat: ChatId, message: &str) -> Mark {
        self.log(chat, acp(AcpSide::Client, message))
    }

    pub fn queue(&self, chat: ChatId, text: &str) -> PromptId {
        let prompt = PromptId::generate();
        let content = RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap();
        self.log(chat, PromptQueued { prompt, content });
        prompt
    }

    pub fn accept(&self, chat: ChatId, prompt: PromptId, message_id: &str) {
        let message_id = message_id.to_owned();
        self.log(chat, PromptAccepted { prompt, message_id });
    }

    pub fn end_turn(&self, chat: ChatId, outcome: TurnOutcome) {
        self.log(
            chat,
            TurnEnded {
                outcome,
                tokens: None,
            },
        );
    }

    /// Another owner replaces every entry after `to`.
    pub fn rewind(&self, chat: ChatId, to: Position) {
        let mut chats = self.chats.lock().unwrap();
        let log = chats.logs.get_mut(&chat).unwrap();
        log.retain(|entry| entry.position <= to);
        chats.rewinds += 1;
        tell(&chats, chat, &FromServer::Rewound { chat, to: Some(to) });
    }

    /// Answers the next command that matches as if its chat cannot be reached.
    pub fn refuse_next(&self, which: fn(&Command) -> bool) {
        self.chats.lock().unwrap().refuse_next = Some(which);
    }

    pub fn become_newer_version(&self) {
        self.chats.lock().unwrap().is_newer_version = true;
    }

    pub fn cut_next_history(&self, entries: usize) {
        self.chats.lock().unwrap().cut_next_history = Some(entries);
    }

    pub fn delete(&self, chat: ChatId) {
        let mut chats = self.chats.lock().unwrap();
        chats.logs.remove(&chat);
        tell(&chats, chat, &FromServer::ChatGone { chat });
    }
}

fn acp(from: AcpSide, message: &str) -> AcpMessage {
    let message = RawJson::parse(message.to_owned()).unwrap();
    AcpMessage { from, message }
}

pub fn chunk(kind: &str, message: &str, text: &str) -> Value {
    json!({
        "sessionUpdate": kind,
        "messageId": message,
        "content": { "type": "text", "text": text },
    })
}

fn create(chats: &mut Chats, chat: ChatId, folder: &str) {
    chats.logs.insert(chat, Vec::new());
    let created = ChatCreated {
        group: None,
        folder: ChatFolder::Chosen(folder.to_owned()),
        tags: Default::default(),
        route: None,
        limits: Default::default(),
        agent: None,
    };
    append(chats, chat, &created.into());
}

fn append(chats: &mut Chats, chat: ChatId, event: &Event) -> Mark {
    let term = Term(Term::FIRST.0 + chats.rewinds);
    let log = chats.logs.get_mut(&chat).unwrap();
    let position = log
        .last()
        .map_or(Position::FIRST, |last| last.position.next());
    let entry = Entry {
        position,
        term,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    };
    let mark = entry.mark();
    log.push(entry.clone());
    let entries = vec![entry];
    tell(chats, chat, &FromServer::Entries { chat, entries });
    mark
}

fn tell(chats: &Chats, chat: ChatId, message: &FromServer) {
    for (followed, follower) in &chats.followers {
        if *followed == chat {
            let _ = follower.send(message.clone());
        }
    }
}

async fn serve(stream: UnixStream, chats: Arc<Mutex<Chats>>, commands: UnboundedSender<Command>) {
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    let (sender, mut to_send) = mpsc::unbounded_channel::<FromServer>();
    loop {
        tokio::select! {
            line = lines.next_line() => {
                let Ok(Some(line)) = line else {
                    return;
                };
                match serde_json::from_str(&line).unwrap() {
                    FromClient::Hello { .. } => {
                        let is_newer = chats.lock().unwrap().is_newer_version;
                        let version = VERSION + u32::from(is_newer);
                        sender.send(FromServer::Hello { version }).unwrap();
                    }
                    FromClient::Request { id, command } => {
                        handle(id, command, &chats, &commands, &sender);
                    }
                }
            }
            Some(message) = to_send.recv() => {
                let line = serde_json::to_string(&message).unwrap() + "\n";
                if writer.write_all(line.as_bytes()).await.is_err() {
                    return;
                }
            }
        }
    }
}

fn handle(
    id: u64,
    command: Command,
    chats: &Mutex<Chats>,
    commands: &UnboundedSender<Command>,
    sender: &UnboundedSender<FromServer>,
) {
    let mut chats = chats.lock().unwrap();
    let mut history = None;
    let cut = match command {
        Command::Follow { .. } => chats.cut_next_history.take(),
        _ => None,
    };
    let result = match &command {
        Command::ListChats { .. } => {
            let summaries = chats.logs.keys().map(|chat| ChatSummary {
                chat: *chat,
                title: Some("A title".to_owned()),
                group: None,
                folder: ChatFolder::Chosen("/work".to_owned()),
                tags: Default::default(),
                status: Status::Idle,
                last_active: Timestamp(1_766_880_000_000),
                archived: false,
                machine: None,
                place: Default::default(),
                path: None,
                agent: None,
                repository: None,
            });
            Ok(Reply::Chats(summaries.collect()))
        }
        command if chats.refuse_next.is_some_and(|refuses| refuses(command)) => {
            chats.refuse_next = None;
            Err(CommandError {
                reason: ErrorReason::Unavailable,
                message: "Not now.".to_owned(),
            })
        }
        Command::Follow { chat, from } => match chats.logs.get(chat) {
            None => Err(CommandError {
                reason: ErrorReason::ChatNotFound,
                message: "This chat was deleted.".to_owned(),
            }),
            Some(log) => {
                let after = match from {
                    FollowFrom::After(mark) => mark.position.0,
                    _ => 0,
                };
                let newest = log.last().map(Entry::mark);
                let status = Status::Idle;
                let entries = log
                    .iter()
                    .filter(|entry| entry.position.0 > after)
                    .take(cut.unwrap_or(usize::MAX))
                    .cloned()
                    .collect();
                history = Some(FromServer::Entries {
                    chat: *chat,
                    entries,
                });
                chats.followers.push((*chat, sender.clone()));
                Ok(Reply::Following {
                    newest,
                    status,
                    progress: None,
                    context: None,
                })
            }
        },
        Command::Unfollow { chat } => {
            chats
                .followers
                .retain(|(followed, follower)| followed != chat || !follower.same_channel(sender));
            Ok(Reply::Done)
        }
        Command::StartChat(start) => {
            let ChatFolder::Chosen(folder) = &start.folder else {
                panic!("apps always choose a folder");
            };
            create(&mut chats, start.chat, folder);
            commands.send(command.clone()).unwrap();
            Ok(Reply::Done)
        }
        _ => {
            commands.send(command.clone()).unwrap();
            Ok(Reply::Done)
        }
    };
    let _ = sender.send(FromServer::Answer { id, result });
    if let Some(history) = history {
        let _ = sender.send(history);
    }
}

/// An app that started `runtime_connect`.
pub struct App {
    process: Child,
    stdin: Option<ChildStdin>,
    lines: Lines<BufReader<ChildStdout>>,
    version: u16,
    last_id: u64,
}

impl App {
    pub fn start(folder: &Path) -> Self {
        let mut process = tokio::process::Command::new(env!("CARGO_BIN_EXE_runtime_connect"))
            .env_clear()
            .arg("--runtime-dir")
            .arg(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let stdin = process.stdin.take();
        let lines = BufReader::new(process.stdout.take().unwrap()).lines();
        Self {
            process,
            stdin,
            lines,
            version: 0,
            last_id: 0,
        }
    }

    pub async fn open(runtime: &Runtime, version: u16) -> Self {
        Self::open_in(runtime.folder(), version).await
    }

    pub async fn open_in(folder: &Path, version: u16) -> Self {
        let mut app = Self::start(folder);
        app.version = version;
        let capabilities = if version == 1 {
            json!({ "elicitation": { "form": {} }, "plan": {} })
        } else {
            json!({ "elicitation": { "form": {} } })
        };
        let result = app
            .ask(
                "initialize",
                json!({
                    "protocolVersion": version,
                    "info": { "name": "test", "version": "1" },
                    "capabilities": capabilities,
                    "clientCapabilities": capabilities,
                }),
            )
            .await;
        assert_eq!(result["protocolVersion"], version);
        app
    }

    pub async fn send(&mut self, message: Value) {
        self.send_line(&message.to_string()).await;
    }

    pub async fn send_line(&mut self, line: &str) {
        let line = line.to_owned() + "\n";
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(line.as_bytes()).await.unwrap();
    }

    pub async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        let id = self.last_id;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        id
    }

    pub async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params }))
            .await;
    }

    pub async fn prompt(&mut self, chat: ChatId, text: &str) -> u64 {
        let prompt = json!([{ "type": "text", "text": text }]);
        self.request(
            "session/prompt",
            json!({ "sessionId": chat, "prompt": prompt }),
        )
        .await
    }

    pub async fn raw_line(&mut self) -> String {
        let line = soon("a message to the app", self.lines.next_line()).await;
        line.unwrap().expect("the program is still running")
    }

    /// The next line, checked against ACP's own types.
    pub async fn line(&mut self) -> String {
        let line = self.raw_line().await;
        self.check(&serde_json::from_str(&line).unwrap());
        line
    }

    pub async fn message(&mut self) -> Value {
        serde_json::from_str(&self.line().await).unwrap()
    }

    pub async fn update(&mut self) -> Value {
        let mut message = self.message().await;
        assert_eq!(message["method"], "session/update", "{message}");
        message["params"]["update"].take()
    }

    pub async fn answer(&mut self, id: u64) -> Value {
        let message = self.message().await;
        assert_eq!(message["id"], id, "{message}");
        assert!(message["method"].is_null(), "{message}");
        message
    }

    pub async fn ask(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let mut answer = self.answer(id).await;
        assert!(answer["error"].is_null(), "{answer}");
        answer["result"].take()
    }

    /// Opens a chat without its history, and reads what comes before the answer.
    pub async fn resume(&mut self, chat: ChatId) {
        let id = self
            .request(
                "session/resume",
                json!({ "sessionId": chat, "cwd": "/work" }),
            )
            .await;
        if self.version == 2 {
            assert_eq!(self.update().await["sessionUpdate"], "state_update");
        }

        assert!(self.answer(id).await["error"].is_null());
    }

    /// Waits for the program to end by itself while the app keeps stdin open.
    pub async fn ended(mut self) -> std::process::ExitStatus {
        soon("the program to end", self.process.wait())
            .await
            .unwrap()
    }

    /// Closes stdin and waits for the program to end by itself.
    pub async fn quit(mut self) {
        drop(self.stdin.take());
        let status = soon("the program to end", self.process.wait()).await;
        assert!(status.unwrap().success());
    }

    fn check(&self, message: &Value) {
        let params = || message["params"].clone();
        match (self.version, message["method"].as_str()) {
            (1, Some("session/update")) => {
                serde_json::from_value::<v1::SessionNotification>(params()).unwrap();
            }
            (1, Some("session/request_permission")) => {
                serde_json::from_value::<v1::RequestPermissionRequest>(params()).unwrap();
            }
            (2, Some("session/update")) => {
                let update: v2::UpdateSessionNotification =
                    serde_json::from_value(params()).unwrap();
                assert!(!matches!(update.update, v2::SessionUpdate::Other(_)));
            }
            (2, Some("session/request_permission")) => {
                serde_json::from_value::<v2::RequestPermissionRequest>(params()).unwrap();
            }
            _ => {}
        }
    }
}

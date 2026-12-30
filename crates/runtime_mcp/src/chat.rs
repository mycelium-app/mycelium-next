use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, PoisonError, RwLock},
    time::{Duration, Instant},
};

use runtime_protocol::{
    id::{GroupId, McpServerId},
    mcp::{
        Answer, ChatOpened, CheckedTool, FromMcp, Outcome, PersonAnswer, Question, ServerKind,
        ToolCall, ToolId,
    },
    raw::RawJson,
    settings::Rule,
};
use serde_json::{Map, Value, json};
use tokio::{
    sync::{mpsc, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    audit::{Audit, AuditError},
    link::Link,
    router::Owners,
    server::{CallEnd, GroupConnection, Server},
    tool::KnownTool,
};

/// Shorter than any agent waits for its tools when it starts.
const WAIT_FOR_SERVERS: Duration = Duration::from_secs(5);
/// Some agents give up on a tool that is silent for too long.
const SIGN_OF_LIFE: Duration = Duration::from_secs(10);
/// In the `_meta` of an app's result.
const ASK_FIRST_KEY: &str = "mycelium/ask_first";
const NOTE_KEY: &str = "mycelium/note";
const LONGEST_NOTE: usize = 200;
const NEWEST_VERSION: &str = "2025-11-25";
const OLDER_VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
const INVALID_REQUEST: i32 = -32600;
const METHOD_NOT_FOUND: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;

pub type Servers = BTreeMap<McpServerId, Arc<Server>>;

/// What every chat uses.
pub struct Shared {
    pub link: Arc<Link>,
    pub audit: Audit,
    pub servers: RwLock<Servers>,
    pub owners: Arc<Owners>,
    /// How many lists of servers have arrived and are not in use yet.
    pub configuring: watch::Sender<usize>,
}

/// One agent's connection. It answers every request without needing the ones
/// that came before, so an agent can carry on after Runtime restarts.
pub struct Chat {
    opened: ChatOpened,
    shared: Arc<Shared>,
    /// Requests being answered, by their ID as JSON text.
    running: Mutex<HashMap<String, CancellationToken>>,
    /// The tools that the agent last read. `None` if it read none on this connection.
    read_tools: tokio::sync::Mutex<Option<Vec<Value>>>,
    closed: CancellationToken,
}

struct RpcError {
    code: i32,
    message: String,
}

impl Shared {
    /// Waits until the newest list of servers is in use.
    pub async fn configured(&self) {
        let mut configuring = self.configuring.subscribe();
        let _ = configuring.wait_for(|waiting| *waiting == 0).await;
    }

    /// Also waits a while for servers that are still connecting.
    async fn settled(&self) {
        self.configured().await;
        let servers = self.servers();
        let settled = futures::future::join_all(servers.iter().map(|server| server.settled()));
        let _ = timeout(WAIT_FOR_SERVERS, settled).await;
    }

    pub fn server(&self, id: &McpServerId) -> Option<Arc<Server>> {
        let servers = self.servers.read().unwrap_or_else(PoisonError::into_inner);
        servers.get(id).cloned()
    }

    pub fn servers(&self) -> Vec<Arc<Server>> {
        let servers = self.servers.read().unwrap_or_else(PoisonError::into_inner);
        servers.values().cloned().collect()
    }

    fn find_tool(&self, exposed_name: &str) -> Option<(Arc<Server>, KnownTool)> {
        self.servers().into_iter().find_map(|server| {
            let mut tools = server.offered_tools().into_iter();
            let tool = tools.find(|tool| tool.exposed_name == exposed_name)?;
            Some((server, tool))
        })
    }
}

impl Chat {
    pub fn open(opened: ChatOpened, shared: Arc<Shared>) -> Arc<Self> {
        Arc::new(Self {
            opened,
            shared,
            running: Mutex::default(),
            read_tools: tokio::sync::Mutex::default(),
            closed: CancellationToken::new(),
        })
    }

    pub fn group(&self) -> Option<GroupId> {
        self.opened.group
    }

    /// Cancels everything the agent was waiting for.
    pub fn close(&self) {
        self.closed.cancel();
    }

    /// Tells the agent, unless it would read the same tools again: some agents have to
    /// start again to read them.
    pub fn check_tools(self: &Arc<Self>) {
        let chat = Arc::clone(self);
        tokio::spawn(async move {
            let is_changed = async {
                let read = chat.read_tools.lock().await;
                read.is_none() || *read != Some(chat.list_tools().await)
            };
            let is_changed = tokio::select! {
                is_changed = is_changed => is_changed,
                () = chat.closed.cancelled() => false,
            };
            if is_changed {
                let method = "notifications/tools/list_changed";
                chat.send(&json!({ "jsonrpc": "2.0", "method": method }));
            }
        });
    }

    async fn read_tools(&self) -> Vec<Value> {
        let mut read = self.read_tools.lock().await;
        let tools = self.list_tools().await;
        *read = Some(tools.clone());
        tools
    }

    pub fn receive(self: &Arc<Self>, message: &RawJson) {
        let Ok(Value::Object(mut message)) = message.read::<Value>() else {
            self.reply(
                &Value::Null,
                Err(invalid_request("This is not an MCP message")),
            );
            return;
        };
        let Some(Value::String(method)) = message.remove("method") else {
            return;
        };
        let params = message.remove("params").unwrap_or_default();
        let Some(id) = message.remove("id") else {
            if method == "notifications/cancelled" {
                self.cancel(&params["requestId"]);
            }

            return;
        };
        let chat = Arc::clone(self);
        let key = id.to_string();
        let cancelled = self.closed.child_token();
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.contains_key(&key) {
            drop(running);
            self.reply(
                &id,
                Err(invalid_request("This request ID is already in use")),
            );
            return;
        }

        running.insert(key.clone(), cancelled.clone());
        drop(running);
        tokio::spawn(async move {
            let result = chat.answer(&method, params, &cancelled).await;
            let mut running = chat.running.lock().unwrap_or_else(PoisonError::into_inner);
            running.remove(&key);
            drop(running);
            if !cancelled.is_cancelled() {
                chat.reply(&id, result);
            }
        });
    }

    fn cancel(&self, id: &Value) {
        let running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(request) = running.get(&id.to_string()) {
            request.cancel();
        }
    }

    async fn answer(
        &self,
        method: &str,
        params: Value,
        cancelled: &CancellationToken,
    ) -> Result<Value, RpcError> {
        match method {
            "initialize" => Ok(introduce(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => tokio::select! {
                tools = self.read_tools() => Ok(json!({ "tools": tools })),
                () = cancelled.cancelled() => Ok(Value::Null),
            },
            "tools/call" => self.call_tool(params, cancelled).await,
            _ => Err(RpcError {
                code: METHOD_NOT_FOUND,
                message: format!("{method} is not supported"),
            }),
        }
    }

    async fn list_tools(&self) -> Vec<Value> {
        self.shared.settled().await;
        let tools: Vec<KnownTool> = self
            .shared
            .servers()
            .iter()
            .flat_map(|server| server.offered_tools())
            .filter(|tool| tool.is_meant_for(self.opened.tags.as_ref()))
            .collect();
        let rules = self
            .rules(tools.iter().map(KnownTool::to_check).collect())
            .await;
        tools
            .iter()
            .zip(rules)
            .filter(|(_, rule)| *rule != Rule::Deny)
            .map(|(tool, _)| tool.for_agent())
            .collect()
    }

    /// One rule for each tool. Without a clear answer, all are denied.
    async fn rules(&self, tools: Vec<CheckedTool>) -> Vec<Rule> {
        let count = tools.len();
        if count == 0 {
            return Vec::new();
        }

        let question = Question::CheckTools {
            connection: self.opened.connection,
            tools,
        };
        match self.shared.link.ask(question).await {
            Answer::Rules(rules) if rules.len() == count => rules,
            _ => vec![Rule::Deny; count],
        }
    }

    async fn call_tool(
        &self,
        mut params: Value,
        cancelled: &CancellationToken,
    ) -> Result<Value, RpcError> {
        let name = params["name"].as_str().unwrap_or_default().to_owned();
        let arguments = match params["arguments"].take() {
            Value::Object(arguments) => Some(arguments),
            Value::Null => None,
            _ => return Err(invalid_params("The arguments must be an object".to_owned())),
        };
        self.shared.configured().await;
        let mut found = self.shared.find_tool(&name);
        if found.is_none() {
            self.shared.settled().await;
            found = self.shared.find_tool(&name);
        }

        let found = found.filter(|(_, tool)| tool.is_meant_for(self.opened.tags.as_ref()));
        let Some((server, tool)) = found else {
            return Err(invalid_params(format!("There is no tool named {name}")));
        };
        let progress = Progress::new(self, params["_meta"]["progressToken"].take());
        let recorded = self
            .shared
            .audit
            .begin(&self.opened, &tool.id, &tool.server_name)
            .await;
        let call = match recorded {
            Ok(call) => call,
            Err(error) => {
                report_audit_failure(&error);
                return Ok(tool_error(
                    "Runtime could not record this call, so the tool did not run",
                ));
            }
        };
        let mut attempt = Attempt {
            chat: self,
            server: &server,
            tool: &tool,
            other_accounts: Vec::new(),
            asked: false,
            app_asked: false,
            took: None,
        };
        let (outcome, result) = attempt.run(arguments, progress, cancelled).await;
        let finished = self
            .shared
            .audit
            .finish(call, attempt.asked, outcome, attempt.took)
            .await;
        if let Err(error) = finished {
            report_audit_failure(&error);
        }

        Ok(result)
    }

    fn reply(&self, id: &Value, result: Result<Value, RpcError>) {
        let message = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": error.code, "message": error.message },
            }),
        };
        self.send(&message);
    }

    fn send(&self, message: &Value) {
        if let Ok(message) = RawJson::of(message) {
            self.shared.link.send(FromMcp::ToAgent {
                connection: self.opened.connection,
                message,
            });
        }
    }
}

/// One call on its way through the rules, the person and the server.
struct Attempt<'a> {
    chat: &'a Chat,
    server: &'a Server,
    tool: &'a KnownTool,
    /// The router's other accounts that the call acts on, each with its name.
    other_accounts: Vec<(McpServerId, String)>,
    asked: bool,
    /// A person was asked because the app answered `AskFirst`.
    app_asked: bool,
    took: Option<Duration>,
}

impl Attempt<'_> {
    async fn run(
        &mut self,
        arguments: Option<Map<String, Value>>,
        mut progress: Progress<'_>,
        cancelled: &CancellationToken,
    ) -> (Outcome, Value) {
        match self.server.other_accounts(self.tool, arguments.as_ref()) {
            Ok(accounts) => self.other_accounts = accounts,
            Err(reason) => return (Outcome::Denied, tool_error(&reason)),
        }

        let mut app_asks = false;
        let end = loop {
            let ready = tokio::select! {
                ready = self.get_ready(app_asks, arguments.as_ref(), &mut progress) => ready,
                () = cancelled.cancelled() => return (Outcome::Cancelled, Value::Null),
            };
            let connection = match ready {
                Ok(connection) => connection,
                Err((outcome, reason)) => return (outcome, tool_error(&reason)),
            };

            let end = self
                .call(&connection, arguments.clone(), &mut progress, cancelled)
                .await;
            app_asks = !self.app_asked && self.is_app() && asks_first(&end);
            if !app_asks {
                break end;
            }
        };
        let name = &self.tool.server_name;
        match end {
            CallEnd::Result(mut result) => {
                if self.is_app() {
                    self.take_note(&mut result);
                }

                if result["isError"] == true {
                    (Outcome::ToolFailed, result)
                } else {
                    (Outcome::Succeeded, result)
                }
            }
            CallEnd::Refused(reason) => (
                Outcome::ToolFailed,
                tool_error(&format!("{name} refused the call: {reason}")),
            ),
            CallEnd::Failed(reason) => (
                Outcome::ServerFailed,
                tool_error(&format!("{name} gave no result. {reason}")),
            ),
            CallEnd::Cancelled => (Outcome::Cancelled, Value::Null),
        }
    }

    async fn call(
        &mut self,
        connection: &GroupConnection,
        arguments: Option<Map<String, Value>>,
        progress: &mut Progress<'_>,
        cancelled: &CancellationToken,
    ) -> CallEnd {
        let started = Instant::now();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let call = self.server.call(
            connection,
            &self.chat.opened,
            &self.tool.offered_name,
            arguments,
            self.app_asked,
            sender,
            cancelled,
        );
        tokio::pin!(call);
        let end = loop {
            tokio::select! {
                end = &mut call => break end,
                Some(update) = receiver.recv() => {
                    progress.forward(update.progress, update.total, update.message);
                }
            }
        };
        self.took = Some(started.elapsed());
        end
    }

    fn is_app(&self) -> bool {
        matches!(self.server.kind(), ServerKind::App(_))
    }

    /// Gives the person the line that the app wrote for them. The agent gets
    /// the result without it.
    fn take_note(&self, result: &mut Value) {
        let Some(meta) = result
            .as_object_mut()
            .and_then(|result| result.remove("_meta"))
        else {
            return;
        };
        let ServerKind::App(app) = self.server.kind() else {
            return;
        };
        let note = meta.get(NOTE_KEY).and_then(Value::as_str);
        let line = note.unwrap_or_default().replace(char::is_control, " ");
        let words: Vec<_> = line.split_whitespace().collect();
        let text: String = words.join(" ").chars().take(LONGEST_NOTE).collect();
        if !text.is_empty() {
            self.chat.shared.link.send(FromMcp::Noted {
                connection: self.chat.opened.connection,
                app: app.app.clone(),
                text,
            });
        }
    }

    /// The connection to call the tool on, once the call may go ahead.
    /// `app_asks` for a person also where the rule does not.
    async fn get_ready(
        &mut self,
        app_asks: bool,
        arguments: Option<&Map<String, Value>>,
        progress: &mut Progress<'_>,
    ) -> Result<Arc<GroupConnection>, (Outcome, String)> {
        self.get_permission(app_asks, arguments, progress).await?;
        let connection = self.server.connection_of(self.chat.group()).await;
        self.chat.shared.configured().await;
        let now = self.chat.shared.find_tool(&self.tool.exposed_name);
        let is_same = now.is_some_and(|(server, tool)| {
            std::ptr::eq(Arc::as_ptr(&server), self.server) && tool == *self.tool
        });
        let accounts = self.server.other_accounts(self.tool, arguments);
        if !is_same || accounts.as_ref() != Ok(&self.other_accounts) {
            let reason = "The tool changed after it was called, so it did not run. \
                          Call it again to use the new one"
                .to_owned();
            return Err((Outcome::Denied, reason));
        }

        connection.map_err(|reason| {
            let text = format!("{} gave no result. {reason}", self.tool.server_name);
            (Outcome::ServerFailed, text)
        })
    }

    /// The strictest of the tool's rules on every account that the call acts on.
    async fn rule(&self) -> Rule {
        let mut tools = vec![self.tool.to_check()];
        tools.extend(self.other_accounts.iter().map(|(account, _)| CheckedTool {
            tool: ToolId {
                server: *account,
                tool: self.tool.id.tool.clone(),
            },
            kind: self.tool.kind,
        }));
        let rules = self.chat.rules(tools).await;
        rules.into_iter().max().unwrap_or(Rule::Deny)
    }

    async fn get_permission(
        &mut self,
        app_asks: bool,
        arguments: Option<&Map<String, Value>>,
        progress: &mut Progress<'_>,
    ) -> Result<(), (Outcome, String)> {
        let denied = || {
            let reason = "This chat's group may not use this tool".to_owned();
            Err((Outcome::Denied, reason))
        };
        match self.rule().await {
            Rule::Allow if !app_asks => return Ok(()),
            Rule::Deny => return denied(),
            Rule::Allow | Rule::Ask => {}
        }

        self.asked = true;
        self.app_asked = app_asks;
        let answer = self.ask_person(app_asks, arguments, progress).await;
        match answer {
            Some(PersonAnswer::Allowed) => {}
            Some(PersonAnswer::Rejected) => {
                let reason = "A person rejected this call".to_owned();
                return Err((Outcome::Rejected, reason));
            }
            Some(PersonAnswer::NobodyToAsk) => {
                let reason = "This tool needs a person's approval, and no app that could ask \
                              has this chat open, so it did not run"
                    .to_owned();
                return Err((Outcome::NotAnswered, reason));
            }
            None => {
                let reason = "This tool needs a person's approval, and nobody answered in time, \
                              so it did not run"
                    .to_owned();
                return Err((Outcome::NotAnswered, reason));
            }
        }

        match self.rule().await {
            Rule::Deny => denied(),
            Rule::Allow | Rule::Ask => Ok(()),
        }
    }

    /// `None` when nobody answered in time.
    async fn ask_person(
        &self,
        app_asks: bool,
        arguments: Option<&Map<String, Value>>,
        progress: &mut Progress<'_>,
    ) -> Option<PersonAnswer> {
        let mut server_name = self.tool.server_name.clone();
        if self.tool.id.server != self.server.id() {
            server_name = format!("{server_name} ({})", self.server.name());
        }

        let question = Question::AskPerson {
            connection: self.chat.opened.connection,
            call: ToolCall {
                tool: self.tool.id.clone(),
                server_name,
                title: self.tool.title(),
                description: self.tool.description(),
                arguments: RawJson::of(&arguments.cloned().unwrap_or_default()).ok()?,
                app_asks,
                other_accounts: self
                    .other_accounts
                    .iter()
                    .map(|(_, name)| name.clone())
                    .collect(),
            },
        };
        let answer = self.chat.shared.link.ask(question);
        let waiting = async {
            tokio::pin!(answer);
            loop {
                tokio::select! {
                    answer = &mut answer => return answer,
                    () = tokio::time::sleep(SIGN_OF_LIFE) => progress.still_waiting(),
                }
            }
        };
        let limit = Duration::from_millis(self.chat.opened.answer_within_ms);
        match timeout(limit, waiting).await {
            Ok(Answer::Person(answer)) => Some(answer),
            Ok(_) => Some(PersonAnswer::NobodyToAsk),
            Err(_) => None,
        }
    }
}

/// Tells the agent that its call is still alive, if it asked to be told.
struct Progress<'a> {
    chat: &'a Chat,
    token: Value,
    /// Progress has to go up, also from waiting to running.
    waited: f64,
}

impl<'a> Progress<'a> {
    fn new(chat: &'a Chat, token: Value) -> Self {
        Self {
            chat,
            token,
            waited: 0.0,
        }
    }

    fn still_waiting(&mut self) {
        self.waited += 1.0;
        let text = "Waiting for a person to answer".to_owned();
        self.send(self.waited, None, Some(text));
    }

    fn forward(&self, progress: f64, total: Option<f64>, message: Option<String>) {
        let total = total.map(|total| total + self.waited);
        self.send(progress + self.waited, total, message);
    }

    fn send(&self, progress: f64, total: Option<f64>, message: Option<String>) {
        if self.token.is_null() {
            return;
        }

        let mut params = json!({ "progressToken": self.token, "progress": progress });
        if let Some(total) = total {
            params["total"] = total.into();
        }

        if let Some(message) = message {
            params["message"] = message.into();
        }

        self.chat.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": params,
        }));
    }
}

fn introduce(params: &Value) -> Value {
    let wanted = params["protocolVersion"].as_str().unwrap_or_default();
    let version = OLDER_VERSIONS
        .into_iter()
        .find(|version| *version == wanted)
        .unwrap_or(NEWEST_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": { "name": "mycelium-runtime", "version": env!("CARGO_PKG_VERSION") },
    })
}

/// Whether an app wants a person to allow the call before it runs.
fn asks_first(end: &CallEnd) -> bool {
    matches!(end, CallEnd::Result(result)
        if result["isError"] == true && result["_meta"][ASK_FIRST_KEY] == true)
}

fn tool_error(text: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": true })
}

fn invalid_request(message: &str) -> RpcError {
    RpcError {
        code: INVALID_REQUEST,
        message: message.to_owned(),
    }
}

fn invalid_params(message: String) -> RpcError {
    RpcError {
        code: INVALID_PARAMS,
        message,
    }
}

fn report_audit_failure(error: &AuditError) {
    eprintln!("runtime_mcp: a call could not be recorded: {error}");
}

//! Questions that a chat's sandbox and its MCP tools have for a person.
//!
//! Each connection to the sandbox's socket carries one question as a line of JSON,
//! and waits for one line back. Whatever goes wrong is a no.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::Path,
    time::Duration,
};

use runtime_protocol::{
    id::{GitToolId, McpServerId, SessionId, Term},
    log::{AcpMessage, AcpSide, AppNoted, Entry, Event},
    raw::RawJson,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::sleep,
};
use uuid::Uuid;

use crate::{
    bao_requests::BaoQuestion,
    chat_tools::{ChatTools, ToolsPort},
    git_questions::GitQuestion,
    socket::accept,
};

const ID_START: &str = "mycelium-runtime/";
const QUESTIONS_WAITING: usize = 16;
const LONGEST_QUESTION: u64 = 64 * 1024;
const ALLOW_ONCE: &str = "allow_once";
const ALLOW_FOR_CHAT: &str = "allow_for_chat";
const ALLOW_SERVER_FOR_CHAT: &str = "allow_server_for_chat";
const REJECT: &str = "reject";
/// Where a request holds the question as the sandbox asked it.
const QUESTION: &str = "mycelium-runtime/question";
/// Marks an answer that a person gave with an earlier question.
const COVERED: &str = "mycelium-runtime/covered";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// The agent wants to use a tool that its group has to ask for.
    Tool { server: McpServerId, tool: String },
    /// The app behind a tool wants a person to allow this one call.
    AppAsks { server: McpServerId, tool: String },
    /// Git wants to use the login of a server.
    Git(GitQuestion),
    /// `bao` wants to use the token of a tool.
    Bao(BaoQuestion),
    #[serde(untagged)]
    Sandbox(SandboxQuestion),
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxQuestion {
    /// The agent wants to reach a site that its policy does not list.
    Site { host: String, port: u16 },
    /// A command wants to make this request with its login.
    Login {
        command: String,
        method: String,
        address: String,
        path: String,
    },
}

pub enum FromAgent {
    Asked(Box<Asked>),
    /// Nobody waits for the answer to this request any more.
    HungUp(String),
    /// For the person to read. Nobody waits for an answer.
    Noted(AppNoted),
    /// The list of its tools is not the one that it read.
    ToolsChanged,
}

pub struct Asked {
    pub request: String,
    pub question: Question,
    /// The name of the MCP server whose tools can all be allowed at once.
    pub server_name: Option<String>,
    pub title: String,
    pub description: String,
    pub subject: Option<Subject>,
    /// Dropping it is a no.
    pub answer: oneshot::Sender<bool>,
}

/// What ACP calls the subject of a permission request, here always a call of a tool.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subject {
    #[serde(rename = "type")]
    kind: String,
    pub tool_call: SubjectCall,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubjectCall {
    tool_call_id: String,
    /// The exact name of the tool.
    pub title: String,
    /// The arguments, byte for byte.
    pub raw_input: RawJson,
}

impl Subject {
    pub fn of_call(request: &str, exact_name: String, arguments: RawJson) -> Self {
        Self {
            kind: "tool_call".to_owned(),
            tool_call: SubjectCall {
                tool_call_id: request.to_owned(),
                title: exact_name,
                raw_input: arguments,
            },
        }
    }
}

/// Listens until it is dropped, which denies whatever is still open.
pub struct Approvals {
    to_chat: mpsc::Sender<FromAgent>,
    asked: mpsc::Receiver<FromAgent>,
    listening: JoinSet<()>,
}

impl Approvals {
    pub fn new() -> Self {
        let (to_chat, asked) = mpsc::channel(QUESTIONS_WAITING);
        Self {
            to_chat,
            asked,
            listening: JoinSet::new(),
        }
    }

    /// Hears the chat's sandbox. A question that nobody answers `within` that
    /// time is denied.
    pub fn hear_sandbox(&mut self, socket: &Path, within: Duration) -> io::Result<()> {
        let listener = bind(socket)?;
        self.listening
            .spawn(hear(listener, self.to_chat.clone(), within));
        Ok(())
    }

    /// Serves the chat's MCP tools.
    pub fn serve_tools(&mut self, port: ToolsPort, tools: ChatTools) {
        self.listening
            .spawn(tools.serve(port, self.to_chat.clone()));
    }

    pub async fn next(&mut self) -> Option<FromAgent> {
        self.asked.recv().await
    }
}

/// Takes the place of an earlier server's socket.
fn bind(socket: &Path) -> io::Result<UnixListener> {
    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }

    UnixListener::bind(socket)
}

async fn hear(listener: UnixListener, to_chat: mpsc::Sender<FromAgent>, within: Duration) {
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            stream = accept(|| listener.accept()) => {
                open.spawn(ask(stream, to_chat.clone(), within));
            }
            Some(_) = open.join_next() => {}
        }
    }
}

async fn ask(mut stream: UnixStream, to_chat: mpsc::Sender<FromAgent>, within: Duration) {
    let (read, mut write) = stream.split();
    let mut read = BufReader::new(read.take(LONGEST_QUESTION));
    let mut line = String::new();
    if read.read_line(&mut line).await.is_err() {
        return;
    }

    let Ok(question) = serde_json::from_str::<SandboxQuestion>(&line) else {
        eprintln!("A sandbox asked something this version does not know, and was denied");
        return;
    };
    let (answer, answered) = oneshot::channel();
    let (title, description) = question.describe();
    let request = new_request();
    let asked = Asked {
        request: request.clone(),
        question: Question::Sandbox(question),
        server_name: None,
        title,
        description,
        subject: None,
        answer,
    };
    if to_chat.send(FromAgent::Asked(asked.into())).await.is_err() {
        return;
    }

    let mut rest = [0];
    tokio::select! {
        answer = answered => {
            let allow = answer.unwrap_or(false);
            let line = format!("{}\n", json!({ "allow": allow }));
            let _ = write.write_all(line.as_bytes()).await;
        }
        _ = read.read(&mut rest) => {
            let _ = to_chat.send(FromAgent::HungUp(request)).await;
        }
        () = sleep(within) => {
            let _ = to_chat.send(FromAgent::HungUp(request)).await;
        }
    }
}

impl SandboxQuestion {
    fn describe(&self) -> (String, String) {
        match self {
            Self::Site { host, port: 443 } => (
                format!("Mycelium Runtime asks: may this chat open {host}?"),
                "The site is not in the list of this chat's policy.".to_owned(),
            ),
            Self::Site { host, port } => (
                format!("Mycelium Runtime asks: may this chat open {host}, port {port}?"),
                "The site is not in the list of this chat's policy.".to_owned(),
            ),
            Self::Login {
                command,
                method,
                address,
                path,
            } => (
                format!("Mycelium Runtime asks: may {command} use its login?"),
                format!("The request is {method} {address}{path}"),
            ),
        }
    }
}

impl Question {
    fn can_be_allowed_for_chat(&self) -> bool {
        !matches!(self, Self::AppAsks { .. } | Self::Git(_) | Self::Bao(_))
    }
}

impl Asked {
    /// The request that apps show to a person.
    pub fn to_message(&self, session: &SessionId) -> serde_json::Result<AcpMessage> {
        #[derive(Serialize)]
        struct Message<'a> {
            jsonrpc: &'a str,
            id: &'a str,
            method: &'a str,
            params: Params<'a>,
        }

        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Params<'a> {
            session_id: &'a SessionId,
            title: &'a str,
            description: Option<&'a String>,
            subject: Option<&'a Subject>,
            options: Vec<Value>,
            #[serde(rename = "_meta")]
            meta: Value,
        }

        let mut options =
            vec![json!({ "optionId": ALLOW_ONCE, "name": "Allow", "kind": "allow_once" })];
        if self.question.can_be_allowed_for_chat() {
            options.push(
                json!({ "optionId": ALLOW_FOR_CHAT, "name": "Allow for this chat", "kind": "allow_always" }),
            );
        }

        if let Some(server) = &self.server_name {
            let name = format!("Allow all of {server} in this chat");
            options.push(
                json!({ "optionId": ALLOW_SERVER_FOR_CHAT, "name": name, "kind": "allow_always" }),
            );
        }

        options.push(json!({ "optionId": REJECT, "name": "Deny", "kind": "reject_once" }));
        let description = Some(&self.description).filter(|it| !it.is_empty());
        let message = Message {
            jsonrpc: "2.0",
            id: &self.request,
            method: "session/request_permission",
            params: Params {
                session_id: session,
                title: &self.title,
                description,
                subject: self.subject.as_ref(),
                options,
                meta: json!({ QUESTION: self.question }),
            },
        };

        Ok(AcpMessage {
            from: AcpSide::Runtime,
            message: RawJson::of(&message)?,
        })
    }
}

pub fn new_request() -> String {
    format!("{ID_START}{}", Uuid::new_v4())
}

pub fn is_from_runtime(request: &str) -> bool {
    request.starts_with(ID_START)
}

/// Withdraws a request, so that no app waits for its answer.
pub fn withdrawal(request: &str) -> serde_json::Result<AcpMessage> {
    let message = json!({
        "jsonrpc": "2.0",
        "method": "$/cancel_request",
        "params": { "requestId": request },
    });
    Ok(AcpMessage {
        from: AcpSide::Runtime,
        message: RawJson::of(&message)?,
    })
}

/// A person's answer, as the log keeps it.
pub fn answer_message(request: &str, result: &RawJson) -> serde_json::Result<AcpMessage> {
    let message = json!({
        "jsonrpc": "2.0",
        "id": request,
        "result": result.read::<Value>()?,
    });
    Ok(AcpMessage {
        from: AcpSide::Client,
        message: RawJson::of(&message)?,
    })
}

/// The answer to a question that an earlier answer covers.
pub fn covered_answer(request: &str) -> serde_json::Result<AcpMessage> {
    let result = json!({
        "outcome": { "outcome": "selected", "optionId": ALLOW_ONCE },
        "_meta": { COVERED: true },
    });
    answer_message(request, &RawJson::of(&result)?)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Once,
    ForChat,
    ServerForChat(McpServerId),
    No,
}

impl Decision {
    /// Anything that is not clearly a yes is a no.
    pub fn read(result: &Value, question: &Question) -> Self {
        let outcome = &result["outcome"];
        if outcome["outcome"] != "selected" {
            return Self::No;
        }

        match (outcome["optionId"].as_str(), question) {
            (Some(ALLOW_ONCE), _) => Self::Once,
            (Some(ALLOW_FOR_CHAT), question) if question.can_be_allowed_for_chat() => Self::ForChat,
            (Some(ALLOW_SERVER_FOR_CHAT), Question::Tool { server, .. }) => {
                Self::ServerForChat(*server)
            }
            _ => Self::No,
        }
    }
}

/// What a person allowed for the whole chat.
#[derive(Default)]
pub struct Allowed {
    questions: BTreeSet<Question>,
    servers: BTreeSet<McpServerId>,
    /// The branches that Git may push to, each with its repository.
    branches: BTreeSet<(GitToolId, String, String)>,
}

impl Allowed {
    pub fn covers(&self, question: &Question) -> bool {
        let is_covered = match question {
            Question::Tool { server, .. } => self.servers.contains(server),
            Question::Git(git) => {
                let mut branches = branches_of(git);
                !git.is_asked_each_time && branches.all(|it| self.branches.contains(&it))
            }
            Question::AppAsks { .. } | Question::Bao(_) | Question::Sandbox(_) => false,
        };
        is_covered || self.questions.contains(question)
    }

    pub fn remember(&mut self, question: Question, decision: Decision) {
        match decision {
            Decision::ForChat => {
                self.questions.insert(question);
            }
            Decision::ServerForChat(server) => {
                self.servers.insert(server);
            }
            Decision::Once => {
                if let Question::Git(git) = &question {
                    self.branches.extend(branches_of(git));
                }
            }
            Decision::No => {}
        }
    }
}

fn branches_of(git: &GitQuestion) -> impl Iterator<Item = (GitToolId, String, String)> {
    let branches = git.once_for.iter();
    branches.map(|branch| (git.tool, git.repository.clone(), branch.clone()))
}

/// What the log says was allowed since this term, on whichever machine it was. `None` is
/// since the start of the chat.
pub fn allowed_for_chat(entries: &[Entry], since: Option<Term>) -> Allowed {
    let mut asked = BTreeMap::new();
    let mut allowed = Allowed::default();
    let counts = |entry: &&Entry| since.is_none_or(|since| entry.term >= since);
    for entry in entries.iter().filter(counts) {
        let Ok(Some(Event::AcpMessage(acp))) = entry.read() else {
            continue;
        };
        if acp.from == AcpSide::Agent {
            continue;
        }

        let Ok(message) = acp.message.read::<Value>() else {
            continue;
        };
        let Some(request) = message["id"].as_str().map(str::to_owned) else {
            continue;
        };
        if acp.from == AcpSide::Runtime {
            let question = message["params"]["_meta"][QUESTION].clone();
            if let Ok(question) = serde_json::from_value::<Question>(question) {
                asked.insert(request, question);
            }
        } else if let Some(question) = asked.remove(&request) {
            let decision = Decision::read(&message["result"], &question);
            allowed.remember(question, decision);
        }
    }

    allowed
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_question_that_nobody_answers_in_time_is_denied_and_withdrawn() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("ask.sock");
        let mut approvals = Approvals::new();
        approvals
            .hear_sandbox(&socket, Duration::from_secs(600))
            .unwrap();
        let mut sandbox = UnixStream::connect(&socket).await.unwrap();
        let question = b"{\"site\":{\"host\":\"example.com\",\"port\":443}}\n";
        sandbox.write_all(question).await.unwrap();
        let Some(FromAgent::Asked(asked)) = approvals.next().await else {
            panic!("nothing was asked");
        };

        let Some(FromAgent::HungUp(request)) = approvals.next().await else {
            panic!("the question still waits");
        };

        assert_eq!(request, asked.request);
        let mut answer = String::new();
        sandbox.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "");
    }

    #[test]
    fn allowing_all_of_a_server_denies_what_the_sandbox_asked() {
        let site = Question::Sandbox(SandboxQuestion::Site {
            host: "example.com".to_owned(),
            port: 443,
        });
        let answer = json!({
            "outcome": { "outcome": "selected", "optionId": ALLOW_SERVER_FOR_CHAT },
        });
        assert_eq!(Decision::read(&answer, &site), Decision::No);
    }

    #[test]
    fn a_branch_that_a_person_allowed_is_asked_again_only_beside_something_that_always_is() {
        let tool = GitToolId::generate();
        let push = |repository: &str, branches: &[&str], is_asked_each_time| {
            Question::Git(GitQuestion {
                tool,
                repository: repository.to_owned(),
                once_for: branches.iter().map(|it| (*it).to_owned()).collect(),
                is_asked_each_time,
            })
        };
        let answer =
            |option: &str| json!({ "outcome": { "outcome": "selected", "optionId": option } });
        let main = push("sam/harvest", &["main"], false);
        let mut allowed = Allowed::default();
        assert_eq!(Decision::read(&answer(ALLOW_FOR_CHAT), &main), Decision::No);
        let decision = Decision::read(&answer(ALLOW_ONCE), &main);
        allowed.remember(main.clone(), decision);

        assert!(allowed.covers(&main));
        assert!(!allowed.covers(&push("sam/harvest", &["main", "trial"], false)));
        assert!(!allowed.covers(&push("sam/harvest", &["main"], true)));
        assert!(!allowed.covers(&push("studio/harbour", &["main"], false)));
    }
}

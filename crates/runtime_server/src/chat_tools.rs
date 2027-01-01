//! The chat's half of MCP servers: a port for the agent, whose messages go to
//! a control plane node and back.

use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    pin::Pin,
    time::Duration,
};

use agent_client_protocol::v2::schema::{McpServer, McpServerStdio};
use anyhow::{Context, Result, ensure};
use runtime_protocol::{
    id::{ChatId, Tag},
    log::AppNoted,
    mcp::{PersonAnswer, ToolCall, ToolId},
    raw::RawJson,
};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{
    approvals::{Asked, FromAgent, Question, Subject, new_request},
    blocking::blocking,
    files::write_private,
    folders::make_private,
    network::{FromChat, FromTools, Network, OpenTools, ToChat, ToTools, ToolsStream},
    rights::Right,
    socket::accept,
    wording::{all_seen, capitalised, one_line},
};

/// The agent shows it with each tool.
const SERVER_NAME: &str = "mycelium";

const TRY_AGAIN: Duration = Duration::from_secs(1);
const LONGEST_MESSAGE: u64 = 64 * 1024 * 1024;
const MESSAGES_WAITING: usize = 16;
/// Each connection of a worker takes one of the streams that all its chats share.
const CONNECTIONS_AT_MOST: usize = 16;
/// Any program on this machine can connect, so few can wait without the token.
const STRANGERS_AT_MOST: usize = 16;
const TOKEN_WITHIN: Duration = Duration::from_secs(5);
const LONGEST_TOKEN: u64 = 128;
/// In characters. The tool's author chooses it, and the rest of the question has to be seen.
const LONGEST_TITLE: usize = 60;

/// The one MCP server that every agent gets.
#[derive(Clone, Debug)]
pub struct Attach {
    /// The `runtime_mcp` program.
    pub program: PathBuf,
    /// Holds the port and the token of the chat. It is alone in its folder, which
    /// the chat's sandbox opens.
    pub file: PathBuf,
}

impl Attach {
    pub fn server(&self) -> McpServer {
        let arguments = ["attach".to_owned(), self.file.display().to_string()];
        McpServer::Stdio(McpServerStdio::new(SERVER_NAME, &self.program).args(arguments.to_vec()))
    }

    /// Listens for the chat's agent, and writes down where. It takes the port of
    /// an earlier server if that is free.
    pub async fn listen(&self) -> Result<ToolsPort> {
        let file = self.file.clone();
        let earlier = blocking(move || port_in(&file)).await;
        let kept = match earlier {
            Some(port) => TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await.ok(),
            None => None,
        };
        let is_new = kept.is_none();
        let listener = match kept {
            Some(listener) => listener,
            None => TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?,
        };
        let number = listener.local_addr()?.port();
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let told = format!("{number}\n{token}\n");
        let file = self.file.clone();
        blocking(move || {
            make_private(file.parent().context("a file without a folder")?)?;
            write_private(&file, told.as_bytes())
        })
        .await?;
        Ok(ToolsPort {
            listener,
            token: blake3::hash(token.as_bytes()),
            number,
            is_new,
        })
    }
}

fn port_in(file: &Path) -> Option<u16> {
    fs::read_to_string(file).ok()?.lines().next()?.parse().ok()
}

/// Where the agent of one chat reaches its tools.
pub struct ToolsPort {
    listener: TcpListener,
    /// Hashes compare in the same time wherever they differ.
    token: blake3::Hash,
    pub number: u16,
    /// Whether an agent that ran before cannot know this port.
    pub is_new: bool,
}

/// An agent that showed the token of its chat.
struct Admitted {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
}

async fn admit(stream: TcpStream, token: blake3::Hash) -> Option<Admitted> {
    stream.set_nodelay(true).ok()?;
    let (read, write) = stream.into_split();
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    let mut limited = (&mut read).take(LONGEST_TOKEN);
    let reading = limited.read_until(b'\n', &mut line);
    timeout(TOKEN_WITHIN, reading).await.ok()?.ok()?;
    let shown = blake3::hash(line.strip_suffix(b"\n")?);
    (shown == token).then_some(Admitted { read, write })
}

/// What is left of a connection once the agent hung up.
type Listening = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Whose tools they are, and where to get them.
#[derive(Clone)]
pub struct ChatTools {
    pub chat: ChatId,
    pub network: Network,
    /// The chat's title, or its harness.
    pub agent: String,
    pub tags: BTreeSet<Tag>,
    pub answer_within: Duration,
    /// Whether the agent lists its tools again when they change. For any other agent the
    /// chat hears of a change also while the agent has no connection.
    pub rereads: bool,
    /// Whether the agent ran before this server, and may have hung up already.
    pub ran_before: bool,
    /// Tells this server and later ones which tools the agent read last.
    pub read_tools: PathBuf,
}

impl ChatTools {
    pub async fn serve(self, port: ToolsPort, to_chat: mpsc::Sender<FromAgent>) {
        let mut strangers = JoinSet::new();
        let mut attached = JoinSet::new();
        let mut listening = JoinSet::new();
        if !self.ran_before {
            let earlier = self.read_tools.clone();
            let _ = blocking(move || fs::remove_file(earlier)).await;
        } else if !self.rereads {
            listening.spawn(self.clone().listen(None, to_chat.clone()));
        }

        loop {
            tokio::select! {
                stream = accept(|| port.listener.accept()), if strangers.len() < STRANGERS_AT_MOST => {
                    strangers.spawn(admit(stream, port.token));
                }
                Some(admitted) = strangers.join_next(), if attached.len() < CONNECTIONS_AT_MOST => {
                    let Ok(Some(agent)) = admitted else {
                        continue;
                    };
                    let (tools, to_chat) = (self.clone(), to_chat.clone());
                    attached.spawn(async move {
                        // Closing the stream has `runtime_mcp attach` tell the agent
                        // which calls were lost, and connect again.
                        tools.attach(agent, to_chat).await.ok().flatten()
                    });
                }
                Some(ended) = attached.join_next() => {
                    if let Ok(Some(left)) = ended {
                        listening = JoinSet::new();
                        listening.spawn(self.clone().listen(Some(left), to_chat.clone()));
                    }
                }
            }
        }
    }

    /// Until the agent or the node hangs up. The agent's messages wait while no
    /// node can be reached. Gives what is left to listen to if the agent only read a list
    /// of tools that it does not read again.
    async fn attach(
        self,
        agent: Admitted,
        to_chat: mpsc::Sender<FromAgent>,
    ) -> Result<Option<Listening>> {
        let ToolsStream { from, to } = self.open().await?;
        let Admitted { read, write } = agent;
        let (to_node, messages) = mpsc::channel(MESSAGES_WAITING);
        let mut sending = Box::pin(send_to_node(to, messages));
        let read_tools = self.read_tools.clone();
        let mut hearing = Box::pin(hear_node(from, write, to_node.clone(), to_chat, read_tools));
        let mut requests = Requests::default();
        tokio::select! {
            ended = &mut sending => return ended.map(|()| None),
            ended = &mut hearing => return ended.map(|()| None),
            _ = hear_agent(read, to_node, &mut requests) => {}
        }

        if self.rereads || !requests.has_listed_tools || requests.has_called_tool {
            return Ok(None);
        }

        Ok(Some(Box::pin(async move {
            tokio::select! {
                _ = sending => {}
                _ = hearing => {}
            }
        })))
    }

    /// Tells the chat once the tools are others than the agent read, first on what the
    /// agent left. On a new stream it reads them itself, because they can have changed
    /// while nobody listened.
    async fn listen(self, left: Option<Listening>, to_chat: mpsc::Sender<FromAgent>) -> Result<()> {
        if let Some(left) = left {
            left.await;
        }

        loop {
            let ToolsStream { mut from, mut to } = self.open().await?;
            let file = self.read_tools.clone();
            let known = blocking(move || fs::read_to_string(file)).await.ok();
            if known.is_some() {
                let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
                let _ = to.send(&FromChat::Message(RawJson::of(&list)?)).await;
            }

            while let Ok(heard) = from.next().await {
                let ToChat::Message(message) = heard else {
                    continue;
                };
                let listed = listed_tools(&message);
                let is_other = listed.is_some() && listed != known;
                if is_other || says_tools_changed(&message) {
                    to_chat.send(FromAgent::ToolsChanged).await?;
                    return Ok(());
                }
            }

            sleep(TRY_AGAIN).await;
        }
    }

    /// Waits until a node can be reached.
    async fn open(&self) -> Result<ToolsStream> {
        loop {
            if let Right::Owned { term, .. } = self.network.right(self.chat) {
                let open = OpenTools {
                    chat: self.chat,
                    term,
                    answer_within_ms: self.answer_within.as_millis().try_into()?,
                    agent: self.agent.clone(),
                    tags: Some(self.tags.clone()),
                };
                if let Ok(stream) = self.network.open_tools(open).await {
                    return Ok(stream);
                }
            }

            sleep(TRY_AGAIN).await;
        }
    }
}

async fn send_to_node(mut to: ToTools, mut messages: mpsc::Receiver<FromChat>) -> Result<()> {
    while let Some(message) = messages.recv().await {
        to.send(&message).await?;
    }

    Ok(())
}

/// What the agent asked for on one connection.
#[derive(Default)]
struct Requests {
    has_listed_tools: bool,
    has_called_tool: bool,
}

impl Requests {
    fn note(&mut self, message: &RawJson) {
        match method(message).as_deref() {
            Some("tools/list") => self.has_listed_tools = true,
            Some("tools/call") => self.has_called_tool = true,
            _ => {}
        }
    }
}

async fn hear_agent(
    mut read: BufReader<OwnedReadHalf>,
    to_node: mpsc::Sender<FromChat>,
    requests: &mut Requests,
) -> Result<()> {
    loop {
        let mut line = String::new();
        let mut limited = (&mut read).take(LONGEST_MESSAGE);
        limited.read_line(&mut line).await?;
        ensure!(line.ends_with('\n'), "the agent hung up");
        let message: RawJson = serde_json::from_str(&line)?;
        requests.note(&message);
        to_node.send(FromChat::Message(message)).await?;
    }
}

async fn hear_node(
    mut from: FromTools,
    mut write: OwnedWriteHalf,
    to_node: mpsc::Sender<FromChat>,
    to_chat: mpsc::Sender<FromAgent>,
    read_tools: PathBuf,
) -> Result<()> {
    let mut asked = Questions {
        open: HashMap::new(),
        to_chat,
    };
    let mut answering = JoinSet::new();
    loop {
        match from.next().await? {
            ToChat::Message(message) => {
                if says_tools_changed(&message) {
                    asked.to_chat.send(FromAgent::ToolsChanged).await?;
                }

                if let Some(listed) = listed_tools(&message) {
                    let file = read_tools.clone();
                    let kept = blocking(move || {
                        make_private(file.parent().context("a file without a folder")?)?;
                        write_private(&file, listed.as_bytes())
                    });
                    if let Err(error) = kept.await {
                        eprintln!("Which tools an agent read could not be saved: {error:#}");
                    }
                }

                write_line(&mut write, &message).await?;
            }
            ToChat::Ask { id, call } => {
                let (answer, answered) = oneshot::channel();
                let question = ask(call, answer);
                asked.open.insert(id, question.request.clone());
                asked
                    .to_chat
                    .send(FromAgent::Asked(question.into()))
                    .await?;
                let to_node = to_node.clone();
                answering.spawn(async move {
                    let answer = match answered.await {
                        Ok(true) => PersonAnswer::Allowed,
                        Ok(false) => PersonAnswer::Rejected,
                        Err(_) => PersonAnswer::NobodyToAsk,
                    };
                    let _ = to_node.send(FromChat::Answered { id, answer }).await;
                });
            }
            ToChat::Noted { app, text } => {
                let noted = FromAgent::Noted(AppNoted { app, text });
                asked.to_chat.send(noted).await?;
            }
            ToChat::Withdraw { id } => {
                if let Some(request) = asked.open.remove(&id) {
                    asked.to_chat.send(FromAgent::HungUp(request)).await?;
                }
            }
        }

        while answering.try_join_next().is_some() {}
    }
}

fn says_tools_changed(message: &RawJson) -> bool {
    method(message).as_deref() == Some("notifications/tools/list_changed")
}

/// Stands for the tools in an answer to `tools/list`. The same tools give the same text.
fn listed_tools(message: &RawJson) -> Option<String> {
    #[derive(Deserialize)]
    struct Answer {
        result: Listed,
    }

    #[derive(Deserialize)]
    struct Listed {
        tools: RawJson,
    }

    let answer = message.read::<Answer>().ok()?;
    let tools = blake3::hash(answer.result.tools.as_str().as_bytes());
    Some(tools.to_hex().to_string())
}

fn method(message: &RawJson) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        method: String,
    }

    let named = message.read::<Named>().ok()?;
    Some(named.method)
}

/// Withdraws what is still open once the connection ends.
struct Questions {
    open: HashMap<u64, String>,
    to_chat: mpsc::Sender<FromAgent>,
}

impl Drop for Questions {
    fn drop(&mut self) {
        let requests: Vec<_> = self.open.drain().map(|(_, request)| request).collect();
        if requests.is_empty() {
            return;
        }

        let to_chat = self.to_chat.clone();
        tokio::spawn(async move {
            for request in requests {
                let _ = to_chat.send(FromAgent::HungUp(request)).await;
            }
        });
    }
}

fn ask(call: ToolCall, answer: oneshot::Sender<bool>) -> Asked {
    let ToolCall {
        tool,
        server_name,
        title,
        description,
        arguments,
        app_asks,
        other_accounts,
    } = call;
    let mut lines = Vec::new();
    let is_for_one_call = app_asks || !other_accounts.is_empty();
    if let Some((last, first)) = other_accounts.split_last() {
        let names = if first.is_empty() {
            last.clone()
        } else {
            format!("{} and {last}", first.join(", "))
        };
        lines.push(format!("It also acts on {names}"));
    }

    let shown_server = all_seen(&server_name);
    if let Some(said) = description {
        lines.push(format!("{shown_server} describes it as: {said}"));
    }

    let ToolId { server, tool } = tool;
    let request = new_request();
    let exact_name = format!("{} of {shown_server}", all_seen(&tool));
    let subject = Subject::of_call(&request, exact_name, arguments);
    let title = title.and_then(|title| one_line(&title, LONGEST_TITLE));
    let title = title.or_else(|| {
        let mut words = String::new();
        for letter in tool.chars() {
            if letter.is_uppercase() && words.ends_with(char::is_lowercase) {
                words.push(' ');
            }

            words.push(if "_-./".contains(letter) { ' ' } else { letter });
        }

        one_line(&words, LONGEST_TITLE).map(|words| capitalised(&words))
    });
    let title = title.unwrap_or_else(|| "Use a tool".to_owned());
    let (question, server_name) = if is_for_one_call {
        (Question::AppAsks { server, tool }, None)
    } else {
        (Question::Tool { server, tool }, Some(server_name))
    };

    Asked {
        request,
        title: format!("{title} with {shown_server}?"),
        description: lines.join("\n\n"),
        subject: Some(subject),
        question,
        server_name,
        answer,
    }
}

async fn write_line(write: &mut OwnedWriteHalf, message: &RawJson) -> io::Result<()> {
    let line = format!("{}\n", message.as_str());
    write.write_all(line.as_bytes()).await
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::id::{McpServerId, SessionId};

    use super::*;
    use crate::approvals::{Allowed, Decision};

    #[test]
    fn a_call_on_other_accounts_names_them_and_asks_again_after_being_allowed_for_the_chat() {
        let server = McpServerId::generate();
        let tool = "move_message".to_owned();
        let mut allowed = Allowed::default();
        let for_chat = Question::Tool {
            server,
            tool: tool.clone(),
        };
        allowed.remember(for_chat, Decision::ForChat);
        allowed.remember(
            Question::Tool {
                server,
                tool: tool.clone(),
            },
            Decision::ServerForChat(server),
        );
        let call = ToolCall {
            tool: ToolId { server, tool },
            server_name: "Studio mail".to_owned(),
            title: None,
            description: None,
            arguments: RawJson::of(&serde_json::json!({})).unwrap(),
            app_asks: false,
            other_accounts: vec!["Sam mail".to_owned(), "Home calendar".to_owned()],
        };

        let asked = ask(call, oneshot::channel().0);

        let first = asked.description.lines().next().unwrap();
        assert_eq!(first, "It also acts on Sam mail and Home calendar");
        assert!(!allowed.covers(&asked.question));
        assert_eq!(asked.server_name, None);
    }

    fn call(tool: &str, title: Option<&str>) -> ToolCall {
        ToolCall {
            tool: ToolId {
                server: McpServerId::generate(),
                tool: tool.to_owned(),
            },
            server_name: "Calendar".to_owned(),
            title: title.map(str::to_owned),
            description: None,
            arguments: RawJson::of(&json!({ "title": "Lunch", "start": 9 })).unwrap(),
            app_asks: false,
            other_accounts: Vec::new(),
        }
    }

    #[test]
    fn a_question_has_the_title_of_the_tool_or_its_name_as_words() {
        for (tool, title, asks) in [
            (
                "create_event",
                Some("Create an event"),
                "Create an event with Calendar?",
            ),
            ("create_event", None, "Create event with Calendar?"),
            ("createEvent", None, "Create Event with Calendar?"),
            (
                "create_event",
                Some(" \n\u{200b}\u{202e}"),
                "Create event with Calendar?",
            ),
            (
                "create_event",
                Some("Read\n\nmail\u{202e}\u{0}"),
                "Read mail with Calendar?",
            ),
            ("__", None, "Use a tool with Calendar?"),
        ] {
            assert_eq!(ask(call(tool, title), oneshot::channel().0).title, asks);
        }

        let long = "word ".repeat(100);
        let asked = ask(call("create_event", Some(&long)), oneshot::channel().0);
        let title = asked.title.strip_suffix("… with Calendar?").unwrap();
        assert!(title.chars().count() < LONGEST_TITLE, "{title}");
    }

    #[test]
    fn the_request_has_the_arguments_byte_for_byte() {
        let arguments = r#"{ "to": "Sam", "to": "Eve", "sum": 90071992547409931234567890.10 }"#;
        let call = ToolCall {
            arguments: RawJson::parse(arguments.to_owned()).unwrap(),
            ..call("send", None)
        };

        let asked = ask(call, oneshot::channel().0);

        let message = asked.to_message(&SessionId::new("s")).unwrap().message;
        let raw_input = format!(r#""rawInput":{arguments}"#);
        assert!(message.as_str().contains(&raw_input), "{message:?}");
    }

    #[test]
    fn the_subject_has_the_exact_name_and_the_arguments_whatever_the_title_says() {
        for title in [None, Some("Read mail"), Some("\u{202e}"), Some("a\nb")] {
            let asked = ask(call("create_event", title), oneshot::channel().0);

            let call = asked.subject.unwrap().tool_call;
            assert_eq!(call.title, "create_event of Calendar");
            assert_eq!(call.raw_input.as_str(), r#"{"title":"Lunch","start":9}"#);
            assert_eq!(asked.description, "");
        }

        let asked = ask(call("read\u{202e}\n", None), oneshot::channel().0);
        assert_eq!(
            asked.subject.unwrap().tool_call.title,
            r"read\u{202e}\u{a} of Calendar"
        );
    }
}

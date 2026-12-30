//! The chat's half of MCP servers: a port for the agent, whose messages go to
//! a control plane node and back.

use std::{
    collections::{BTreeSet, HashMap},
    fs, io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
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
    approvals::{Asked, FromAgent, Question, new_request},
    blocking::blocking,
    files::write_private,
    folders::make_private,
    network::{FromChat, FromTools, Network, OpenTools, ToChat, ToTools, ToolsStream},
    rights::Right,
    socket::accept,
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

/// Whose tools they are, and where to get them.
#[derive(Clone)]
pub struct ChatTools {
    pub chat: ChatId,
    pub network: Network,
    /// The chat's title, or its harness.
    pub agent: String,
    pub tags: BTreeSet<Tag>,
    pub answer_within: Duration,
}

impl ChatTools {
    pub async fn serve(self, port: ToolsPort, to_chat: mpsc::Sender<FromAgent>) {
        let mut strangers = JoinSet::new();
        let mut attached = JoinSet::new();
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
                        let _ = tools.attach(agent, to_chat).await;
                    });
                }
                Some(_) = attached.join_next() => {}
            }
        }
    }

    /// Until the agent or the node hangs up. The agent's messages wait while no
    /// node can be reached.
    async fn attach(self, agent: Admitted, to_chat: mpsc::Sender<FromAgent>) -> Result<()> {
        let ToolsStream { from, to } = loop {
            if let Right::Owned { term, .. } = self.network.right(self.chat) {
                let open = OpenTools {
                    chat: self.chat,
                    term,
                    answer_within_ms: self.answer_within.as_millis().try_into()?,
                    agent: self.agent.clone(),
                    tags: Some(self.tags.clone()),
                };
                if let Ok(stream) = self.network.open_tools(open).await {
                    break stream;
                }
            }

            sleep(TRY_AGAIN).await;
        };
        let Admitted { read, write } = agent;
        let (to_node, messages) = mpsc::channel(MESSAGES_WAITING);
        tokio::select! {
            ended = send_to_node(to, messages) => ended,
            ended = hear_agent(read, to_node.clone()) => ended,
            ended = hear_node(from, write, to_node, to_chat) => ended,
        }
    }
}

async fn send_to_node(mut to: ToTools, mut messages: mpsc::Receiver<FromChat>) -> Result<()> {
    while let Some(message) = messages.recv().await {
        to.send(&message).await?;
    }

    Ok(())
}

async fn hear_agent(
    mut read: BufReader<OwnedReadHalf>,
    to_node: mpsc::Sender<FromChat>,
) -> Result<()> {
    loop {
        let mut line = String::new();
        let mut limited = (&mut read).take(LONGEST_MESSAGE);
        limited.read_line(&mut line).await?;
        ensure!(line.ends_with('\n'), "the agent hung up");
        let message: RawJson = serde_json::from_str(&line)?;
        to_node.send(FromChat::Message(message)).await?;
    }
}

async fn hear_node(
    mut from: FromTools,
    mut write: OwnedWriteHalf,
    to_node: mpsc::Sender<FromChat>,
    to_chat: mpsc::Sender<FromAgent>,
) -> Result<()> {
    let mut asked = Questions {
        open: HashMap::new(),
        to_chat,
    };
    let mut answering = JoinSet::new();
    loop {
        match from.next().await? {
            ToChat::Message(message) => write_line(&mut write, &message).await?,
            ToChat::Ask { id, call } => {
                let (answer, answered) = oneshot::channel();
                let question = ask(call, answer);
                asked.open.insert(id, question.request.clone());
                asked.to_chat.send(FromAgent::Asked(question)).await?;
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
    } = call;
    let mut lines = vec![format!("It would be called with {}", arguments.as_str())];
    let said = [title, description].into_iter().flatten();
    let said: Vec<_> = said.collect();
    if !said.is_empty() {
        let said = said.join(": ");
        lines.push(format!("{server_name} describes it as: {said}"));
    }

    let ToolId { server, tool } = tool;
    let title = format!("Mycelium Runtime asks: may this chat use {tool} of {server_name}?");
    let (question, server_name) = if app_asks {
        (Question::AppAsks { server, tool }, None)
    } else {
        (Question::Tool { server, tool }, Some(server_name))
    };

    Asked {
        request: new_request(),
        title,
        description: lines.join("\n\n"),
        question,
        server_name,
        answer,
    }
}

async fn write_line(write: &mut OwnedWriteHalf, message: &RawJson) -> io::Result<()> {
    let line = format!("{}\n", message.as_str());
    write.write_all(line.as_bytes()).await
}

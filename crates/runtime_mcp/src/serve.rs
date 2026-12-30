use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::{Arc, PoisonError, RwLock},
    time::Duration,
};

use anyhow::Context;
use runtime_protocol::{
    id::McpServerId,
    mcp::{ConnectionId, ForRouters, FromMcp, McpServer, NamedGroup, Reply, Request, ToMcp},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    sync::{mpsc, watch},
    task::JoinSet,
};

use crate::{
    audit::Audit,
    chat::{Chat, Shared},
    link::{Link, Outgoing},
    person::Windows,
    server::{Server, Waits},
    tool::with_names_for_agents,
};

const STOPPING_LASTS: Duration = Duration::from_secs(10);
/// How long the reply to a sign-in waits for the status that the sign-in leads to.
const SHOWING_SIGN_IN_LASTS: Duration = Duration::from_secs(10);

/// Works until `input` ends, then stops every local program it started.
pub async fn serve(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite + Unpin + Send + 'static,
    audit: &Path,
    waits: Waits,
) -> anyhow::Result<()> {
    let audit = Audit::open(audit).context("the record of calls cannot be opened")?;
    let (out, messages) = mpsc::unbounded_channel();
    let mut writing = tokio::spawn(write_messages(messages, output));
    let shared = Arc::new(Shared {
        link: Arc::new(Link::new(out)),
        audit,
        servers: RwLock::default(),
        owners: Arc::default(),
        configuring: watch::Sender::new(0),
    });
    let (tools_changed, mut changes) = watch::channel(0);
    let (for_routers, _) = watch::channel::<Option<ForRouters>>(None);
    let (configure, configurations) = mpsc::unbounded_channel();
    let stopping = tokio::spawn(apply_configurations(
        configurations,
        Arc::clone(&shared),
        tools_changed,
        for_routers.clone(),
        waits,
    ));

    let mut chats: HashMap<ConnectionId, Arc<Chat>> = HashMap::new();
    let mut windows = Windows::default();
    let mut lines = BufReader::new(input).lines();
    let ended = loop {
        let line = tokio::select! {
            line = lines.next_line() => line,
            Ok(()) = changes.changed() => {
                chats.values().for_each(|chat| chat.check_tools());
                continue;
            }
            _ = &mut writing => break Ok(()),
        };
        let line = match line {
            Ok(Some(line)) => line,
            Ok(None) => break Ok(()),
            Err(error) => break Err(error),
        };
        let message: ToMcp = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(error) => {
                let place = (error.classify(), error.column());
                eprintln!("runtime_mcp: a message from the server cannot be read: {place:?}");
                continue;
            }
        };
        match message {
            ToMcp::Servers(servers) => {
                shared.configuring.send_modify(|waiting| *waiting += 1);
                let _ = configure.send(Configuration::Servers(servers));
            }
            ToMcp::ForRouters(told) => {
                for_routers.send_replace(Some(told));
            }
            ToMcp::MentionStored { router, mention } => {
                if let Some(server) = shared.server(&router) {
                    server.mention_stored(mention);
                }
            }
            ToMcp::FollowInstructions(groups) => {
                let _ = configure.send(Configuration::Groups(groups));
            }
            ToMcp::ChatOpened(opened) => {
                let connection = opened.connection;
                let replaced = chats.insert(connection, Chat::open(opened, Arc::clone(&shared)));
                if let Some(replaced) = replaced {
                    leave(&replaced, &chats, &shared);
                }
            }
            ToMcp::FromAgent {
                connection,
                message,
            } => {
                if let Some(chat) = chats.get(&connection) {
                    chat.receive(&message);
                }
            }
            ToMcp::ChatClosed { connection } => {
                if let Some(chat) = chats.remove(&connection) {
                    leave(&chat, &chats, &shared);
                }
            }
            ToMcp::FromApp { channel, message } => shared.link.receive_from_app(channel, message),
            ToMcp::AppClosed { channel, reason } => shared.link.channel_closed(channel, reason),
            ToMcp::PersonOpened { channel, server } => windows.open(channel, server, &shared),
            ToMcp::FromPerson { channel, message } => windows.receive(channel, message),
            ToMcp::PersonClosed { channel } => windows.close(channel),
            ToMcp::RulesChanged => chats.values().for_each(|chat| chat.check_tools()),
            ToMcp::Answer { id, answer } => shared.link.answer(id, answer),
            ToMcp::Request { id, request } => {
                let shared = Arc::clone(&shared);
                tokio::spawn(async move {
                    let result = handle(request, &shared).await;
                    shared.link.send(FromMcp::Reply { id, result });
                });
            }
        }
    };

    chats.values().for_each(|chat| chat.close());
    drop(windows);
    shared.link.close();
    drop(configure);
    let _ = tokio::time::timeout(STOPPING_LASTS, stopping).await;
    writing.abort();
    ended.context("the server's messages cannot be read")
}

/// Closes a chat, and its group's connections if it was the group's last one.
fn leave(chat: &Chat, others: &HashMap<ConnectionId, Arc<Chat>>, shared: &Shared) {
    chat.close();
    let group = chat.group();
    if others.values().all(|other| other.group() != group) {
        let servers = shared.servers();
        servers.iter().for_each(|server| server.release(group));
    }
}

async fn write_messages(
    mut messages: mpsc::UnboundedReceiver<Outgoing>,
    mut output: impl AsyncWrite + Unpin,
) {
    while let Some(Outgoing { message, room }) = messages.recv().await {
        let mut line = match serde_json::to_vec(&message) {
            Ok(line) => line,
            Err(error) => {
                eprintln!("runtime_mcp: a message cannot be written: {error}");
                continue;
            }
        };
        line.push(b'\n');
        let written = output.write_all(&line).await;
        let flushed = output.flush().await;
        drop(room);
        if written.and(flushed).is_err() {
            return;
        }
    }
}

enum Configuration {
    Servers(Vec<McpServer>),
    Groups(Option<Vec<NamedGroup>>),
}

/// Starts and stops servers to match each list. On its own task, because
/// taking over a login can wait for an answer that the main loop reads.
async fn apply_configurations(
    mut configurations: mpsc::UnboundedReceiver<Configuration>,
    shared: Arc<Shared>,
    tools_changed: watch::Sender<u64>,
    for_routers: watch::Sender<Option<ForRouters>>,
    waits: Waits,
) {
    let mut tasks = JoinSet::new();
    let mut groups = None;
    while let Some(change) = configurations.recv().await {
        let configs = match change {
            Configuration::Servers(servers) => servers,
            Configuration::Groups(next) => {
                groups = next;
                for server in shared.servers() {
                    server.follow_instructions(groups.as_deref()).await;
                }

                continue;
            }
        };
        let mut current = shared
            .servers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        shared.owners.set(&configs);
        let mut next = BTreeMap::new();
        for (config, name) in with_names_for_agents(configs) {
            let id = config.id;
            let kept = match current.remove(&id) {
                Some(server) if server.keep_for(&config, &name).await => server,
                replaced => {
                    if let Some(replaced) = replaced {
                        replaced.stop();
                    }

                    let link = Arc::clone(&shared.link);
                    let owners = Arc::clone(&shared.owners);
                    let changed = tools_changed.clone();
                    let routers = for_routers.subscribe();
                    let (server, task) =
                        Server::start(config, name, link, owners, changed, routers, waits);
                    tasks.spawn(task);
                    server
                }
            };
            kept.follow_instructions(groups.as_deref()).await;
            next.insert(id, kept);
        }

        let had_tools = current
            .values()
            .any(|server| !server.now().tools.is_empty());
        current.values().for_each(|server| server.stop());
        *shared
            .servers
            .write()
            .unwrap_or_else(PoisonError::into_inner) = next;
        shared.configuring.send_modify(|waiting| *waiting -= 1);
        if had_tools {
            tools_changed.send_modify(|revision| *revision += 1);
        }

        while tasks.try_join_next().is_some() {}
    }

    let servers = shared
        .servers
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    servers.values().for_each(|server| server.stop());
    while tasks.join_next().await.is_some() {}
}

/// Sends the status that a sign-in leads to, so that it comes before the reply. A list
/// of servers can replace the one that signed in meanwhile.
async fn show_sign_in(id: &McpServerId, shared: &Shared) {
    let current = || shared.server(id);
    let taking_up = async {
        loop {
            shared.configured().await;
            let Some(server) = current() else {
                return;
            };
            if server.is_stopped() || server.took_up_login().await {
                return;
            }
        }
    };
    let _ = tokio::time::timeout(SHOWING_SIGN_IN_LASTS, taking_up).await;
    if let Some(server) = current() {
        let status = server.status_of(&server.now());
        shared.link.send(FromMcp::ServerChanged(status));
    }
}

async fn handle(request: Request, shared: &Shared) -> Result<Reply, String> {
    shared.configured().await;
    let find = |id: &McpServerId| {
        let server = shared.server(id);
        server.ok_or_else(|| "This MCP server is not set up any more".to_owned())
    };
    match request {
        Request::StartSignIn {
            server,
            return_address,
            more_permissions,
            sign_in_for,
        } => {
            let server = find(&server)?;
            let started = server
                .start_sign_in(return_address, more_permissions, sign_in_for)
                .await;
            started.map_err(|error| server.hide_secrets(&error.to_string()))
        }
        Request::FinishSignIn {
            server,
            returned_to,
        } => {
            let found = find(&server)?;
            let finished = found.finish_sign_in(&returned_to).await;
            if matches!(finished, Ok(Reply::SignedIn { .. })) {
                show_sign_in(&server, shared).await;
            }

            finished.map_err(|error| found.hide_secrets(&error.to_string()))
        }
        Request::ReplaceSignIn {
            server,
            attempt,
            replace,
        } => {
            let found = find(&server)?;
            let replaced = found.replace_sign_in(&attempt, replace).await;
            if matches!(replaced, Ok(Reply::SignedIn { .. })) {
                show_sign_in(&server, shared).await;
            }

            replaced.map_err(|error| found.hide_secrets(&error.to_string()))
        }
        Request::CancelSignIn { server } => {
            let server = find(&server)?;
            let cancelled = server.cancel_sign_in().await;
            cancelled
                .map(|()| Reply::Done)
                .map_err(|error| server.hide_secrets(&error.to_string()))
        }
        Request::EndSignIn { server } => find(&server)?.end_sign_in().await,
        Request::CloseSignInNotice { .. } => {
            Err("Only the server of Mycelium Runtime closes this notice".to_owned())
        }
        Request::TryAgain { server } => {
            find(&server)?.try_again();
            Ok(Reply::Done)
        }
        Request::ListCalls(filter) => {
            let is_paged = filter.pages.is_some();
            let calls = shared.audit.list(filter).await;
            let reply = calls.map(|calls| match is_paged {
                true => Reply::NetworkCalls {
                    calls,
                    missing: Vec::new(),
                },
                false => Reply::Calls(calls),
            });
            reply.map_err(|error| error.to_string())
        }
    }
}

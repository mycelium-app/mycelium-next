//! What the server of an app built on Runtime uses: the connection, the app's
//! store, its tools for agents, and the answers and files of chats.
//! `docs-agent/apps.md` has the rules.

pub mod answer;
pub mod folder;
mod mycelium;
#[cfg(feature = "testing")]
pub mod testing;
mod tools;

use std::{
    collections::{BTreeSet, HashMap},
    io,
    os::fd::AsFd,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

pub use runtime_protocol::client::{ConnectError, RequestError};
use runtime_protocol::{
    app::{self, Address, Change, ChannelId, Event, OpenedBy, Record, Scope, Started},
    client::{Client, runtime_folder, socket_in},
    command::{Command, CommandError, ErrorReason, FromServer, Reply},
    id::{ChatId, GroupId, MachineId},
    raw::RawJson,
    settings::{Group, Machine, Role, SettingId},
};
use serde_json::Value;
use tokio::{
    net::unix::pipe,
    sync::{Notify, mpsc},
};

use crate::desktop::{self, Desktop};
pub use mycelium::FromMycelium;
use tools::AcceptedCalls;
pub use tools::{Caller, Tool, ToolError, ToolOutput, Tools};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const RECORDS_AT_ONCE: u32 = 500;

/// Connects over standard input and output, which have to be pipes. Call it once.
///
/// The receiver gets every message that is not an answer, except those of
/// channels opened by [`OpenedBy::Mcp`]. It ends when Runtime stops, and the
/// server then has to stop too.
pub async fn connect() -> Result<(Runtime, mpsc::UnboundedReceiver<FromServer>), ConnectError> {
    let input = io::stdin().as_fd().try_clone_to_owned()?;
    let output = io::stdout().as_fd().try_clone_to_owned()?;
    let input = pipe::Receiver::from_owned_fd(input)?;
    let output = pipe::Sender::from_owned_fd(output)?;
    let shared = Arc::<Shared>::default();
    let (messages, received) = mpsc::unbounded_channel();
    let delivery = Delivery {
        shared: shared.clone(),
        messages,
    };
    let on_message = move |message| delivery.deliver(message);
    let client = Client::over(input, output, on_message).await?;

    shared.started_or_lost.notified().await;
    if lock(&shared.started).is_none() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }

    let link = Link::Client(client);
    Ok((Runtime { link, shared }, received))
}

/// The number of a request that a server could not read, and what to answer the
/// person with. The number is the unsigned one in `number`, at the top of the
/// message or else in its only variant. `None` if there is none.
pub fn refuse_unread(message: &RawJson, number: &str, app: &str) -> Option<(u64, String)> {
    let message: Value = message.read().ok()?;
    let fields = message.as_object()?;
    let found = fields.get(number).or_else(|| {
        let only = fields.values().next().filter(|_| fields.len() == 1)?;
        only.get(number)
    });
    let found = found?.as_u64()?;
    let words = format!(
        "The {app} server is a different version from the app that asked and does not know \
         this request. Update and restart Mycelium Runtime on the server's machine, then open \
         the app again."
    );
    Some((found, words))
}

/// The connection to Runtime. Clones share it.
#[derive(Clone)]
pub struct Runtime {
    link: Link,
    shared: Arc<Shared>,
}

#[derive(Clone)]
enum Link {
    Client(Client),
    #[cfg(feature = "testing")]
    Pretend(testing::Link),
}

/// What arrived on the connection and is needed later.
#[derive(Default)]
struct Shared {
    started: Mutex<Option<Started>>,
    started_or_lost: Notify,
    tool_channels: Mutex<HashMap<ChannelId, ToolChannel>>,
    accepted_calls: AcceptedCalls,
}

/// Where the messages of the connection go. Dropping it ends all of them.
struct Delivery {
    shared: Arc<Shared>,
    messages: mpsc::UnboundedSender<FromServer>,
}

struct ToolChannel {
    messages: mpsc::UnboundedSender<RawJson>,
    /// `None` once somebody serves it.
    received: Option<mpsc::UnboundedReceiver<RawJson>>,
}

impl Runtime {
    /// Any command, ordinary ones too. They arrive in the order of these calls,
    /// whether or not the answer is awaited.
    pub fn request(
        &self,
        command: Command,
    ) -> impl Future<Output = Result<Reply, RequestError>> + Send + use<> {
        if let Command::App(app::Command::CloseChannel { channel }) = &command {
            lock(&self.shared.tool_channels).remove(channel);
        }

        let answer: BoxFuture<'static, _> = match &self.link {
            Link::Client(client) => Box::pin(client.request(command)),
            #[cfg(feature = "testing")]
            Link::Pretend(link) => Box::pin(std::future::ready(link.request(command))),
        };
        answer
    }

    pub async fn read(&self, address: Address) -> Result<Option<Record>, RequestError> {
        match self.ask(app::Command::Read { address }).await? {
            app::Reply::Record(record) => Ok(record),
            _ => Err(unexpected_answer()),
        }
    }

    /// Every record whose key starts with `prefix`, ordered by address. Without a
    /// scope, those of every scope this machine may read.
    pub async fn list(
        &self,
        scope: Option<Scope>,
        prefix: &str,
    ) -> Result<Vec<Record>, RequestError> {
        let mut all: Vec<Record> = Vec::new();
        loop {
            let command = app::Command::List {
                scope,
                prefix: prefix.to_owned(),
                after: all.last().map(|record| record.address.clone()),
                limit: RECORDS_AT_ONCE,
            };
            let app::Reply::Records { records, has_more } = self.ask(command).await? else {
                return Err(unexpected_answer());
            };
            let ends_here = !has_more || records.is_empty();
            all.extend(records);
            if ends_here {
                return Ok(all);
            }
        }
    }

    /// Makes all of the changes or none, and returns the version they got.
    pub async fn write(&self, changes: Vec<Change>) -> Result<u64, RequestError> {
        match self.ask(app::Command::Write { changes }).await? {
            app::Reply::Written { version } => Ok(version),
            _ => Err(unexpected_answer()),
        }
    }

    /// Whether windows and servers on that machine may see and change the group's data.
    /// `machine` is the one in [`OpenedBy`], and `group` is `None` for No Group. A
    /// control plane node and a viewer may do so for every group that exists, any other
    /// machine only for the groups that list it. A group that does not exist or cannot be
    /// read is closed to every machine. Of a phone, ask about both machines.
    ///
    /// This is no leave to start an agent: see [`Runtime::may_run`].
    pub async fn may_open(
        &self,
        machine: Option<&MachineId>,
        group: Option<GroupId>,
    ) -> Result<bool, RequestError> {
        let Some(started) = lock(&self.shared.started).clone() else {
            return Ok(false);
        };
        let Some(network) = started.network else {
            return Ok(machine.is_none());
        };
        let machine = machine.unwrap_or(&network.machine);
        let settings = self.settings().await?;
        let found = group_in(&settings, group);
        Ok(found.is_some_and(|group| is_open_to(&settings, machine, &group)))
    }

    /// Whether this machine may start agents of the group, and run them.
    pub async fn may_run(&self, group: Option<GroupId>) -> Result<bool, RequestError> {
        let Some(started) = lock(&self.shared.started).clone() else {
            return Ok(false);
        };
        let Some(network) = started.network else {
            return Ok(true);
        };
        Ok(self.machines_of(group).await?.contains(&network.machine))
    }

    /// The machines that run agents of the group. None if it does not exist.
    pub async fn machines_of(
        &self,
        group: Option<GroupId>,
    ) -> Result<BTreeSet<MachineId>, RequestError> {
        let found = group_in(&self.settings().await?, group);
        Ok(found.map(|group| group.machines).unwrap_or_default())
    }

    async fn settings(&self) -> Result<Vec<(SettingId, RawJson)>, RequestError> {
        match self.request(Command::ReadSettings).await? {
            Reply::Settings(settings) => Ok(settings),
            _ => Err(unexpected_answer()),
        }
    }

    /// Speaks MCP on a channel opened by [`OpenedBy::Mcp`], until it closes. Give
    /// each channel a task of its own. A call reaches `tools` only if Runtime signed
    /// it for this app, this tool and these arguments, and only once. A call that has
    /// started runs to its end, also when the channel closes.
    ///
    /// When the tools change, send `notifications/tools/list_changed` on the channel
    /// with [`app::Command::Send`].
    pub async fn serve_tools(&self, channel: ChannelId, tools: Arc<dyn Tools>) {
        let received = lock(&self.shared.tool_channels)
            .get_mut(&channel)
            .and_then(|channel| channel.received.take());
        if let Some(received) = received {
            tools::serve(self, channel, received, &tools).await;
        }
    }

    /// Opens the desktop of a chat, for its agent. The agent is at the desktop until the
    /// result is dropped.
    pub async fn desktop(&self, chat: ChatId) -> Result<Desktop, RequestError> {
        #[cfg(feature = "testing")]
        if let Link::Pretend(link) = &self.link {
            return link.desktop(chat);
        }

        let command = app::Command::OpenDesktop { chat };
        let app::Reply::DesktopTicket { ticket } = self.ask(command).await? else {
            return Err(unexpected_answer());
        };
        let folder = runtime_folder().ok_or(RequestError::Disconnected)?;
        let (desktop, served) = Desktop::new(chat);
        tokio::spawn(async move {
            let command = app::Command::AttachDesktop { ticket };
            desktop::serve(&socket_in(&folder), command, served).await;
        });
        Ok(desktop)
    }

    async fn ask(&self, command: app::Command) -> Result<app::Reply, RequestError> {
        match self.request(Command::App(command)).await? {
            Reply::App(reply) => Ok(reply),
            _ => Err(unexpected_answer()),
        }
    }
}

impl Delivery {
    fn deliver(&self, message: FromServer) {
        let shared = &self.shared;
        if let FromServer::App(event) = &message {
            match event {
                Event::Started(started) => {
                    *lock(&shared.started) = Some(started.clone());
                    shared.started_or_lost.notify_one();
                }
                Event::ChannelOpened {
                    channel,
                    by: OpenedBy::Mcp,
                } => {
                    let (messages, received) = mpsc::unbounded_channel();
                    let opened = ToolChannel {
                        messages,
                        received: Some(received),
                    };
                    lock(&shared.tool_channels).insert(*channel, opened);
                }
                Event::ChannelClosed { channel, .. } => {
                    lock(&shared.tool_channels).remove(channel);
                }
                Event::Message { channel, message } => {
                    if let Some(channel) = lock(&shared.tool_channels).get(channel) {
                        let _ = channel.messages.send(message.clone());
                        return;
                    }
                }
                _ => {}
            }
        }

        let _ = self.messages.send(message);
    }
}

impl Drop for Delivery {
    fn drop(&mut self) {
        lock(&self.shared.tool_channels).clear();
        self.shared.started_or_lost.notify_one();
    }
}

/// As [`Runtime::may_open`], by settings that were read before.
pub fn is_open_to(settings: &[(SettingId, RawJson)], machine: &MachineId, group: &Group) -> bool {
    let id = SettingId::Machine(machine.clone());
    let known = settings.iter().find(|(setting, _)| *setting == id);
    let known = known.and_then(|(_, machine)| machine.read::<Machine>().ok());
    let sees_all = known.is_some_and(|it| matches!(it.role, Role::ControlPlane | Role::Viewer));
    sees_all || group.machines.contains(machine)
}

fn group_in(settings: &[(SettingId, RawJson)], group: Option<GroupId>) -> Option<Group> {
    let id = SettingId::Group(group);
    let found = settings.iter().find(|(setting, _)| *setting == id);
    found.and_then(|(_, group)| group.read().ok())
}

fn unexpected_answer() -> RequestError {
    RequestError::Refused(CommandError {
        reason: ErrorReason::Internal,
        message: "Runtime answered something else than it was asked".to_owned(),
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

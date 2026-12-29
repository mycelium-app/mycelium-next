//! The servers of Workspaces that the window talks to: one for the records, and the
//! one on the machine of each folder it shows.

use std::{
    collections::{HashMap, HashSet},
    mem,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{Context, Entity, EventEmitter};
use runtime_client::Answer;
use runtime_protocol::{
    app::{self, ChannelId},
    client::RequestError,
    command::{Command, MachineSummary, Reply as RuntimeReply},
    id::{AppId, ChatId, GroupId, MachineId, Timestamp},
    raw::RawJson,
    settings::Role,
};
use tokio::sync::oneshot;
use ui_chat::chats::{Chats, Link as RuntimeLink, Membership};
use workspaces_protocol::{
    APP, files, git,
    message::{Change, FromWindow, Reply, Request, TerminalId, ToWindow, What},
};

use crate::records::Records;

/// The server on this machine. `None` while the machine is in no network.
pub type On = Option<MachineId>;

type Asked = Result<Reply, String>;

pub(crate) const SLOW: Duration = Duration::from_millis(500);
pub(crate) const TRY_AGAIN: Duration = Duration::from_secs(5);
const LOST: &str = "Workspaces lost the connection to the machine. Try again";
pub(crate) const ODD_ANSWER: &str = "Workspaces answered something else than it was asked";

pub struct Servers {
    chats: Entity<Chats>,
    /// Goes up when the connection to Runtime is new, and nothing of the last one
    /// counts any more.
    connection: u64,
    is_connected: bool,
    servers: HashMap<On, Server>,
    /// Channels that closed before Runtime's answer named them.
    closed_early: HashSet<ChannelId>,
    last_request: u64,
    home: Option<On>,
    records: Records,
    is_in_reach: bool,
}

struct Server {
    link: Link,
    waiting: HashMap<u64, oneshot::Sender<Asked>>,
}

enum Link {
    /// These go out once the channel is open.
    Opening(Vec<FromWindow>),
    Open(ChannelId),
}

/// Something that nobody asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Said {
    FolderChanged(ChatId),
    Output {
        on: On,
        terminal: TerminalId,
        bytes: String,
    },
    TerminalEnded {
        on: On,
        terminal: TerminalId,
    },
    ArtefactsChanged,
    /// Everything that was open there is gone.
    Lost(On),
}

/// The server refused a change, and it no longer shows.
#[derive(Clone, Debug)]
pub struct NotChanged {
    pub change: Change,
    pub message: String,
}

impl EventEmitter<Said> for Servers {}
impl EventEmitter<NotChanged> for Servers {}

impl Servers {
    pub fn new(chats: Entity<Chats>, cx: &mut Context<Self>) -> Self {
        cx.observe(&chats, |this, _, cx| this.follow_runtime(cx))
            .detach();
        cx.subscribe(&chats, |this, _, event: &app::Event, cx| {
            this.receive(event, cx);
        })
        .detach();
        Self {
            chats,
            connection: 0,
            is_connected: false,
            servers: HashMap::new(),
            closed_early: HashSet::new(),
            last_request: 0,
            home: None,
            records: Records::default(),
            is_in_reach: true,
        }
    }

    pub fn records(&self) -> &Records {
        &self.records
    }

    /// Whether changes to the records arrive and can be made.
    pub fn is_in_reach(&self) -> bool {
        self.is_in_reach
    }

    /// Whether the server with the records can be asked now.
    pub fn is_ready(&self) -> bool {
        self.is_connected && self.home.is_some()
    }

    /// Shows a change at once, and takes it back if the server refuses it.
    pub fn change(&mut self, group: Option<GroupId>, what: What, cx: &mut Context<Self>) {
        let change = Change { group, what };
        let id = self.records.begin(change.clone(), now());
        cx.notify();

        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                this.records.slow_down(id);
                cx.notify();
            });
        })
        .detach();

        let home = self.home.clone().unwrap_or_default();
        let answer = self.ask(home, Request::Change(change), cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(_) => this.records.confirm(id),
                    Err(message) => {
                        if let Some(change) = this.records.take_back(id) {
                            cx.emit(NotChanged { change, message });
                        }
                    }
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// Asks about the records, or something that any server can do.
    pub fn ask_home(
        &mut self,
        request: Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Asked> + use<> {
        self.ask(self.home.clone().unwrap_or_default(), request, cx)
    }

    /// The error is for a person to read.
    pub fn ask(
        &mut self,
        on: On,
        request: Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Asked> + use<> {
        let (sender, answer) = oneshot::channel();
        if self.is_connected {
            self.last_request += 1;
            let message = FromWindow {
                id: self.last_request,
                request,
            };
            self.server(&on, cx).waiting.insert(message.id, sender);
            self.send(&on, message, cx);
        } else {
            let offline = "Mycelium Runtime is not connected. Try again when it is";
            let _ = sender.send(Err(offline.to_owned()));
        }

        async { answer.await.unwrap_or_else(|_| Err(LOST.to_owned())) }
    }

    pub fn git(
        &mut self,
        on: On,
        chat: ChatId,
        request: git::Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<git::Reply, String>> + use<> {
        let answer = self.ask(on, Request::Git { chat, request }, cx);
        async {
            match answer.await? {
                Reply::Git(reply) => Ok(reply),
                _ => Err(ODD_ANSWER.to_owned()),
            }
        }
    }

    pub fn files(
        &mut self,
        on: On,
        chat: ChatId,
        request: files::Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Result<files::Reply, String>> + use<> {
        let answer = self.ask(on, Request::Files { chat, request }, cx);
        async {
            match answer.await? {
                Reply::Files(reply) => Ok(reply),
                _ => Err(ODD_ANSWER.to_owned()),
            }
        }
    }

    fn server(&mut self, on: &On, cx: &mut Context<Self>) -> &mut Server {
        if !self.servers.contains_key(on) {
            self.open(on.clone(), cx);
        }

        self.servers.entry(on.clone()).or_insert_with(|| Server {
            link: Link::Opening(Vec::new()),
            waiting: HashMap::new(),
        })
    }

    fn open(&self, on: On, cx: &mut Context<Self>) {
        let open = app::Command::OpenChannel {
            app: AppId::new(APP),
            machine: on.clone(),
        };
        let connection = self.connection;
        let answer = self.request(open, cx);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if this.connection == connection {
                    this.opened(&on, answer, cx);
                }
            });
        })
        .detach();
    }

    fn opened(&mut self, on: &On, answer: Answer, cx: &mut Context<Self>) {
        let channel = match answer {
            Ok(RuntimeReply::App(app::Reply::ChannelOpened { channel })) => channel,
            Ok(_) => return self.lose(on, ODD_ANSWER, cx),
            Err(RequestError::Refused(error)) => return self.lose(on, &error.message, cx),
            Err(RequestError::Disconnected) => return self.lose(on, LOST, cx),
        };
        if self.closed_early.remove(&channel) {
            return self.lose(on, LOST, cx);
        }

        let Some(server) = self.servers.get_mut(on) else {
            return;
        };
        let before = mem::replace(&mut server.link, Link::Open(channel));
        if let Link::Opening(held) = before {
            for message in held {
                self.send(on, message, cx);
            }
        }
    }

    fn send(&mut self, on: &On, message: FromWindow, cx: &mut Context<Self>) {
        let Some(server) = self.servers.get_mut(on) else {
            return;
        };

        match &mut server.link {
            Link::Opening(held) => held.push(message),
            Link::Open(channel) => {
                let message = RawJson::of(&message).expect("a message is always valid JSON");
                let channel = *channel;
                drop(self.request(app::Command::Send { channel, message }, cx));
            }
        }
    }

    fn request(
        &self,
        command: app::Command,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Answer> + use<> {
        let connection = self.chats.read(cx).connection();
        connection.request(Command::App(command))
    }

    fn lose(&mut self, on: &On, reason: &str, cx: &mut Context<Self>) {
        let Some(server) = self.servers.remove(on) else {
            return;
        };

        for (_, waiting) in server.waiting {
            let _ = waiting.send(Err(reason.to_owned()));
        }

        cx.emit(Said::Lost(on.clone()));
        if self.home.as_ref() == Some(on) {
            self.home = None;
            self.is_in_reach = false;
            let connection = self.connection;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(TRY_AGAIN).await;
                let _ = this.update(cx, |this, cx| {
                    if this.connection == connection {
                        this.find_home(cx);
                    }
                });
            })
            .detach();
        }

        cx.notify();
    }

    fn follow_runtime(&mut self, cx: &mut Context<Self>) {
        let is_connected = *self.chats.read(cx).link() == RuntimeLink::Connected;
        if is_connected != self.is_connected {
            self.is_connected = is_connected;
            self.connection += 1;
            self.closed_early.clear();
            self.home = None;
            for on in self.servers.keys().cloned().collect::<Vec<_>>() {
                self.lose(&on, LOST, cx);
            }
        }

        if is_connected {
            self.find_home(cx);
        }

        cx.notify();
    }

    /// Follows the records on this machine, or on another one if this machine only
    /// shows chats.
    fn find_home(&mut self, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let home = match chats.network() {
            Membership::Unknown => return,
            Membership::Alone => None,
            Membership::In(_) => match default_machine(chats) {
                Some(home) => Some(home.machine.clone()),
                None => return,
            },
        };
        let is_kept = self.home.as_ref().is_some_and(|known| {
            known.is_some() == home.is_some() && self.servers.contains_key(known)
        });
        if is_kept {
            return;
        }

        self.home = Some(home.clone());
        self.records.start();
        let followed = self.ask(home, Request::Follow, cx);
        cx.spawn(async move |this, cx| {
            if followed.await.is_ok() {
                let _ = this.update(cx, |this, cx| {
                    this.records.finish();
                    this.is_in_reach = true;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn receive(&mut self, event: &app::Event, cx: &mut Context<Self>) {
        match event {
            app::Event::Message { channel, message } => {
                let Some(on) = self.on(*channel) else {
                    return;
                };

                match message.read::<ToWindow>() {
                    Ok(message) => self.hear(on, message, cx),
                    Err(error) => log::warn!("A message of the server cannot be read: {error}"),
                }
            }
            app::Event::ChannelClosed { channel, reason } => match self.on(*channel) {
                Some(on) => self.lose(&on, reason.as_deref().unwrap_or(LOST), cx),
                None => {
                    self.closed_early.insert(*channel);
                }
            },
            _ => {}
        }
    }

    fn on(&self, channel: ChannelId) -> Option<On> {
        let mut servers = self.servers.iter();
        let is_open = |server: &Server| matches!(server.link, Link::Open(open) if open == channel);
        let (on, _) = servers.find(|(_, server)| is_open(server))?;
        Some(on.clone())
    }

    fn hear(&mut self, on: On, message: ToWindow, cx: &mut Context<Self>) {
        match message {
            ToWindow::Answer { id, result } => {
                let server = self.servers.get_mut(&on);
                let waiting = server.and_then(|server| server.waiting.remove(&id));
                if let Some(waiting) = waiting {
                    let _ = waiting.send(result);
                }
            }
            ToWindow::Item { group, key, item } => {
                self.records.put((group, key), item);
                cx.notify();
            }
            ToWindow::Gone { group, key } => {
                self.records.remove(&(group, key));
                cx.notify();
            }
            ToWindow::InReach(is_in_reach) => {
                self.is_in_reach = is_in_reach;
                cx.notify();
            }
            ToWindow::FolderChanged { chat } => cx.emit(Said::FolderChanged(chat)),
            ToWindow::ArtefactsChanged => cx.emit(Said::ArtefactsChanged),
            ToWindow::Output { terminal, bytes } => cx.emit(Said::Output {
                on,
                terminal,
                bytes,
            }),
            ToWindow::TerminalEnded { terminal } => cx.emit(Said::TerminalEnded { on, terminal }),
        }
    }
}

/// The machines that run chats and are online.
pub fn running_machines(chats: &Chats) -> impl Iterator<Item = &MachineSummary> {
    let machines = chats.machines().iter();
    machines.filter(|machine| match chats.network() {
        Membership::In(network) => {
            let role = network.role(&machine.machine);
            machine.is_online && !matches!(role, Some(Role::Viewer | Role::Arbiter))
        }
        Membership::Unknown | Membership::Alone => false,
    })
}

/// This machine, or another one if this one only shows chats.
pub fn default_machine(chats: &Chats) -> Option<&MachineSummary> {
    let own = running_machines(chats).find(|machine| machine.is_this_machine);
    own.or_else(|| running_machines(chats).next())
}

pub fn now() -> Timestamp {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since_1970.as_millis().try_into().unwrap_or(u64::MAX))
}

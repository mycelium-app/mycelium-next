//! The servers of Workspaces that the window talks to: one for the records, and the
//! one on the machine of each folder it shows.

use std::{
    collections::HashMap,
    mem,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{Context, Entity, EventEmitter, Task};
use runtime_client::channel::{Channel, Heard};
use runtime_protocol::{
    app,
    command::MachineSummary,
    id::{AppId, ChatId, GroupId, MachineId, Timestamp},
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
    is_connected: bool,
    servers: HashMap<On, Server>,
    last_request: u64,
    home: Option<On>,
    records: Records,
    is_in_reach: bool,
}

struct Server {
    channel: Channel,
    /// Keeps the channel open. Nothing is heard from it once this is dropped.
    _line: Task<()>,
    link: Link,
    waiting: HashMap<u64, oneshot::Sender<Asked>>,
}

enum Link {
    /// These go out once the channel is open.
    Opening(Vec<FromWindow>),
    Open,
    /// It is tried again after a while, or at the next request.
    Lost,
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
        cx.subscribe(&chats, |this, _, event: &app::Event, _| {
            for server in this.servers.values() {
                server.channel.receive(event);
            }
        })
        .detach();
        Self {
            chats,
            is_connected: false,
            servers: HashMap::new(),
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
        let home = self.home.as_ref().and_then(|on| self.servers.get(on));
        home.is_some_and(|server| !matches!(server.link, Link::Lost))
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

    /// The error is for a person to read. A lost server is tried again at once.
    pub fn ask(
        &mut self,
        on: On,
        request: Request,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = Asked> + use<> {
        let (sender, answer) = oneshot::channel();
        if self.is_connected {
            let server = self.server(&on, cx);
            if matches!(server.link, Link::Lost) {
                server.link = Link::Opening(Vec::new());
                server.channel.try_now();
                self.follow_records(on.clone(), cx);
            }

            self.last_request += 1;
            let id = self.last_request;
            let message = FromWindow { id, request };
            let server = self.server(&on, cx);
            server.waiting.insert(id, sender);
            match &mut server.link {
                Link::Opening(held) => held.push(message),
                Link::Open | Link::Lost => server.channel.send(&message),
            }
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
        let chats = &self.chats;
        self.servers.entry(on.clone()).or_insert_with(|| {
            let connection = chats.read(cx).connection().clone();
            let (mut channel, line) = Channel::new(connection, AppId::new(APP));
            channel.try_machines(vec![on.clone()]);
            let on = on.clone();
            let line = cx.spawn(async move |this, cx| {
                let executor = cx.background_executor().clone();
                let hear = |heard| {
                    let _ = this.update(cx, |this, cx| this.hear(&on, heard, cx));
                };
                line.keep_open(|time| executor.timer(time), hear).await;
            });
            Server {
                channel,
                _line: line,
                link: Link::Opening(Vec::new()),
                waiting: HashMap::new(),
            }
        })
    }

    fn hear(&mut self, on: &On, heard: Heard, cx: &mut Context<Self>) {
        match heard {
            Heard::Opened => self.opened(on, cx),
            Heard::Said(message) => match message.read::<ToWindow>() {
                Ok(message) => self.take(on.clone(), message, cx),
                Err(error) => log::warn!("A message of the server cannot be read: {error}"),
            },
            Heard::Lost(reason) => self.lose(on, reason.as_deref().unwrap_or(LOST), cx),
        }
    }

    fn opened(&mut self, on: &On, cx: &mut Context<Self>) {
        let Some(server) = self.servers.get_mut(on) else {
            return;
        };

        match mem::replace(&mut server.link, Link::Open) {
            Link::Opening(held) => {
                for message in held {
                    server.channel.send(&message);
                }
            }
            Link::Open | Link::Lost => self.follow_records(on.clone(), cx),
        }
    }

    /// Only the server with the records is tried again without being asked.
    fn lose(&mut self, on: &On, reason: &str, cx: &mut Context<Self>) {
        let Some(server) = self.servers.get_mut(on) else {
            return;
        };

        server.link = Link::Lost;
        for (_, waiting) in server.waiting.drain() {
            let _ = waiting.send(Err(reason.to_owned()));
        }

        cx.emit(Said::Lost(on.clone()));
        if self.home.as_ref() == Some(on) {
            self.is_in_reach = false;
            self.find_home(cx);
        } else {
            self.servers.remove(on);
        }

        cx.notify();
    }

    fn follow_runtime(&mut self, cx: &mut Context<Self>) {
        let is_connected = *self.chats.read(cx).link() == RuntimeLink::Connected;
        if is_connected != self.is_connected {
            self.is_connected = is_connected;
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
        if let Some(known) = &self.home {
            let server = self.servers.get(known);
            let is_lost = server.is_none_or(|server| matches!(server.link, Link::Lost));
            if *known == home || (known.is_some() == home.is_some() && !is_lost) {
                return;
            }

            if is_lost {
                self.servers.remove(known);
            }
        }

        self.home = Some(home.clone());
        self.follow_records(home, cx);
    }

    fn follow_records(&mut self, home: On, cx: &mut Context<Self>) {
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

    fn take(&mut self, on: On, message: ToWindow, cx: &mut Context<Self>) {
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

/// The machine that the app is connected to, or another one if that one only shows chats.
pub fn default_machine(chats: &Chats) -> Option<&MachineSummary> {
    let own = running_machines(chats).find(|known| Some(&known.machine) == chats.answers());
    own.or_else(|| running_machines(chats).next())
}

pub fn now() -> Timestamp {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since_1970.as_millis().try_into().unwrap_or(u64::MAX))
}

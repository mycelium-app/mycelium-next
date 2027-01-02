//! A Runtime in memory, for the tests of an app's server.

mod store;

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{
        self, Address, ChannelId, Event, Kind, NetworkIdentity, OpenedBy, Record, Started, Terminal,
    },
    command::{Command, CommandError, ErrorReason, FromServer, Reply},
    id::{AppId, ChatId, GroupId, MachineId},
    mcp::{self, Secret},
    mycelium::{self, Part, Question, Reading},
    raw::RawJson,
    settings::{self, Group, GroupPolicy, LimitChoices, PlaceChoice, Role, SettingId},
    signed_call::{self, Origin, PrivateKey, audience_of},
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

use super::{
    Caller, Delivery, FromMycelium, RequestError, Runtime, Shared, ToolError, ToolOutput, lock,
    tools::{ASK_FIRST_KEY, MCP_VERSION, NOTE_KEY, now},
};
use crate::desktop::{Desktop, Served};
use store::{Query, Store};

/// The published example of RFC 8037, so it protects nothing.
const PRIVATE_KEY: &str =
    r#"{"kty":"OKP","crv":"Ed25519","d":"nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A"}"#;
const NETWORK: &str = "harbour";
const LONGEST_MESSAGE: usize = 1024 * 1024;
const LONGEST_NOTE: usize = 200;
const ANSWER_WITHIN: Duration = Duration::from_secs(45);
const PART_OF_MYCELIUM: usize = 64 * 1024;
const SHELL: &str = "/bin/sh";
const MACHINE_LOST: &str = "The connection to the other machine was lost";
const SERVER_STOPPED: &str = "The app's server stopped";

type Answer = Result<Reply, CommandError>;
type Answerer = Arc<dyn Fn(&MachineId, &Command) -> Answer + Send + Sync>;
type OfMycelium = Arc<dyn Fn(&Reading) -> FromMycelium<Vec<u8>> + Send + Sync>;
type Messages = mpsc::UnboundedReceiver<FromServer>;

/// A Runtime in memory: one network with its groups, and on each machine the
/// servers and windows that the test starts there. Clones share it.
///
/// It has the store, the channels, `prepare_terminal` without a sandbox,
/// `read_settings`, `follow_network` and what an app imports from Mycelium. Every
/// other command goes to [`PretendRuntime::answer_with`]. Everything a command
/// causes has been sent when its answer arrives. It does not close a channel whose
/// reader is slow.
#[derive(Clone)]
pub struct PretendRuntime(Arc<Mutex<State>>);

/// A network without machines, and with No Group only.
pub fn pretend() -> PretendRuntime {
    let runtime = PretendRuntime(Arc::default());
    runtime.set_group(None, group("No Group", []));
    runtime
}

/// A group without limits of its own, for [`PretendRuntime::set_group`].
pub fn group<'a>(name: &str, machines: impl IntoIterator<Item = &'a MachineId>) -> Group {
    Group {
        name: name.to_owned(),
        icon: "home".to_owned(),
        colour: "green".to_owned(),
        machines: machines.into_iter().cloned().collect(),
        move_when_offline: true,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

#[derive(Default)]
struct State {
    machines: BTreeMap<MachineId, Machine>,
    groups: BTreeMap<Option<GroupId>, Group>,
    store: Store,
    connections: BTreeMap<u64, Connection>,
    last_connection: u64,
    channels: BTreeMap<ChannelId, End>,
    last_channel: u64,
    folders: BTreeMap<(MachineId, ChatId), String>,
    answerer: Option<Answerer>,
    desktops: Option<mpsc::UnboundedSender<Served>>,
    mycelium: Option<OfMycelium>,
}

struct Machine {
    role: Role,
    in_network: bool,
    /// What it still knows while it is cut off.
    last_copy: Option<LastCopy>,
    /// What its servers followed, also those that have stopped.
    followed: BTreeMap<AppId, Vec<Query>>,
    next_write_is_unsure: bool,
}

struct LastCopy {
    store: Store,
    groups: BTreeMap<Option<GroupId>, Group>,
}

struct Connection {
    kind: ConnectionKind,
    machine: MachineId,
    delivery: Delivery,
    follows_network: bool,
    follows: Vec<Query>,
    /// The records it was last told about.
    known: BTreeMap<Address, Record>,
}

#[derive(Clone, PartialEq)]
enum ConnectionKind {
    Server(AppId),
    Window,
    Phone(MachineId),
    Mcp,
}

/// One end of a channel, by the ID that its connection has for it.
struct End {
    connection: u64,
    other: ChannelId,
}

#[derive(Clone)]
pub(super) struct Link {
    runtime: PretendRuntime,
    connection: u64,
}

impl PretendRuntime {
    /// Adds a machine to the network, and to No Group.
    pub fn add_machine(&self, name: &str, role: Role) -> MachineId {
        let machine = MachineId::new(name);
        let mut state = lock(&self.0);
        let added = Machine {
            role,
            in_network: true,
            last_copy: None,
            followed: BTreeMap::new(),
            next_write_is_unsure: false,
        };
        state.machines.insert(machine.clone(), added);
        if let Some(no_group) = state.groups.get_mut(&None) {
            no_group.machines.insert(machine.clone());
        }

        state.report_network();
        machine
    }

    /// Adds or replaces a group. `None` is No Group.
    pub fn set_group(&self, id: Option<GroupId>, group: Group) {
        let mut state = lock(&self.0);
        state.groups.insert(id, group);
        state.report_records();
        state.report_network();
    }

    /// Removes a group and its records.
    pub fn remove_group(&self, id: GroupId) {
        let mut state = lock(&self.0);
        state.groups.remove(&Some(id));
        state.store.remove_group(id);
        state.report_records();
        state.report_network();
    }

    /// Starts an app's server on a machine, and stops the one before it. The first
    /// message is [`Event::Started`].
    pub fn start_server(
        &self,
        app: &AppId,
        machine: &MachineId,
    ) -> (Runtime, mpsc::UnboundedReceiver<FromServer>) {
        self.stop_server(app, machine);
        let started = self.connect(ConnectionKind::Server(app.clone()), machine);
        let state = lock(&self.0);
        let role = state.machine(machine).role;
        assert!(
            matches!(role, Role::ControlPlane | Role::Worker),
            "no app runs on an arbiter or a viewer"
        );
        let server = started.0.connection_id();
        state.report_start(server);
        if state.is_cut_off(machine) {
            state.deliver(server, FromServer::App(Event::StoreInReach(false)));
        }

        started
    }

    /// As when Runtime stops: the receiver ends and every request fails.
    pub fn stop_server(&self, app: &AppId, machine: &MachineId) {
        let mut state = lock(&self.0);
        if let Some(server) = state.server(app, machine) {
            state.disconnect(server);
        }
    }

    /// The connection of a window on a machine, to open channels with.
    pub fn open_window(
        &self,
        machine: &MachineId,
    ) -> (Runtime, mpsc::UnboundedReceiver<FromServer>) {
        self.connect(ConnectionKind::Window, machine)
    }

    /// The connection of the app of a phone to the machine `through`.
    pub fn open_phone(
        &self,
        phone: &MachineId,
        through: &MachineId,
    ) -> (Runtime, mpsc::UnboundedReceiver<FromServer>) {
        self.connect(ConnectionKind::Phone(phone.clone()), through)
    }

    /// The machine reaches no other one: nobody there can write or hears of
    /// changes to the network, and channels to other machines close.
    pub fn cut_off(&self, machine: &MachineId) {
        let mut state = lock(&self.0);
        if state.is_cut_off(machine) {
            return;
        }

        let copy = LastCopy {
            store: state.store.clone(),
            groups: state.groups.clone(),
        };
        state.machine_mut(machine).last_copy = Some(copy);
        state.close_channels_between_machines(machine);
        state.tell_servers(machine, &Event::StoreInReach(false));
    }

    /// Ends [`PretendRuntime::cut_off`], and reports what changed meanwhile.
    pub fn reconnect(&self, machine: &MachineId) {
        let mut state = lock(&self.0);
        let Some(copy) = state.machine_mut(machine).last_copy.take() else {
            return;
        };
        state.tell_servers(machine, &Event::StoreInReach(true));
        state.report_records();
        if copy.groups != state.groups {
            state.report_network_to(machine);
        }
    }

    /// The next write from this machine is made, but answered with
    /// [`ErrorReason::Unsure`]. One that is refused does not count.
    pub fn leave_next_write_unsure(&self, machine: &MachineId) {
        lock(&self.0).machine_mut(machine).next_write_is_unsure = true;
    }

    /// Takes the machine out of the network, or back in. Its servers get
    /// [`Event::Started`] again, and follow nothing any more.
    pub fn set_in_network(&self, machine: &MachineId, in_network: bool) {
        let mut state = lock(&self.0);
        if state.machine(machine).in_network == in_network {
            return;
        }

        let changed = state.machine_mut(machine);
        changed.in_network = in_network;
        changed.followed.clear();
        state.close_channels_between_machines(machine);
        for server in state.servers_of(machine) {
            if let Some(server) = state.connections.get_mut(&server) {
                server.follows.clear();
                server.known.clear();
            }

            state.report_start(server);
        }

        state.report_network();
    }

    /// Gives a chat its folder on a machine, where `prepare_terminal` runs programs
    /// with the environment of the test.
    ///
    /// Panics if the path is not text.
    pub fn set_folder(&self, chat: ChatId, machine: &MachineId, folder: &Path) {
        let folder = folder.to_str().expect("the path is text").to_owned();
        lock(&self.0)
            .folders
            .insert((machine.clone(), chat), folder);
    }

    /// Answers the commands that this Runtime does not know itself, such as those
    /// about chats. The function gets the machine that asked. It may use this
    /// Runtime, for example to send a message.
    pub fn answer_with(
        &self,
        answer: impl Fn(&MachineId, &Command) -> Result<Reply, CommandError> + Send + Sync + 'static,
    ) {
        lock(&self.0).answerer = Some(Arc::new(answer));
    }

    /// What a server reads from Mycelium. Before this, nobody is signed in to it. While
    /// somebody is, a group that is missing here is made on the machine that asks.
    pub fn answer_mycelium_with(
        &self,
        answer: impl Fn(&Reading) -> FromMycelium<Vec<u8>> + Send + Sync + 'static,
    ) {
        lock(&self.0).mycelium = Some(Arc::new(answer));
    }

    /// The desktops that servers open from now on, for the test to play. Before that none
    /// can be opened. Programs find the desktop of their chat until the receiver is dropped.
    pub fn serve_desktops(&self) -> mpsc::UnboundedReceiver<Served> {
        let (desktops, opened) = mpsc::unbounded_channel();
        lock(&self.0).desktops = Some(desktops);
        opened
    }

    /// Sends a message to an app's server, such as a change to a chat it follows.
    pub fn send(&self, app: &AppId, machine: &MachineId, message: FromServer) {
        let state = lock(&self.0);
        let server = state.server(app, machine).expect("the server was started");
        state.deliver(server, message);
    }

    /// Calls a tool as an agent does, on the server of `machine`, and answers what
    /// Runtime would get. It does not apply the rules of the caller's group, and
    /// asks nobody: a test repeats the call with [`Caller::approved`].
    ///
    /// Panics if `machine` is not a control plane node, because Runtime calls tools
    /// only there. Panics too if the server lists a tool that Runtime would not
    /// offer, or gives a note that it would not show.
    pub async fn call_tool(
        &self,
        app: &AppId,
        machine: &MachineId,
        caller: Caller,
        tool: &str,
        arguments: Value,
    ) -> Result<ToolOutput, ToolError> {
        let role = lock(&self.0).machine(machine).role;
        assert!(
            role == Role::ControlPlane,
            "Runtime calls tools only on a control plane node, and {machine} is none"
        );
        let mut agent = self.open_tools(app, machine).await;
        let listed = agent.request("tools/list", json!({})).await;
        let listed = listed.map_err(ToolError::Failed)?;
        listed["tools"]
            .as_array()
            .expect("a server answers with a list of tools")
            .iter()
            .for_each(assert_can_be_offered);

        let params = json!({
            "name": tool,
            "arguments": arguments,
            "_meta": { (signed_call::KEY): sign_call(app, &caller, tool, &arguments) },
        });
        let result = agent.request("tools/call", params).await;
        read_output(&result.map_err(ToolError::Failed)?)
    }

    pub async fn open_tools(&self, app: &AppId, machine: &MachineId) -> Agent {
        let (runtime, messages) = self.connect(ConnectionKind::Mcp, machine);
        let opened = runtime.request(Command::App(app::Command::OpenChannel {
            app: app.clone(),
            machine: None,
        }));
        let Ok(Reply::App(app::Reply::ChannelOpened { channel })) = opened.await else {
            panic!("the server of {app} was not started on {machine}");
        };
        let mut agent = Agent {
            runtime,
            messages,
            channel,
            last_id: 0,
        };
        let hello = json!({
            "protocolVersion": MCP_VERSION,
            "capabilities": {},
            "clientInfo": { "name": "mycelium-runtime", "version": "0" },
        });
        let introduced = agent.request("initialize", hello).await;
        introduced.expect("a server answers initialize");
        agent
            .send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        agent
    }

    fn connect(&self, kind: ConnectionKind, machine: &MachineId) -> (Runtime, Messages) {
        let (messages, received) = mpsc::unbounded_channel();
        let shared = Arc::<Shared>::default();
        let mut state = lock(&self.0);
        assert!(state.machines.contains_key(machine), "add {machine} first");
        state.last_connection += 1;
        let connection = state.last_connection;
        let connected = Connection {
            kind,
            machine: machine.clone(),
            delivery: Delivery {
                shared: shared.clone(),
                messages,
            },
            follows_network: false,
            follows: Vec::new(),
            known: BTreeMap::new(),
        };
        state.connections.insert(connection, connected);
        let link = Link {
            runtime: self.clone(),
            connection,
        };

        (
            Runtime {
                link: super::Link::Pretend(link),
                shared,
            },
            received,
        )
    }
}

impl Runtime {
    fn connection_id(&self) -> u64 {
        match &self.link {
            super::Link::Pretend(link) => link.connection,
            super::Link::Client(_) => unreachable!("a pretended Runtime made this connection"),
        }
    }
}

impl Link {
    pub(super) fn desktop(&self, chat: ChatId) -> Result<Desktop, RequestError> {
        let state = lock(&self.runtime.0);
        if !state.connections.contains_key(&self.connection) {
            return Err(RequestError::Disconnected);
        }

        let (desktop, served) = Desktop::new(chat);
        let desktops = state.desktops.as_ref();
        if desktops.is_none_or(|desktops| desktops.send(served).is_err()) {
            let refused = refusal(ErrorReason::NotAllowed, "This chat has no desktop");
            return Err(RequestError::Refused(refused));
        }

        Ok(desktop)
    }

    pub(super) fn request(&self, command: Command) -> Result<Reply, RequestError> {
        let mut state = lock(&self.runtime.0);
        let connection = state.connections.get(&self.connection);
        let connection = connection.ok_or(RequestError::Disconnected)?;
        let is_person = matches!(
            connection.kind,
            ConnectionKind::Window | ConnectionKind::Phone(_)
        );
        if !is_person && only_for_people(&command) {
            let refused = refusal(ErrorReason::NotAllowed, "Only a person can do this");
            return Err(RequestError::Refused(refused));
        }

        let machine = connection.machine.clone();
        let answer = match command {
            Command::App(command) => state.answer_app(self.connection, command),
            Command::ReadSettings => Ok(state.settings(&machine)),
            Command::FollowNetwork => {
                state.connection_mut(self.connection).follows_network = true;
                Ok(Reply::Done)
            }
            command => {
                let answerer = state.answerer.clone();
                drop(state);
                answerer.map_or_else(
                    || {
                        let message = format!("Give answer_with an answer to {command:?}");
                        Err(refusal(ErrorReason::Internal, &message))
                    },
                    |answerer| answerer(&machine, &command),
                )
            }
        };
        answer.map_err(RequestError::Refused)
    }
}

impl State {
    fn machine(&self, machine: &MachineId) -> &Machine {
        self.machines.get(machine).expect("the machine was added")
    }

    fn machine_mut(&mut self, machine: &MachineId) -> &mut Machine {
        self.machines
            .get_mut(machine)
            .expect("the machine was added")
    }

    fn connection_mut(&mut self, connection: u64) -> &mut Connection {
        self.connections
            .get_mut(&connection)
            .expect("a request comes from an open connection")
    }

    /// As the machine knows them.
    fn groups_of(&self, machine: &MachineId) -> &BTreeMap<Option<GroupId>, Group> {
        let copy = self.machine(machine).last_copy.as_ref();
        copy.map_or(&self.groups, |copy| &copy.groups)
    }

    fn is_cut_off(&self, machine: &MachineId) -> bool {
        self.machine(machine).last_copy.is_some()
    }

    fn server(&self, app: &AppId, machine: &MachineId) -> Option<u64> {
        let kind = ConnectionKind::Server(app.clone());
        self.connections
            .iter()
            .find(|(_, connection)| connection.kind == kind && connection.machine == *machine)
            .map(|(id, _)| *id)
    }

    fn servers_of(&self, machine: &MachineId) -> Vec<u64> {
        self.connections
            .iter()
            .filter(|(_, connection)| {
                matches!(connection.kind, ConnectionKind::Server(_))
                    && connection.machine == *machine
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn deliver(&self, connection: u64, message: FromServer) {
        if let Some(connection) = self.connections.get(&connection) {
            connection.delivery.deliver(message);
        }
    }

    fn tell_servers(&self, machine: &MachineId, event: &Event) {
        for server in self.servers_of(machine) {
            self.deliver(server, FromServer::App(event.clone()));
        }
    }

    fn report_start(&self, connection: u64) {
        let Some(server) = self.connections.get(&connection) else {
            return;
        };
        let ConnectionKind::Server(app) = &server.kind else {
            return;
        };
        let network = self
            .machine(&server.machine)
            .in_network
            .then(|| NetworkIdentity {
                id: NETWORK.to_owned(),
                machine: server.machine.clone(),
                key: private_key().public_jwk(),
            });
        let started = Started {
            app: app.clone(),
            network,
        };
        self.deliver(connection, FromServer::App(Event::Started(started)));
    }

    fn report_network(&self) {
        for machine in self.machines.keys() {
            if !self.is_cut_off(machine) {
                self.report_network_to(machine);
            }
        }
    }

    fn report_network_to(&self, machine: &MachineId) {
        for (id, connection) in &self.connections {
            if connection.follows_network && connection.machine == *machine {
                self.deliver(*id, FromServer::NetworkChanged);
            }
        }
    }

    fn settings(&self, machine: &MachineId) -> Reply {
        let settings = self.groups_of(machine).iter().map(|(id, group)| {
            let group = RawJson::of(group).expect("a group is always valid JSON");
            (SettingId::Group(*id), group)
        });
        let machines = self.machines.iter().map(|(id, machine)| {
            let machine = settings::Machine {
                name: id.to_string(),
                role: machine.role,
                can_change_settings: machine.role == Role::ControlPlane,
                vnc: false,
            };
            let machine = RawJson::of(&machine).expect("a machine is always valid JSON");
            (SettingId::Machine(id.clone()), machine)
        });
        Reply::Settings(settings.chain(machines).collect())
    }

    fn disconnect(&mut self, connection: u64) {
        let channels: Vec<_> = self
            .channels
            .iter()
            .filter(|(_, end)| end.connection == connection)
            .map(|(channel, _)| *channel)
            .collect();
        self.connections.remove(&connection);
        for channel in channels {
            self.close(channel, Some(SERVER_STOPPED));
        }
    }

    fn close_channels_between_machines(&mut self, machine: &MachineId) {
        let machine_of = |end: &End| {
            let connection = self.connections.get(&end.connection);
            connection.map(|connection| &connection.machine)
        };
        let lost: Vec<_> = self
            .channels
            .iter()
            .filter(|(_, end)| {
                let other = self.channels.get(&end.other).and_then(machine_of);
                machine_of(end) == Some(machine) && other != Some(machine)
            })
            .map(|(channel, _)| *channel)
            .collect();
        for channel in lost {
            self.report_closed(channel, Some(MACHINE_LOST));
            self.close(channel, Some(MACHINE_LOST));
        }
    }

    /// Closes both ends and tells the other one.
    fn close(&mut self, channel: ChannelId, reason: Option<&str>) {
        if let Some(end) = self.channels.remove(&channel) {
            self.report_closed(end.other, reason);
            self.channels.remove(&end.other);
        }
    }

    fn report_closed(&self, channel: ChannelId, reason: Option<&str>) {
        if let Some(end) = self.channels.get(&channel) {
            let closed = Event::ChannelClosed {
                channel,
                reason: reason.map(str::to_owned),
            };
            self.deliver(end.connection, FromServer::App(closed));
        }
    }

    fn answer_app(&mut self, connection: u64, command: app::Command) -> Answer {
        match command {
            app::Command::OpenChannel { app, machine } => {
                self.open_channel(connection, &app, machine)
            }
            app::Command::Send { channel, message } => self.send(connection, channel, message),
            app::Command::CloseChannel { channel } => {
                self.own_end(connection, channel)?;
                self.close(channel, None);
                Ok(Reply::Done)
            }
            app::Command::PrepareTerminal { chat, command } => {
                self.prepare_terminal(connection, chat, command)
            }
            app::Command::Mycelium { channel, question } => {
                self.answer_mycelium(connection, channel, question)
            }
            command => self.answer_store(connection, command),
        }
    }

    fn answer_mycelium(
        &mut self,
        connection: u64,
        channel: ChannelId,
        question: Question,
    ) -> Answer {
        let window = self.own_end(connection, channel)?.other;
        let here = self.connection_mut(connection).machine.clone();
        let asking = self.channels.get(&window).map(|end| end.connection);
        let asking = asking.and_then(|asking| self.connections.get(&asking));
        let is_window_here = asking
            .is_some_and(|asking| asking.kind == ConnectionKind::Window && asking.machine == here);
        if !is_window_here {
            let message = "Only a window on the machine that is signed in to Mycelium can import";
            return Err(refusal(ErrorReason::NotAllowed, message));
        }

        let answer = match (self.mycelium.clone(), question) {
            (None, _) => mycelium::Answer::SignedOut,
            (Some(answer), Question::Read { reading, from }) => match answer(&reading) {
                FromMycelium::Gave(bytes) => {
                    let from = usize::try_from(from).unwrap_or(usize::MAX).min(bytes.len());
                    let to = bytes.len().min(from + PART_OF_MYCELIUM);
                    mycelium::Answer::Part(Part {
                        data: STANDARD.encode(&bytes[from..to]),
                        total: bytes.len() as u64,
                    })
                }
                FromMycelium::SignedOut => mycelium::Answer::SignedOut,
                FromMycelium::TooOld => mycelium::Answer::MyceliumIsTooOld,
            },
            (Some(_), Question::MakeGroup { group: id }) => {
                let made = self.groups.entry(Some(id));
                made.or_insert_with(|| group("From Mycelium", [&here]));
                self.report_network();
                mycelium::Answer::GroupIsHere
            }
        };
        Ok(Reply::App(app::Reply::Mycelium(answer)))
    }

    fn prepare_terminal(
        &mut self,
        connection: u64,
        chat: ChatId,
        command: Option<Vec<String>>,
    ) -> Answer {
        let asking = self.connection_mut(connection);
        if !matches!(asking.kind, ConnectionKind::Server(_)) {
            let message = "Only an app's server can run programs for a chat";
            return Err(refusal(ErrorReason::NotAllowed, message));
        }

        let place = (asking.machine.clone(), chat);
        let Some(folder) = self.folders.get(&place) else {
            let message = "This machine has no such chat with a folder";
            return Err(refusal(ErrorReason::ChatNotFound, message));
        };
        let mut command = command
            .unwrap_or_else(|| vec![SHELL.to_owned()])
            .into_iter();
        let Some(program) = command.next() else {
            let message = "The command needs a program";
            return Err(refusal(ErrorReason::InvalidRequest, message));
        };
        let environment = env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        });
        let mut environment: BTreeMap<_, _> = environment.collect();
        let desktops = self.desktops.as_ref();
        if desktops.is_some_and(|desktops| !desktops.is_closed()) {
            environment.insert("WAYLAND_DISPLAY".to_owned(), format!("/run/{chat}.wl"));
        }

        Ok(Reply::App(app::Reply::Terminal(Terminal {
            program,
            arguments: command.collect(),
            environment,
            folder: folder.clone(),
        })))
    }

    fn open_channel(&mut self, connection: u64, app: &AppId, machine: Option<MachineId>) -> Answer {
        let Connection {
            kind,
            machine: here,
            ..
        } = self.connection_mut(connection);
        let (kind, here) = (kind.clone(), here.clone());
        if let ConnectionKind::Server(own) = &kind
            && own != app
        {
            let message = "A server reaches only its own app";
            return Err(refusal(ErrorReason::NotAllowed, message));
        }

        let there = machine.unwrap_or_else(|| here.clone());
        let is_in_reach = |machine: &MachineId| {
            let machine = self.machines.get(machine);
            machine.is_some_and(|machine| machine.in_network && machine.last_copy.is_none())
        };
        let server = self.server(app, &there);
        let server = server.filter(|_| here == there || is_in_reach(&here) && is_in_reach(&there));
        let Some(server) = server else {
            let message = format!("{there} is offline, or {app} does not run there");
            return Err(refusal(ErrorReason::Unavailable, &message));
        };

        let (own, other) = (
            ChannelId(self.last_channel + 1),
            ChannelId(self.last_channel + 2),
        );
        self.last_channel += 2;
        let ends = [(own, connection, other), (other, server, own)];
        for (channel, connection, other) in ends {
            self.channels.insert(channel, End { connection, other });
        }

        let by = match kind {
            ConnectionKind::Server(_) => OpenedBy::Server(here),
            ConnectionKind::Window => {
                let in_network = self.machine(&here).in_network;
                OpenedBy::Window(in_network.then_some(here))
            }
            ConnectionKind::Phone(phone) => OpenedBy::Phone {
                phone,
                through: here,
            },
            ConnectionKind::Mcp => OpenedBy::Mcp,
        };
        let opened = Event::ChannelOpened { channel: other, by };
        self.deliver(server, FromServer::App(opened));

        Ok(Reply::App(app::Reply::ChannelOpened { channel: own }))
    }

    fn send(&mut self, connection: u64, channel: ChannelId, message: RawJson) -> Answer {
        let other = self.own_end(connection, channel)?.other;
        if message.as_str().len() > LONGEST_MESSAGE {
            let message = "A message can have at most 1 MiB";
            return Err(refusal(ErrorReason::TooLarge, message));
        }

        if let Some(end) = self.channels.get(&other) {
            let message = Event::Message {
                channel: other,
                message,
            };
            self.deliver(end.connection, FromServer::App(message));
        }

        Ok(Reply::Done)
    }

    fn own_end(&self, connection: u64, channel: ChannelId) -> Result<&End, CommandError> {
        let end = self.channels.get(&channel);
        end.filter(|end| end.connection == connection)
            .ok_or_else(|| refusal(ErrorReason::InvalidRequest, "This channel is not open"))
    }
}

/// An agent's side of a channel that speaks MCP.
pub struct Agent {
    runtime: Runtime,
    messages: Messages,
    channel: ChannelId,
    last_id: u64,
}

impl Agent {
    /// The result, or the message of the error.
    pub async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.begin(method, params).await;
        let answer = timeout(ANSWER_WITHIN, self.answer_to(id)).await;
        let answer =
            answer.map_err(|_| "The tool did not answer within 45 seconds".to_owned())??;
        match answer["error"]["message"].as_str() {
            Some(message) => Err(message.to_owned()),
            None => Ok(answer["result"].clone()),
        }
    }

    /// Sends a request without waiting for its answer, and returns its ID.
    pub(super) async fn begin(&mut self, method: &str, params: Value) -> u64 {
        self.last_id += 1;
        let id = self.last_id;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        id
    }

    async fn send(&self, message: Value) {
        let message = RawJson::of(&message).expect("a JSON value is always valid JSON");
        let channel = self.channel;
        let sent = self
            .runtime
            .request(Command::App(app::Command::Send { channel, message }));
        let _ = sent.await;
    }

    async fn answer_to(&mut self, id: u64) -> Result<Value, String> {
        while let Some(message) = self.messages.recv().await {
            match message {
                FromServer::App(Event::Message { message, .. }) => {
                    let message: Value = message.read().expect("a message is valid JSON");
                    if message["id"] == id {
                        return Ok(message);
                    }
                }
                FromServer::App(Event::ChannelClosed { reason, .. }) => {
                    return Err(reason.unwrap_or_else(|| "The channel was closed".to_owned()));
                }
                _ => {}
            }
        }

        Err("The channel was closed".to_owned())
    }
}

impl Drop for Agent {
    fn drop(&mut self) {
        if let super::Link::Pretend(link) = &self.runtime.link {
            let mut state = lock(&link.runtime.0);
            state.close(self.channel, None);
            state.connections.remove(&link.connection);
        }
    }
}

fn private_key() -> PrivateKey {
    PrivateKey::from_jwk(&Secret::new(PRIVATE_KEY)).expect("this is a private key")
}

pub(super) fn sign_call(app: &AppId, caller: &Caller, tool: &str, arguments: &Value) -> String {
    let arguments = RawJson::of(arguments).expect("a JSON value is always valid JSON");
    let call = signed_call::Call {
        network: NETWORK,
        audience: &audience_of(app),
        tool,
        arguments: Some(&arguments),
    };
    let origin = Origin {
        chat: caller.chat.to_string(),
        group: caller.group.map(|group| group.to_string()),
        agent: caller.agent.clone(),
        approved: caller.approved,
    };
    private_key()
        .sign(&call, &origin, now())
        .expect("the arguments can be signed")
}

fn assert_can_be_offered(tool: &Value) {
    let name = tool["name"].as_str().unwrap_or_default();
    let allowed = |letter: char| matches!(letter, 'a'..='z' | '0'..='9' | '_');
    assert!(
        (1..=40).contains(&name.len()) && name.chars().all(allowed),
        "a tool's name has 1 to 40 lower-case letters, digits and _, not {name:?}"
    );
    let kind = serde_json::from_value::<Kind>(tool["_meta"][Kind::KEY].clone());
    assert!(
        kind.is_ok_and(|kind| kind != Kind::Unknown),
        "{name} has no kind, so every group would deny it"
    );
    assert!(
        tool["inputSchema"]["type"] == "object",
        "the arguments of {name} need a JSON Schema of an object"
    );
}

fn read_output(result: &Value) -> Result<ToolOutput, ToolError> {
    if result["_meta"][ASK_FIRST_KEY] == true {
        return Err(ToolError::AskFirst);
    }

    let text = result["content"][0]["text"].as_str();
    let text = text.unwrap_or_default().to_owned();
    if result["isError"] == true {
        return Err(ToolError::Failed(text));
    }

    let note = result["_meta"][NOTE_KEY].as_str().map(str::to_owned);
    if let Some(note) = &note {
        assert!(
            note.chars().count() <= LONGEST_NOTE && !note.contains(char::is_control),
            "a note is one line of at most {LONGEST_NOTE} characters, not {note:?}"
        );
    }

    let image = result["content"][1]["data"].as_str();
    let image = image.map(|image| STANDARD.decode(image).expect("an image is base64"));
    Ok(ToolOutput { text, image, note })
}

fn only_for_people(command: &Command) -> bool {
    match command {
        Command::ChangeSettings { .. }
        | Command::SetSecret(_)
        | Command::CreateNetwork { .. }
        | Command::Invite
        | Command::ConfirmMachine { .. }
        | Command::JoinNetwork { .. }
        | Command::ConfirmNetwork
        | Command::LeaveNetwork
        | Command::StartSignIn(_)
        | Command::SendSignInInput(_)
        | Command::CancelSignIn
        | Command::SignOut(_)
        | Command::Backup(_)
        | Command::ImportChats(_)
        | Command::Git(_)
        | Command::Bao(_)
        | Command::CloneAgain { .. }
        | Command::AnswerAgent { .. }
        | Command::SetPlace { .. }
        | Command::SetLimits { .. } => true,
        Command::Mcp(request) => !matches!(request, mcp::Request::ListCalls(_)),
        Command::StartChat(start) => {
            start.place != PlaceChoice::default()
                || start.limits != LimitChoices::default()
                || start.repository.is_some()
        }
        _ => false,
    }
}

fn refusal(reason: ErrorReason, message: &str) -> CommandError {
    CommandError {
        reason,
        message: message.to_owned(),
    }
}

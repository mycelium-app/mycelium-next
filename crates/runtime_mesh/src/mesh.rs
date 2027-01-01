use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use runtime_protocol::{
    command::{MachineLink, RelayStatus},
    id::MachineId,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};

use crate::{
    iroh::IrohTransport,
    join::{self, Invitation, JoinCode, JoinError, Joining, OpenInvitation},
    key::{RelayAddress, SecretKey},
    stream::{MAX_MESSAGE, Priority, Stream},
    transport::{Connection, Purpose, Transport},
};

/// How long nothing may arrive before a connection counts as lost.
pub(crate) const LOST_AFTER: Duration = Duration::from_secs(5);
/// How long connecting, and each step of greeting another machine, may take.
pub(crate) const GREETING_TIMEOUT: Duration = Duration::from_secs(10);
const GREETING: u8 = 1;
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(5);
/// A resting machine takes some seconds to start after the first call.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const WAITING_STREAMS: usize = 64;

#[derive(Clone, Debug)]
pub struct Settings {
    pub secret: SecretKey,
    /// Announce this machine on the local network and look for others there.
    pub local_discovery: bool,
}

/// What the ledger says about the network.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    /// The machines to stay connected to. Every other machine is refused. An
    /// ID that is not a key never connects.
    pub machines: BTreeSet<MachineId>,
    /// Those of `machines` that this one connects to only for [`Mesh::call`],
    /// because they rest while nobody uses them. They connect by themselves
    /// when they need to.
    pub called: BTreeSet<MachineId>,
    /// The network's own. Each machine waits at the first one that lets it in,
    /// and looks for the others at all of them.
    pub relays: Vec<RelayAddress>,
    /// Used only while none of `relays` answers. Empty switches them off. See
    /// [`public_relays`](crate::public_relays).
    pub public_relays: Vec<RelayAddress>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Direct,
    Relay,
}

/// The machines connected now. A machine that is not here cannot be reached.
pub type Links = BTreeMap<MachineId, Route>;

/// Machines that were removed from the network for good.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Removed {
    pub machines: BTreeSet<MachineId>,
    /// The state of the ledger that says so.
    pub at: u64,
}

/// The machines that said that this one was removed, each with the newest state of the
/// ledger that it named. See [`Mesh::set_removed`].
pub type Removals = BTreeMap<MachineId, u64>;

/// A stream another machine opened.
#[derive(Debug)]
pub struct Incoming {
    pub from: MachineId,
    pub name: String,
    pub stream: Stream,
}

#[derive(Debug, thiserror::Error)]
#[error("cannot open a network socket: {0}")]
pub struct StartError(pub(crate) io::Error);

#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("the machine is not connected")]
    NotConnected,
    #[error("a stream name has at most 255 bytes")]
    NameTooLong,
    #[error("a question has at most 256 MiB")]
    QuestionTooLong,
    #[error("the stream was cut off: {0}")]
    Lost(#[from] io::Error),
}

/// This machine's connections to the others. Dropping it closes them all.
pub struct Mesh {
    shared: Arc<Shared>,
    incoming: tokio::sync::Mutex<mpsc::Receiver<Incoming>>,
}

impl Mesh {
    /// Starts with an empty [`Network`], so nothing can connect yet.
    pub async fn start(settings: Settings) -> Result<Self, StartError> {
        let machine = settings.secret.machine();
        let (transport, arrivals) = IrohTransport::start(settings).await.map_err(StartError)?;

        Ok(Self::on(machine, Transport::Iroh(transport), arrivals))
    }

    pub(crate) fn on(
        machine: MachineId,
        transport: Transport,
        arrivals: mpsc::Receiver<Connection>,
    ) -> Self {
        let (incoming_sender, incoming) = mpsc::channel(WAITING_STREAMS);
        let shared = Arc::new(Shared {
            machine,
            transport,
            machines: Mutex::default(),
            dialling: watch::Sender::default(),
            links: watch::Sender::default(),
            removed: Mutex::default(),
            removals: watch::Sender::default(),
            invitation: Mutex::default(),
            incoming: incoming_sender,
            next_connection: AtomicU64::new(0),
            stop: CancellationToken::new(),
        });

        shared.run(shared.clone().greet_arrivals(arrivals));

        Self {
            shared,
            incoming: tokio::sync::Mutex::new(incoming),
        }
    }

    pub fn machine(&self) -> &MachineId {
        &self.shared.machine
    }

    /// Replaces the whole list. Connections to machines that are no longer on
    /// it are closed before this returns. The others stay as they are, also
    /// those through a relay that is no longer on it.
    pub fn set_network(&self, network: Network) {
        self.shared.set_network(network);
    }

    /// Who hears that it was removed, and [`Removed::at`], when it is turned away. Any other
    /// machine that is not on the list hears nothing. Call it before
    /// [`set_network`](Self::set_network), so that a machine hears it as it is cut off.
    pub fn set_removed(&self, removed: Removed) {
        *lock(&self.shared.removed) = removed;
    }

    /// Follows who said that this machine was removed, since it started. An older machine
    /// never says it.
    pub fn removals(&self) -> watch::Receiver<Removals> {
        self.shared.removals.subscribe()
    }

    /// Follows which machines are connected, and how. A loss that is repaired
    /// at once may not show here, only as an error on the streams.
    pub fn links(&self) -> watch::Receiver<Links> {
        self.shared.links.subscribe()
    }

    /// The connections as they are now, each with the latest estimate of the
    /// time there and back. One that is just being lost may be missing.
    pub fn machine_links(&self) -> Vec<MachineLink> {
        lock(&self.shared.machines)
            .iter()
            .filter_map(|(machine, state)| {
                let (relay, took) = state.held.as_ref()?.connection.measure()?;

                Some(MachineLink {
                    to: machine.clone(),
                    relay,
                    took_ms: took.as_millis().try_into().ok(),
                })
            })
            .collect()
    }

    /// The network's own relays in their order, and whether this machine
    /// reaches each. The one it waits at may have been silent for some seconds
    /// before that shows. The others are checked now, for up to five seconds.
    pub async fn relays(&self) -> Vec<RelayStatus> {
        self.shared.transport.relays().await
    }

    /// Connects to one of [`Network::called`], unless it is connected already.
    /// Fails if it does not answer within 30 seconds. Nothing keeps the
    /// connection afterwards: the other machine closes it to rest again.
    pub async fn call(&self, machine: &MachineId) -> Result<(), OpenError> {
        if !self.shared.is_listed(machine) {
            return Err(OpenError::NotConnected);
        }

        let _call = Call::begin(&self.shared, machine);
        let mut links = self.links();
        let connected = links.wait_for(|links| links.contains_key(machine));
        let connected = timeout(CALL_TIMEOUT, connected).await;

        match connected {
            Ok(Ok(_)) => Ok(()),
            _ => Err(OpenError::NotConnected),
        }
    }

    /// Tells the connections that this machine may have moved to another
    /// network. Only Android needs it, because programs cannot see that there.
    pub async fn network_changed(&self) {
        self.shared.transport.network_changed().await;
    }

    /// Fails at once if the machine is not connected.
    pub async fn open(
        &self,
        machine: &MachineId,
        name: &str,
        priority: Priority,
    ) -> Result<Stream, OpenError> {
        let length = u8::try_from(name.len()).map_err(|_| OpenError::NameTooLong)?;
        let connection = self
            .shared
            .connection(machine)
            .ok_or(OpenError::NotConnected)?;
        let mut stream = connection.open().await?;
        let header = [&[priority as u8, length], name.as_bytes()].concat();

        stream.send.set_priority(priority)?;
        stream.send.write_all(&header).await?;

        Ok(stream)
    }

    /// Sends a question on a stream of its own and waits for the answer, for as
    /// long as the machine stays connected. The other machine uses
    /// [`Stream::question`] and [`Stream::answer`].
    ///
    /// Dropping it cancels the question: a long answer on its way fails there.
    pub async fn ask(
        &self,
        machine: &MachineId,
        name: &str,
        priority: Priority,
        question: &[u8],
    ) -> Result<Vec<u8>, OpenError> {
        if question.len() > MAX_MESSAGE {
            return Err(OpenError::QuestionTooLong);
        }

        let mut stream = self.open(machine, name, priority).await?;
        let asked = stream.write_message(question).await;
        let answered = stream.read_message().await;

        match (asked, answered) {
            (_, Ok(answer)) => Ok(answer),
            (Err(error), _) | (_, Err(error)) => Err(error.into()),
        }
    }

    /// The next stream another machine opened. Safe to cancel.
    ///
    /// Streams wait while nobody calls this.
    pub async fn accept(&self) -> Incoming {
        let mut incoming = self.incoming.lock().await;

        loop {
            let next = incoming.recv().await;

            match next {
                Some(next) if self.shared.is_listed(&next.from) => return next,
                Some(_) => {}
                None => std::future::pending().await,
            }
        }
    }

    /// Lets a new machine ask to join, until the invitation is dropped. A
    /// second invitation replaces the first.
    pub fn invite(&self, relays: Vec<RelayAddress>) -> Invitation {
        let (open, invitation) = join::invite(self.shared.machine.clone(), relays);
        let ended = open.ended();
        let shared = self.shared.clone();

        self.shared.run(async move {
            ended
                .run_until_cancelled(shared.transport.announce_invitation())
                .await;
        });

        *lock(&self.shared.invitation) = Some(open);

        invitation
    }

    /// Finds the machine that made the code and exchanges keys with it.
    ///
    /// The other side sees `name`, cut to 60 characters, before anybody
    /// confirms. It changes nothing on this machine: after both sides confirm, the
    /// caller puts the other machine and the code's relays on the list.
    pub async fn join(&self, code: &JoinCode, name: Option<&str>) -> Result<Joining, JoinError> {
        let connection = timeout(GREETING_TIMEOUT, self.shared.find(code))
            .await
            .map_err(|_| JoinError::NotFound)?;

        join::ask(connection, &self.shared.machine, code, name).await
    }

    /// Closes every connection and waits until the other machines were told.
    pub async fn close(self) {
        self.shared.stop();
        self.shared.transport.close().await;
    }
}

impl Drop for Mesh {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

struct Machine {
    held: Option<Held>,
    _dialler: AbortOnDropHandle<()>,
}

struct Held {
    id: u64,
    connection: Connection,
    route: Route,
}

/// Which machines are dialled only when they are called, and which are being
/// called now, each as often as it is.
#[derive(Default)]
struct Dialling {
    called: BTreeSet<MachineId>,
    calls: BTreeMap<MachineId, usize>,
}

impl Dialling {
    fn is_wanted(&self, machine: &MachineId) -> bool {
        !self.called.contains(machine) || self.calls.contains_key(machine)
    }
}

/// Ends when it is dropped.
struct Call<'a> {
    shared: &'a Shared,
    machine: &'a MachineId,
}

impl<'a> Call<'a> {
    fn begin(shared: &'a Shared, machine: &'a MachineId) -> Self {
        shared.dialling.send_modify(|dialling| {
            *dialling.calls.entry(machine.clone()).or_default() += 1;
        });

        Self { shared, machine }
    }
}

impl Drop for Call<'_> {
    fn drop(&mut self) {
        self.shared.dialling.send_modify(|dialling| {
            if let Some(calls) = dialling.calls.get_mut(self.machine) {
                *calls -= 1;
            }

            dialling.calls.retain(|_, calls| *calls > 0);
        });
    }
}

struct Shared {
    machine: MachineId,
    transport: Transport,
    machines: Mutex<BTreeMap<MachineId, Machine>>,
    dialling: watch::Sender<Dialling>,
    links: watch::Sender<Links>,
    removed: Mutex<Removed>,
    removals: watch::Sender<Removals>,
    invitation: Mutex<Option<OpenInvitation>>,
    incoming: mpsc::Sender<Incoming>,
    next_connection: AtomicU64,
    stop: CancellationToken,
}

impl Shared {
    fn run(&self, task: impl Future<Output = ()> + Send + 'static) {
        tokio::spawn(self.stop.clone().run_until_cancelled_owned(task));
    }

    fn stop(self: &Arc<Self>) {
        self.stop.cancel();
        lock(&self.invitation).take();
        self.set_network(Network::default());
    }

    fn set_network(self: &Arc<Self>, network: Network) {
        self.dialling
            .send_modify(|dialling| dialling.called = network.called);
        let mut machines = lock(&self.machines);

        machines.retain(|machine, state| {
            let listed = network.machines.contains(machine);

            if let Some(held) = &state.held
                && !listed
            {
                self.refuse(&held.connection);
            }

            listed
        });

        for machine in network.machines {
            if machine == self.machine {
                continue;
            }

            machines
                .entry(machine)
                .or_insert_with_key(|machine| Machine {
                    held: None,
                    _dialler: AbortOnDropHandle::new(tokio::spawn(
                        self.clone().stay_connected(machine.clone()),
                    )),
                });
        }

        self.publish_links(&machines);
        self.transport
            .set_relays(network.relays, network.public_relays);
    }

    fn publish_links(&self, machines: &BTreeMap<MachineId, Machine>) {
        let links = machines
            .iter()
            .filter_map(|(machine, state)| Some((machine.clone(), state.held.as_ref()?.route)))
            .collect();

        self.links.send_if_modified(|current| {
            let changed = *current != links;
            *current = links;
            changed
        });
    }

    fn is_listed(&self, machine: &MachineId) -> bool {
        lock(&self.machines).contains_key(machine)
    }

    /// Closes the connection of a machine that is not on the list.
    fn refuse(&self, connection: &Connection) {
        let removed = lock(&self.removed);

        if removed.machines.contains(&connection.machine) {
            connection.close_as_removed(removed.at);
        } else {
            connection.close();
        }
    }

    fn note_removal(&self, connection: &Connection) {
        let Some(state) = connection.removed_at() else {
            return;
        };

        self.removals.send_if_modified(|removals| {
            let machine = connection.machine.clone();
            let is_newer = removals.get(&machine).is_none_or(|known| *known < state);

            if is_newer {
                removals.insert(machine, state);
            }

            is_newer
        });
    }

    fn connection(&self, machine: &MachineId) -> Option<Connection> {
        let machines = lock(&self.machines);
        let held = machines.get(machine)?.held.as_ref()?;

        Some(held.connection.clone())
    }

    async fn stay_connected(self: Arc<Self>, machine: MachineId) {
        let mut links = self.links.subscribe();
        let mut dialling = self.dialling.subscribe();
        let mut retry = FIRST_RETRY;

        loop {
            let stopped = links
                .wait_for(|links| !links.contains_key(&machine))
                .await
                .is_err();

            if stopped {
                return;
            }

            let stopped = dialling
                .wait_for(|dialling| dialling.is_wanted(&machine))
                .await
                .is_err();

            if stopped {
                return;
            }

            let dialled = self.dial(&machine).await;

            if dialled.is_ok() {
                retry = FIRST_RETRY;
            } else {
                sleep(retry).await;
                retry = LAST_RETRY.min(retry * 2);
            }
        }
    }

    async fn find(&self, code: &JoinCode) -> Connection {
        let machine = code.machine();
        let transport = &self.transport;

        tokio::select! {
            found = until_connected(|| {
                transport.connect(machine, Purpose::Join, code.relays())
            }) => found,
            found = until_connected(|| transport.connect_to_inviter_nearby(machine)) => found,
        }
    }

    async fn dial(self: &Arc<Self>, machine: &MachineId) -> io::Result<()> {
        let (connection, greeting) = timeout(GREETING_TIMEOUT, async {
            let connection = self
                .transport
                .connect(machine, Purpose::Network, &[])
                .await?;
            let greeting = async {
                let mut greeting = connection.accept().await?;
                greeting.recv.read_u8().await?;

                io::Result::Ok(greeting)
            };
            let greeting = greeting.await;

            if greeting.is_err() {
                self.note_removal(&connection);
            }

            greeting.map(|greeting| (connection, greeting))
        })
        .await??;

        if self.chooses(machine) {
            self.choose(connection, greeting).await
        } else {
            self.admit(connection)
        }
    }

    async fn greet_arrivals(self: Arc<Self>, mut arrivals: mpsc::Receiver<Connection>) {
        while let Some(connection) = arrivals.recv().await {
            let shared = self.clone();

            self.run(async move {
                match connection.purpose {
                    Purpose::Network => shared.welcome(connection).await,
                    Purpose::Join => shared.meet(connection).await,
                }
            });
        }
    }

    async fn welcome(self: Arc<Self>, connection: Connection) {
        let welcomed = self.answer(&connection).await;

        if welcomed.is_err() {
            connection.close();
        }
    }

    async fn answer(self: &Arc<Self>, connection: &Connection) -> io::Result<()> {
        if !self.is_listed(&connection.machine) {
            self.refuse(connection);
            return Err(io::ErrorKind::PermissionDenied.into());
        }

        let mut greeting = timeout(GREETING_TIMEOUT, connection.open()).await??;

        if self.chooses(&connection.machine) {
            return self.choose(connection.clone(), greeting).await;
        }

        timeout(GREETING_TIMEOUT, async {
            greeting.send.write_u8(GREETING).await?;
            greeting.recv.read_u8().await
        })
        .await??;

        self.admit(connection.clone())
    }

    /// Never leaves a connection in use that the other machine was not told
    /// about.
    async fn choose(
        self: &Arc<Self>,
        connection: Connection,
        mut greeting: Stream,
    ) -> io::Result<()> {
        self.admit(connection.clone())?;

        let told = timeout(GREETING_TIMEOUT, greeting.send.write_u8(GREETING)).await;

        if !matches!(told, Ok(Ok(()))) {
            connection.close();
        }

        told?
    }

    async fn meet(self: Arc<Self>, connection: Connection) {
        let desk = lock(&self.invitation).as_ref().map(OpenInvitation::desk);

        match desk {
            Some(desk) => desk.meet(connection, &self.machine).await,
            None => connection.close(),
        }
    }

    /// Both machines may dial at the same moment, and must keep the same
    /// connection. The lower key picks one and says so on it. The other uses
    /// what was picked, in place of anything it had.
    fn chooses(&self, machine: &MachineId) -> bool {
        self.machine < *machine
    }

    fn admit(self: &Arc<Self>, connection: Connection) -> io::Result<()> {
        let machine = &connection.machine;
        let mut machines = lock(&self.machines);

        let Some(state) = machines.get_mut(machine) else {
            self.refuse(&connection);
            return Err(io::ErrorKind::PermissionDenied.into());
        };

        if let Some(held) = &state.held {
            if self.chooses(machine) && !held.connection.is_closed() {
                connection.close();
                return Err(io::ErrorKind::AlreadyExists.into());
            }

            held.connection.close();
        }

        let id = self.next_connection.fetch_add(1, Ordering::Relaxed);

        state.held = Some(Held {
            id,
            route: connection.route(),
            connection: connection.clone(),
        });

        self.publish_links(&machines);
        self.run(self.clone().serve(id, connection));

        Ok(())
    }

    async fn serve(self: Arc<Self>, id: u64, connection: Connection) {
        let machine = &connection.machine;
        let mut waiting = JoinSet::new();

        let receive = async {
            while let Ok(stream) = connection.accept().await {
                while waiting.try_join_next().is_some() {}

                waiting.spawn(self.clone().receive(machine.clone(), stream));
            }
        };
        let follow = connection.follow_route(|route| {
            self.update_held(machine, id, |held| {
                if let Some(held) = held {
                    held.route = route;
                }
            });
        });

        tokio::join!(receive, follow);
        self.note_removal(&connection);
        self.update_held(machine, id, |held| *held = None);
    }

    fn update_held(&self, machine: &MachineId, id: u64, update: impl FnOnce(&mut Option<Held>)) {
        let mut machines = lock(&self.machines);

        if let Some(state) = machines.get_mut(machine)
            && state.held.as_ref().is_some_and(|held| held.id == id)
        {
            update(&mut state.held);
            self.publish_links(&machines);
        }
    }

    async fn receive(self: Arc<Self>, from: MachineId, mut stream: Stream) {
        let header = timeout(GREETING_TIMEOUT, read_header(&mut stream)).await;

        if let Ok(Ok(name)) = header {
            let _ = self.incoming.send(Incoming { from, name, stream }).await;
        }
    }
}

async fn read_header(stream: &mut Stream) -> io::Result<String> {
    let [priority, length] = {
        let mut start = [0; 2];
        stream.recv.read_exact(&mut start).await?;
        start
    };
    let mut name = vec![0; usize::from(length)];
    stream.recv.read_exact(&mut name).await?;

    let priority = Priority::from_byte(priority).ok_or(io::ErrorKind::InvalidData)?;
    stream.send.set_priority(priority)?;

    String::from_utf8(name).map_err(io::Error::other)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn until_connected<F>(connect: impl Fn() -> F) -> Connection
where
    F: Future<Output = io::Result<Connection>>,
{
    loop {
        let connected = connect().await;

        match connected {
            Ok(connection) => return connection,
            Err(_) => sleep(FIRST_RETRY).await,
        }
    }
}

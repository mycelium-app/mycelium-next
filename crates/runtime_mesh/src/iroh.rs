use std::{collections::BTreeSet, io, sync::Arc, time::Duration};

use iroh::{
    Endpoint, EndpointAddr, PublicKey, RelayConfig, RelayMode, RelayUrl, TransportAddr, Watcher,
    address_lookup::{AddrFilter, AddressLookup},
    endpoint::{self, Builder, ConnectionError, Incoming, QuicTransportConfig, VarInt, presets},
};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use iroh_relay::{client::ClientBuilder, http::RELAY_PROBE_RELATIVE_PATH};
use n0_future::StreamExt;
use runtime_protocol::{command::RelayStatus, id::MachineId};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::task::AbortOnDropHandle;

use crate::{
    key::{RelayAddress, SecretKey},
    mesh::{GREETING_TIMEOUT, LOST_AFTER, Route, Settings},
    stream::{RecvHalf, RecvStream, SendHalf, SendStream, Stream},
    transport::{Connection, Link, Purpose},
};

const NETWORK_PROTOCOL: &[u8] = b"mycelium-runtime/1";
const JOIN_PROTOCOL: &[u8] = b"mycelium-runtime-join/1";
/// Why a connection closed. The state of the ledger follows, as eight bytes.
const REMOVED: VarInt = VarInt::from_u32(1);
const LOCAL_SERVICE: &str = "mycelium-runtime";

const KEEP_ALIVE: Duration = Duration::from_secs(1);
/// Shorter than [`LOST_AFTER`], so a connection can move to another path
/// before it counts as lost.
const PATH_LOST_AFTER: Duration = Duration::from_secs(3);
const STREAMS_PER_MACHINE: u32 = 1024;
/// Bytes sent and not yet confirmed, over all streams. A full window holds up
/// every stream whatever its priority, so it is larger than many bulk copies.
const SEND_WINDOW: u64 = 64 * 1024 * 1024;

const RELAY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// How much longer a relay may take than one after it in the order.
const RELAY_HEAD_START: Duration = Duration::from_secs(2);
const RELAY_CHECK_INTERVAL: Duration = Duration::from_secs(10);
const LOCAL_DISCOVERY_RETRY: Duration = Duration::from_secs(30);

/// Relays run by n0, the makers of iroh. They cannot read the traffic.
pub fn public_relays() -> Vec<RelayAddress> {
    RelayMode::Default
        .relay_map()
        .urls::<Vec<_>>()
        .into_iter()
        .map(RelayAddress)
        .collect()
}

#[derive(Clone, Default, PartialEq)]
struct Relays {
    own: Vec<RelayUrl>,
    public: BTreeSet<RelayUrl>,
}

pub struct IrohTransport {
    endpoint: Endpoint,
    local_discovery: bool,
    relays: watch::Sender<Relays>,
    in_use: watch::Receiver<BTreeSet<RelayUrl>>,
    _tasks: Vec<AbortOnDropHandle<()>>,
}

impl IrohTransport {
    pub async fn start(settings: Settings) -> io::Result<(Self, mpsc::Receiver<Connection>)> {
        Self::start_on(endpoint(settings.secret)?, settings.local_discovery).await
    }

    async fn start_on(
        endpoint: Builder,
        local_discovery: bool,
    ) -> io::Result<(Self, mpsc::Receiver<Connection>)> {
        let endpoint = endpoint.bind().await.map_err(io::Error::other)?;
        let (arrivals_sender, arrivals) = mpsc::channel(16);
        let relays = watch::Sender::default();
        let (in_use_sender, in_use) = watch::channel(BTreeSet::new());
        let mut tasks = vec![
            tokio::spawn(accept(endpoint.clone(), arrivals_sender)),
            tokio::spawn(choose_relays(
                endpoint.clone(),
                relays.subscribe(),
                in_use_sender,
            )),
        ];

        if local_discovery {
            tasks.push(tokio::spawn(discover_locally(endpoint.clone())));
        }

        let transport = Self {
            endpoint,
            local_discovery,
            relays,
            in_use,
            _tasks: tasks.into_iter().map(AbortOnDropHandle::new).collect(),
        };

        Ok((transport, arrivals))
    }

    pub fn set_relays(&self, own: Vec<RelayAddress>, public: Vec<RelayAddress>) {
        let relays = Relays {
            own: own.into_iter().map(|relay| relay.0).collect(),
            public: public.into_iter().map(|relay| relay.0).collect(),
        };

        self.relays.send_if_modified(|current| {
            let changed = *current != relays;
            *current = relays;
            changed
        });
    }

    pub async fn network_changed(&self) {
        self.endpoint.network_change().await;
    }

    /// Our own relays in their order, and whether each lets this machine in.
    pub async fn relays(&self) -> Vec<RelayStatus> {
        let own = self.relays.borrow().own.clone();
        let checks = own.into_iter().map(|relay| async {
            RelayStatus {
                address: relay.to_string(),
                is_online: answers(self.endpoint.clone(), relay).await,
            }
        });

        n0_future::join_all(checks).await
    }

    /// The other machine waits at one of the relays both know, so it is asked
    /// for at all of them.
    pub async fn connect(
        &self,
        machine: &MachineId,
        purpose: Purpose,
        extra_relays: &[RelayAddress],
    ) -> io::Result<IrohConnection> {
        let key: PublicKey = machine.as_str().parse().map_err(io::Error::other)?;
        let in_use = self.in_use.borrow().clone();
        let own = self.relays.borrow().own.clone();
        let extra = extra_relays.iter().map(|relay| relay.0.clone());
        let relays = in_use.into_iter().chain(own).chain(extra);
        let address = EndpointAddr::from_parts(key, relays.map(TransportAddr::Relay));
        let protocol = match purpose {
            Purpose::Network => NETWORK_PROTOCOL,
            Purpose::Join => JOIN_PROTOCOL,
        };

        self.endpoint
            .connect(address, protocol)
            .await
            .map(IrohConnection)
            .map_err(io::Error::other)
    }

    /// Announces this machine to those that look for it with
    /// [`connect_to_inviter_nearby`](Self::connect_to_inviter_nearby), until
    /// it is dropped.
    pub async fn announce_invitation(&self) {
        if !self.local_discovery {
            return;
        }

        let id = self.endpoint.id();
        let announced = local_lookup(id, invitation_service(&id), true).await;
        let mut address = self.endpoint.watch_addr();

        loop {
            announced.publish(&address.get().into());

            if address.updated().await.is_err() {
                return;
            }
        }
    }

    /// Finds a machine on the local network while it has an invitation open.
    /// How many other machines are there makes no difference.
    pub async fn connect_to_inviter_nearby(
        &self,
        machine: &MachineId,
    ) -> io::Result<IrohConnection> {
        if !self.local_discovery {
            return std::future::pending().await;
        }

        let key: PublicKey = machine.as_str().parse().map_err(io::Error::other)?;
        let nearby = local_lookup(self.endpoint.id(), invitation_service(&key), false).await;
        let mut answers = nearby.resolve(key).ok_or(io::ErrorKind::Unsupported)?;
        let found = answers.next().await.ok_or(io::ErrorKind::HostUnreachable)?;
        let address = found.map_err(io::Error::other)?.into_endpoint_addr();

        self.endpoint
            .connect(address, JOIN_PROTOCOL)
            .await
            .map(IrohConnection)
            .map_err(io::Error::other)
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }
}

fn endpoint(secret: SecretKey) -> io::Result<Builder> {
    Ok(Endpoint::builder(presets::Minimal)
        .secret_key(secret.0)
        .alpns(vec![NETWORK_PROTOCOL.to_vec(), JOIN_PROTOCOL.to_vec()])
        .relay_mode(RelayMode::custom([]))
        .transport_config(transport_config()?))
}

fn transport_config() -> io::Result<QuicTransportConfig> {
    let lost_after = LOST_AFTER.try_into().map_err(io::Error::other)?;

    Ok(QuicTransportConfig::builder()
        .max_idle_timeout(Some(lost_after))
        .keep_alive_interval(KEEP_ALIVE)
        .default_path_keep_alive_interval(KEEP_ALIVE)
        .default_path_max_idle_timeout(PATH_LOST_AFTER)
        .max_concurrent_bidi_streams(STREAMS_PER_MACHINE.into())
        .max_concurrent_uni_streams(0_u32.into())
        .send_window(SEND_WINDOW)
        .build())
}

async fn accept(endpoint: Endpoint, arrivals: mpsc::Sender<Connection>) {
    while let Some(incoming) = endpoint.accept().await {
        let arrivals = arrivals.clone();

        tokio::spawn(async move {
            let shaken = timeout(GREETING_TIMEOUT, shake_hands(incoming)).await;

            if let Ok(Some(connection)) = shaken {
                let _ = arrivals.send(connection).await;
            }
        });
    }
}

async fn shake_hands(incoming: Incoming) -> Option<Connection> {
    let connection = incoming.await.ok()?;
    let purpose = match connection.alpn() {
        NETWORK_PROTOCOL => Purpose::Network,
        JOIN_PROTOCOL => Purpose::Join,
        _ => return None,
    };

    Some(Connection {
        machine: MachineId::new(connection.remote_id().to_string()),
        purpose,
        link: Link::Iroh(IrohConnection(connection)),
    })
}

async fn discover_locally(endpoint: Endpoint) {
    let discovery = local_lookup(endpoint.id(), LOCAL_SERVICE.to_owned(), true).await;

    if let Ok(lookup) = endpoint.address_lookup() {
        lookup.add(discovery);
    }
}

/// All machines under one service name share a fixed number of announcements,
/// so the more there are, the longer it takes to hear one of them.
///
/// Tries again when it fails, because a machine may start without a network.
async fn local_lookup(own: PublicKey, service: String, announce: bool) -> MdnsAddressLookup {
    loop {
        let lookup = MdnsAddressLookup::builder()
            .service_name(service.clone())
            .addr_filter(AddrFilter::ip_only())
            .advertise(announce)
            .build(own);

        if let Ok(lookup) = lookup {
            return lookup;
        }

        sleep(LOCAL_DISCOVERY_RETRY).await;
    }
}

/// A name that only this inviter announces. It is shortened because a name on
/// the local network has at most 63 characters.
fn invitation_service(inviter: &PublicKey) -> String {
    format!("{LOCAL_SERVICE}-{:.16}", inviter.to_string())
}

/// Offers iroh one of our own relays at a time, because it picks the nearest of
/// those it knows, whatever their order.
async fn choose_relays(
    endpoint: Endpoint,
    mut relays: watch::Receiver<Relays>,
    in_use: watch::Sender<BTreeSet<RelayUrl>>,
) {
    let mut home = endpoint.home_relay_status();

    loop {
        let Relays { own, public } = relays.borrow_and_update().clone();
        let first = tokio::select! {
            biased;
            changed = relays.changed() => match changed {
                Ok(()) => continue,
                Err(_) => return,
            },
            first = first_that_answers(&endpoint, &own) => first,
        };

        match first {
            Some(relay) => use_relays(&endpoint, &in_use, BTreeSet::from([relay])).await,
            None => use_relays(&endpoint, &in_use, public).await,
        }

        let settled = own.first().is_none_or(|relay| is_home(&endpoint, relay));

        tokio::select! {
            changed = relays.changed() => if changed.is_err() { return },
            _ = home.updated() => {}
            () = sleep(RELAY_CHECK_INTERVAL), if !settled => {}
        }
    }
}

async fn use_relays(
    endpoint: &Endpoint,
    in_use: &watch::Sender<BTreeSet<RelayUrl>>,
    wanted: BTreeSet<RelayUrl>,
) {
    let current = in_use.borrow().clone();

    for relay in wanted.difference(&current) {
        let config = Arc::new(RelayConfig::from(relay.clone()));
        endpoint.insert_relay(relay.clone(), config).await;
    }

    for relay in current.difference(&wanted) {
        endpoint.remove_relay(relay).await;
    }

    in_use.send_replace(wanted);
}

/// One that answers later than one after it is only waited for a little longer.
async fn first_that_answers(endpoint: &Endpoint, relays: &[RelayUrl]) -> Option<RelayUrl> {
    let home = relays.iter().position(|relay| is_home(endpoint, relay));
    let candidates = &relays[..home.map_or(relays.len(), |home| home + 1)];
    let mut checks = JoinSet::new();
    let mut first: Option<usize> = None;

    for (place, relay) in candidates.iter().cloned().enumerate() {
        let endpoint = endpoint.clone();
        checks.spawn(async move { answers(endpoint, relay).await.then_some(place) });
    }

    while first != Some(0) {
        tokio::select! {
            checked = checks.join_next() => match checked {
                Some(Ok(Some(place))) => first = Some(first.map_or(place, |first| first.min(place))),
                Some(_) => {}
                None => break,
            },
            () = sleep(RELAY_HEAD_START), if first.is_some() => break,
        }
    }

    first.map(|place| candidates[place].clone())
}

fn is_home(endpoint: &Endpoint, relay: &RelayUrl) -> bool {
    endpoint
        .home_relay_status()
        .get()
        .iter()
        .any(|home| home.is_connected() && home.url() == relay)
}

/// A relay that is not in use has to let us sign in, because one that is up
/// may still refuse us. It also has to answer probes, because iroh never waits
/// at one that does not.
async fn answers(endpoint: Endpoint, relay: RelayUrl) -> bool {
    if is_home(&endpoint, &relay) {
        return true;
    }

    let checks = async { tokio::try_join!(sign_in(&endpoint, &relay), probe(&endpoint, &relay)) };
    let checked = timeout(RELAY_CHECK_TIMEOUT, checks).await;

    matches!(checked, Ok(Ok(_)))
}

async fn sign_in(endpoint: &Endpoint, relay: &RelayUrl) -> io::Result<()> {
    let resolver = endpoint.dns_resolver().map_err(io::Error::other)?;

    ClientBuilder::new(
        relay.clone(),
        endpoint.secret_key().clone(),
        resolver.clone(),
    )
    .tls_client_config(endpoint.tls_config().clone())
    .connect()
    .await
    .map(drop)
    .map_err(io::Error::other)
}

async fn probe(endpoint: &Endpoint, relay: &RelayUrl) -> io::Result<()> {
    let address = relay
        .join(RELAY_PROBE_RELATIVE_PATH)
        .map_err(io::Error::other)?;
    let client = reqwest::Client::builder()
        .tls_backend_preconfigured(endpoint.tls_config().clone())
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .map_err(io::Error::other)?;
    let answer = client.get(address).send().await.map_err(io::Error::other)?;

    if answer.status().is_success() {
        Ok(())
    } else {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[derive(Clone)]
pub struct IrohConnection(endpoint::Connection);

impl IrohConnection {
    pub async fn open(&self) -> io::Result<Stream> {
        let halves = self.0.open_bi().await?;

        Ok(stream(halves))
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        let halves = self.0.accept_bi().await?;

        Ok(stream(halves))
    }

    pub fn route(&self) -> Route {
        selected_route(&self.0.paths()).unwrap_or(Route::Relay)
    }

    /// The relay in use, if any, and the time there and back.
    pub fn measure(&self) -> Option<(Option<String>, Duration)> {
        let paths = self.0.paths();
        let path = paths
            .iter()
            .find(|path| path.is_selected())
            .or_else(|| paths.iter().next())?;
        let relay = match path.remote_addr() {
            TransportAddr::Relay(relay) => Some(relay.to_string()),
            _ => None,
        };

        Some((relay, path.rtt()))
    }

    pub async fn follow_route(&self, report: impl Fn(Route)) {
        let mut paths = self.0.paths_stream();

        while let Some(paths) = paths.next().await {
            if let Some(route) = selected_route(&paths) {
                report(route);
            }
        }
    }

    pub async fn closed(&self) {
        self.0.closed().await;
    }

    pub fn is_closed(&self) -> bool {
        self.0.close_reason().is_some()
    }

    pub fn removed_at(&self) -> Option<u64> {
        let Some(ConnectionError::ApplicationClosed(closed)) = self.0.close_reason() else {
            return None;
        };

        if closed.error_code != REMOVED {
            return None;
        }

        let at = closed.reason.as_ref().try_into().ok()?;

        Some(u64::from_be_bytes(at))
    }

    pub fn close_as_removed(&self, at: u64) {
        self.0.close(REMOVED, &at.to_be_bytes());
    }

    pub fn close(&self) {
        self.0.close(VarInt::from_u32(0), b"");
    }
}

fn selected_route(paths: &endpoint::PathList<'_>) -> Option<Route> {
    let selected = paths.iter().find(|path| path.is_selected())?;

    if selected.is_relay() {
        Some(Route::Relay)
    } else {
        Some(Route::Direct)
    }
}

fn stream((send, recv): (endpoint::SendStream, endpoint::RecvStream)) -> Stream {
    Stream {
        send: SendStream(SendHalf::Iroh(send)),
        recv: RecvStream(RecvHalf::Iroh(recv)),
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener};

    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
        net::TcpStream,
        time::Instant,
    };

    use super::*;
    use crate::{
        mesh::{Mesh, Network},
        stream::Priority,
        transport::Transport,
    };

    const PATIENCE: Duration = Duration::from_secs(40);

    async fn relay() -> (Server, RelayAddress) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut config = ServerConfig::default();
        config.relay = Some(RelayConfig::from_http_listener(listener).unwrap());
        let server = Server::spawn(config).await.unwrap();
        let address = format!("http://{}", server.http_addr().unwrap());

        (server, address.parse().unwrap())
    }

    /// A machine that others reach only through a relay.
    async fn without_a_direct_route(secret: SecretKey) -> Mesh {
        let machine = secret.machine();
        let endpoint = endpoint(secret).unwrap().clear_ip_transports();
        let (transport, arrivals) = IrohTransport::start_on(endpoint, false).await.unwrap();

        Mesh::on(machine, Transport::Iroh(transport), arrivals)
    }

    fn use_relay(mesh: &Mesh, relay: &RelayAddress, other: &Mesh) {
        mesh.set_network(Network {
            machines: BTreeSet::from([other.machine().clone()]),
            called: BTreeSet::new(),
            relays: vec![relay.clone()],
            public_relays: Vec::new(),
        });
    }

    async fn connected_through(mesh: &Mesh, relay: &RelayAddress) {
        let connected = timeout(PATIENCE, async {
            while mesh
                .machine_links()
                .first()
                .is_none_or(|link| link.relay != Some(relay.to_string()))
            {
                sleep(Duration::from_millis(50)).await;
            }
        });

        connected.await.expect("not connected through this relay");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn keeps_a_connection_when_the_relays_change_and_moves_when_the_old_one_stops() {
        let (old_server, old) = relay().await;
        let (_new_server, new) = relay().await;
        let atlas = without_a_direct_route(SecretKey::generate()).await;
        let orion = without_a_direct_route(SecretKey::generate()).await;
        use_relay(&atlas, &old, &orion);
        use_relay(&orion, &old, &atlas);
        connected_through(&atlas, &old).await;
        connected_through(&orion, &old).await;
        assert!(atlas.machine_links()[0].took_ms.is_some());

        let mut stream = atlas
            .open(orion.machine(), "settings", Priority::Normal)
            .await
            .unwrap();
        let mut arrived = orion.accept().await.stream;
        use_relay(&atlas, &new, &orion);
        sleep(PATH_LOST_AFTER * 2).await;
        stream.send.write_all(b"new relay").await.unwrap();
        let mut heard = [0; 9];
        timeout(PATIENCE, arrived.recv.read_exact(&mut heard))
            .await
            .unwrap()
            .unwrap();
        connected_through(&atlas, &old).await;

        use_relay(&orion, &new, &atlas);
        old_server.shutdown().await.unwrap();
        connected_through(&atlas, &new).await;
        connected_through(&orion, &new).await;
    }

    async fn first_of(relays: &[&RelayAddress]) -> Option<RelayAddress> {
        let endpoint = endpoint(SecretKey::generate())
            .unwrap()
            .bind()
            .await
            .unwrap();
        let relays: Vec<_> = relays.iter().map(|relay| relay.0.clone()).collect();

        first_that_answers(&endpoint, &relays)
            .await
            .map(RelayAddress)
    }

    #[tokio::test]
    async fn a_silent_relay_does_not_hold_up_the_next_one() {
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = format!("http://{}", silent.local_addr().unwrap());
        let (_server, next) = relay().await;
        let started_at = Instant::now();

        assert_eq!(
            first_of(&[&address.parse().unwrap(), &next]).await,
            Some(next)
        );
        assert!(started_at.elapsed() < RELAY_CHECK_TIMEOUT);
    }

    #[tokio::test]
    async fn passes_over_a_relay_that_iroh_cannot_probe() {
        let (server, _) = relay().await;
        let (_other, next) = relay().await;
        let front = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = format!("http://{}", front.local_addr().unwrap());
        let behind = server.http_addr().unwrap();
        let _proxy = AbortOnDropHandle::new(tokio::spawn(async move {
            loop {
                let (mut client, _) = front.accept().await.unwrap();

                tokio::spawn(async move {
                    let mut asked = [0; 9];
                    client.peek(&mut asked).await.unwrap();

                    if &asked != b"GET /ping" {
                        let mut relay = TcpStream::connect(behind).await.unwrap();
                        let _ = copy_bidirectional(&mut client, &mut relay).await;
                    }
                });
            }
        }));

        let partial: RelayAddress = address.parse().unwrap();
        let endpoint = endpoint(SecretKey::generate())
            .unwrap()
            .bind()
            .await
            .unwrap();
        sign_in(&endpoint, &partial.0).await.unwrap();
        assert_eq!(first_of(&[&partial, &next]).await, Some(next));
        assert_eq!(first_of(&[&partial]).await, None);
    }
}

//! Real connections on this machine only: relays are started by the tests,
//! and no public relay is ever listed.

#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, TcpListener},
    process::Stdio,
    time::Duration,
};

use common::{PATIENCE, connected, hears, lost, only, say, secrets, stream_between, until};
use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use runtime_mesh::{
    Mesh, Network, Priority, RelayAddress, Removed, Route, SecretKey, Settings, public_relays,
    wait_for_call,
};
use runtime_protocol::id::MachineId;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    time::{Instant, sleep, timeout},
};

struct Relay {
    address: RelayAddress,
    server: Server,
}

impl Relay {
    async fn start() -> Self {
        Self::start_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()).await
    }

    async fn start_on(listener: TcpListener) -> Self {
        let relay = RelayConfig::from_http_listener(listener).unwrap();
        let mut config = ServerConfig::default();
        config.relay = Some(relay);

        let server = Server::spawn(config).await.unwrap();
        let address = format!("http://{}", server.http_addr().unwrap());

        Self {
            address: address.parse().unwrap(),
            server,
        }
    }

    fn visits(&self) -> u64 {
        self.server.metrics().server.accepts.get()
    }
}

fn nothing_listens_here() -> TcpListener {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn address_of(listener: &TcpListener) -> RelayAddress {
    let address = listener.local_addr().unwrap();

    format!("http://{address}").parse().unwrap()
}

async fn start(secret: SecretKey, local_discovery: bool) -> Mesh {
    Mesh::start(Settings {
        secret,
        local_discovery,
    })
    .await
    .unwrap()
}

async fn start_all<const N: usize>(network: impl Fn(&[&MachineId]) -> Network) -> Vec<Mesh> {
    let secrets = secrets::<N>();
    let keys = secrets.each_ref().map(SecretKey::machine);
    let mut meshes = Vec::new();

    for secret in secrets {
        let mesh = start(secret, false).await;
        mesh.set_network(network(&keys.each_ref()));
        meshes.push(mesh);
    }

    meshes
}

fn through(relay: &Relay) -> impl Fn(&[&MachineId]) -> Network {
    let relay = relay.address.clone();

    move |machines| Network {
        relays: vec![relay.clone()],
        ..only(machines)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn meets_at_a_relay_and_moves_to_a_direct_route() {
    let relay = Relay::start().await;
    let meshes = start_all::<2>(through(&relay)).await;
    let [atlas, orion] = &meshes[..] else {
        unreachable!()
    };

    let (mut from_atlas, mut at_orion) = stream_between(atlas, orion).await;
    say(&mut from_atlas, b"ping").await;
    hears(&mut at_orion, b"ping").await;

    until(atlas, |links| {
        links.get(orion.machine()) == Some(&Route::Direct)
    })
    .await;
    say(&mut at_orion, b"pong").await;
    hears(&mut from_atlas, b"pong").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_stranger_and_cuts_off_a_removed_machine() {
    let relay = Relay::start().await;
    let meshes = start_all::<3>(through(&relay)).await;
    let [atlas, orion, stranger] = &meshes[..] else {
        unreachable!()
    };
    let without = |machines: &[&MachineId]| through(&relay)(machines);

    atlas.set_network(without(&[orion.machine()]));
    let (mut from_orion, _at_atlas) = stream_between(orion, atlas).await;
    sleep(Duration::from_secs(3)).await;
    assert!(!stranger.links().borrow().contains_key(atlas.machine()));

    atlas.set_network(without(&[]));
    assert!(atlas.links().borrow().is_empty());

    let ended = timeout(Duration::from_secs(1), from_orion.recv.read_u8()).await;
    assert!(ended.expect("orion was not told").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_machine_hears_it_when_it_is_cut_off_and_when_it_comes_back() {
    let relay = Relay::start().await;
    let meshes = start_all::<3>(through(&relay)).await;
    let [atlas, orion, stranger] = &meshes[..] else {
        unreachable!()
    };
    let mut removals = orion.removals();
    connected(orion, atlas.machine()).await;
    connected(atlas, orion.machine()).await;

    for at in [5, 6] {
        atlas.set_removed(Removed {
            machines: BTreeSet::from([orion.machine().clone()]),
            at,
        });
        atlas.set_network(through(&relay)(&[]));

        let heard = removals.wait_for(|heard| heard.get(atlas.machine()) == Some(&at));
        timeout(PATIENCE, heard).await.unwrap().unwrap();
    }

    lost(stranger, atlas.machine()).await;
    assert!(stranger.removals().borrow().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn uses_public_relays_only_while_no_own_relay_answers() {
    let public = Relay::start().await;
    let closed = nothing_listens_here();
    let own = address_of(&closed);
    let port = closed.local_addr().unwrap();
    drop(closed);

    let network = |machines: &[&MachineId]| Network {
        relays: vec![own.clone()],
        public_relays: vec![public.address.clone()],
        ..only(machines)
    };
    let meshes = start_all::<2>(network).await;
    let [atlas, orion] = &meshes[..] else {
        unreachable!()
    };
    stream_between(atlas, orion).await;
    assert!(public.visits() > 0);

    let returned = Relay::start_on(TcpListener::bind(port).unwrap()).await;
    timeout(PATIENCE, async {
        while returned.server.metrics().server.accepts.get() < 4 {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the machines did not return to their own relay");

    let visits = public.visits();
    let willow = start(SecretKey::generate(), false).await;
    willow.set_network(network(&[atlas.machine(), orion.machine()]));
    atlas.set_network(network(&[willow.machine()]));
    stream_between(&willow, atlas).await;
    assert_eq!(public.visits(), visits);
}

#[tokio::test(flavor = "multi_thread")]
async fn stays_apart_when_public_relays_are_switched_off() {
    let closed = nothing_listens_here();
    let own = address_of(&closed);
    drop(closed);

    let meshes = start_all::<2>(|machines| Network {
        relays: vec![own.clone()],
        ..only(machines)
    })
    .await;
    sleep(Duration::from_secs(10)).await;

    assert!(meshes.iter().all(|mesh| mesh.links().borrow().is_empty()));
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_machines_on_the_local_network_without_a_relay() {
    let [atlas, orion] = secrets();
    let atlas = start(atlas, true).await;
    let orion = start(orion, true).await;

    atlas.set_network(only(&[orion.machine()]));
    orion.set_network(only(&[atlas.machine()]));

    let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
    say(&mut from_atlas, b"ping").await;
    hears(&mut at_orion, b"ping").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn answers_questions_and_stops_when_the_asker_gives_up() {
    let relay = Relay::start().await;
    let meshes = start_all::<2>(through(&relay)).await;
    let [atlas, orion] = &meshes[..] else {
        unreachable!()
    };
    connected(atlas, orion.machine()).await;
    let snapshot = vec![7; 8 * 1024 * 1024];
    let ask = || atlas.ask(orion.machine(), "snapshot", Priority::Low, b"all of it");

    let (answer, ()) = timeout(PATIENCE, async {
        tokio::join!(ask(), async {
            let mut asked = connected_stream(orion, "snapshot").await;
            assert_eq!(asked.question().await.unwrap(), b"all of it");
            asked.answer(&snapshot).await.unwrap();
        })
    })
    .await
    .unwrap();
    assert!(answer.unwrap() == snapshot);

    let asked = tokio::select! {
        _ = ask() => unreachable!(),
        asked = connected_stream(orion, "snapshot") => asked,
    };
    let answered = timeout(PATIENCE, asked.answer(&snapshot)).await.unwrap();
    assert!(answered.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn joins_through_the_relay_in_the_code() {
    let relay = Relay::start().await;
    let atlas = start(SecretKey::generate(), false).await;
    let willow = start(SecretKey::generate(), false).await;
    atlas.set_network(through(&relay)(&[]));

    let mut invitation = atlas.invite(vec![relay.address.clone()]);
    let code = invitation.code().to_string().parse().unwrap();
    let (at_willow, at_atlas) = timeout(PATIENCE, async {
        tokio::join!(willow.join(&code, None), invitation.next())
    })
    .await
    .unwrap();
    let (at_willow, at_atlas) = (at_willow.unwrap(), at_atlas.unwrap());
    assert_eq!(at_willow.pictures(), at_atlas.pictures());

    let (joined, let_in) = timeout(PATIENCE, async {
        tokio::join!(at_willow.confirm(), at_atlas.confirm())
    })
    .await
    .unwrap();
    willow.set_network(Network {
        relays: code.relays().to_vec(),
        ..only(&[&joined.unwrap()])
    });
    atlas.set_network(through(&relay)(&[&let_in.unwrap()]));

    stream_between(&willow, &atlas).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn joins_on_a_local_network_with_many_machines() {
    let mut crowd = Vec::new();

    for _ in 0..40 {
        crowd.push(start(SecretKey::generate(), true).await);
    }

    let mut joins = tokio::task::JoinSet::new();

    for _ in 0..8 {
        joins.spawn(async {
            let atlas = start(SecretKey::generate(), true).await;
            let willow = start(SecretKey::generate(), true).await;
            let invitation = atlas.invite(Vec::new());

            willow.join(invitation.code(), None).await.map(drop)
        });
    }

    for joined in joins.join_all().await {
        joined.unwrap();
    }
}

async fn can_be_found_at(relay: &Relay, sought: &Mesh) {
    let seeker = start(SecretKey::generate(), false).await;
    let invitation = sought.invite(vec![relay.address.clone()]);

    timeout(PATIENCE, async {
        while seeker.join(invitation.code(), None).await.is_err() {}
    })
    .await
    .expect("the machine does not wait at this relay");
}

#[tokio::test(flavor = "multi_thread")]
async fn waits_at_the_first_of_its_relays_that_answers() {
    let closed = nothing_listens_here();
    let port = closed.local_addr().unwrap();
    let first = address_of(&closed);
    drop(closed);
    let second = Relay::start().await;
    let third = Relay::start().await;
    let atlas = start(SecretKey::generate(), false).await;
    let online = async || {
        let relays = atlas.relays().await;
        relays
            .iter()
            .map(|relay| relay.is_online)
            .collect::<Vec<_>>()
    };

    atlas.set_network(Network {
        relays: vec![first.clone(), second.address.clone(), third.address.clone()],
        ..Network::default()
    });
    can_be_found_at(&second, &atlas).await;
    assert_eq!(online().await, [false, true, true]);

    let returned = Relay::start_on(TcpListener::bind(port).unwrap()).await;
    can_be_found_at(&returned, &atlas).await;
    assert_eq!(online().await, [true, true, true]);

    atlas.set_network(Network {
        relays: vec![third.address.clone(), first],
        ..Network::default()
    });
    can_be_found_at(&third, &atlas).await;
    assert_eq!(atlas.relays().await[0].address, third.address.to_string());
}

/// More streams than fill the default send window, none of them read.
#[tokio::test(flavor = "multi_thread")]
async fn full_streams_do_not_hold_up_the_others() {
    let relay = Relay::start().await;
    let meshes = start_all::<2>(through(&relay)).await;
    let [atlas, orion] = &meshes[..] else {
        unreachable!()
    };
    connected(atlas, orion.machine()).await;

    let mut unread = Vec::new();

    for _ in 0..24 {
        let mut stream = atlas
            .open(orion.machine(), "copy", Priority::Low)
            .await
            .unwrap();
        let block = vec![0; 4 * 1024 * 1024];
        let filled = timeout(Duration::from_millis(300), stream.send.write_all(&block)).await;

        assert!(filled.is_err(), "the stream did not fill up: {filled:?}");
        unread.push((stream, timeout(PATIENCE, orion.accept()).await.unwrap()));
    }

    let mut vote = atlas
        .open(orion.machine(), "vote", Priority::High)
        .await
        .unwrap();
    say(&mut vote, b"aye").await;
    let mut counted = connected_stream(orion, "vote").await;
    hears(&mut counted, b"aye").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn sends_higher_priorities_first() {
    const SIZE: usize = 48 * 1024 * 1024;

    let relay = Relay::start().await;
    let meshes = start_all::<2>(through(&relay)).await;
    let [atlas, orion] = &meshes[..] else {
        unreachable!()
    };
    until(atlas, |links| {
        links.get(orion.machine()) == Some(&Route::Direct)
    })
    .await;

    let mut finished = tokio::task::JoinSet::new();

    for (name, priority) in [
        ("copy", Priority::Low),
        ("chat", Priority::Normal),
        ("vote", Priority::High),
    ] {
        let mut sending = atlas.open(orion.machine(), name, priority).await.unwrap();
        let mut arriving = connected_stream(orion, name).await;

        tokio::spawn(async move {
            sending.send.write_all(&vec![0; SIZE]).await.unwrap();
            sending.send.shutdown().await.unwrap();
        });
        finished.spawn(async move {
            tokio::io::copy(&mut arriving.recv, &mut tokio::io::sink())
                .await
                .unwrap();
            name
        });
    }

    let mut order = Vec::new();

    while let Some(name) = timeout(PATIENCE, finished.join_next()).await.unwrap() {
        order.push(name.unwrap());
    }

    assert_eq!(order, ["vote", "chat", "copy"]);
}

async fn connected_stream(mesh: &Mesh, name: &str) -> runtime_mesh::Stream {
    let incoming = timeout(PATIENCE, mesh.accept()).await.unwrap();
    assert_eq!(incoming.name, name);

    incoming.stream
}

#[tokio::test(flavor = "multi_thread")]
async fn notices_quickly_that_a_machine_died_and_reconnects() {
    let relay = Relay::start().await;
    let [atlas_secret, other_secret] = secrets();
    let atlas = start(atlas_secret, false).await;
    let other = &other_secret.machine();
    atlas.set_network(through(&relay)(&[other]));

    let mut process = another_process(&other_secret, atlas.machine(), &relay).await;
    connected(&atlas, other).await;

    process.kill().await.unwrap();
    let died_at = Instant::now();
    lost(&atlas, other).await;
    assert!(died_at.elapsed() < Duration::from_secs(7));

    let _process = another_process(&other_secret, atlas.machine(), &relay).await;
    connected(&atlas, other).await;
}

async fn another_process(secret: &SecretKey, friend: &MachineId, relay: &Relay) -> Child {
    let mut process = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "machine_in_another_process", "--ignored"])
        .arg("--nocapture")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let secret = data_encoding::HEXLOWER.encode(&secret.to_bytes());
    let orders = format!("{secret}\n{friend}\n{}\n", relay.address);

    process
        .stdin
        .as_mut()
        .unwrap()
        .write_all(orders.as_bytes())
        .await
        .unwrap();

    process
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "the other half of notices_quickly_that_a_machine_died_and_reconnects"]
async fn machine_in_another_process() {
    let mut orders = BufReader::new(tokio::io::stdin()).lines();
    let mut next = async || orders.next_line().await.unwrap().unwrap();
    let secret = data_encoding::HEXLOWER
        .decode(next().await.as_bytes())
        .unwrap();
    let friend = MachineId::new(next().await);
    let relay = next().await.parse().unwrap();

    let mesh = start(SecretKey::from_bytes(&secret.try_into().unwrap()), false).await;
    mesh.set_network(Network {
        relays: vec![relay],
        ..only(&[&friend])
    });

    while orders.next_line().await.unwrap().is_some() {}
}

#[test]
fn knows_the_public_relays() {
    assert!(!public_relays().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resting_machine_wakes_for_a_call_and_not_for_a_stranger() {
    let relay = Relay::start().await;
    let [atlas_key, stranger_key, orion_key] = secrets::<3>();
    let orion_id = orion_key.machine();
    let atlas = start(atlas_key, false).await;
    let stranger = start(stranger_key, false).await;
    let callers = BTreeSet::from([atlas.machine().clone()]);
    let relays = [relay.address.clone()];
    let mut waiting = Box::pin(wait_for_call(&orion_key, &relays, &callers));

    stranger.set_network(through(&relay)(&[&orion_id]));
    assert!(
        timeout(Duration::from_secs(5), &mut waiting).await.is_err(),
        "a stranger woke it"
    );

    atlas.set_network(Network {
        called: BTreeSet::from([orion_id.clone()]),
        ..through(&relay)(&[&orion_id])
    });
    let answered = async {
        let caller = timeout(PATIENCE, waiting).await.unwrap();
        assert_eq!(&caller, atlas.machine());

        let orion = start(orion_key.clone(), false).await;
        orion.set_network(Network {
            called: BTreeSet::from([caller.clone()]),
            ..through(&relay)(&[&caller])
        });
        orion
    };
    let (called, orion) = tokio::join!(atlas.call(&orion_id), answered);
    called.unwrap();

    let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
    say(&mut from_atlas, b"ping").await;
    hears(&mut at_orion, b"ping").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resting_machine_moves_to_the_next_relay_when_its_own_goes_away() {
    let first = Relay::start().await;
    let second = Relay::start().await;
    let relays = [first.address.clone(), second.address.clone()];
    let [atlas_key, orion_key] = secrets::<2>();
    let orion_id = orion_key.machine();
    let waiting = tokio::spawn({
        let callers = BTreeSet::from([atlas_key.machine()]);
        let relays = relays.clone();
        async move { wait_for_call(&orion_key, &relays, &callers).await }
    });
    visited(&first).await;
    assert_eq!(second.visits(), 0);

    first.server.shutdown().await.unwrap();
    visited(&second).await;

    let atlas = start(atlas_key, false).await;
    atlas.set_network(Network {
        relays: relays.to_vec(),
        called: BTreeSet::from([orion_id.clone()]),
        ..only(&[&orion_id])
    });
    let (_, caller) = tokio::join!(atlas.call(&orion_id), timeout(PATIENCE, waiting));

    assert_eq!(&caller.unwrap().unwrap(), atlas.machine());
}

async fn visited(relay: &Relay) {
    timeout(PATIENCE, async {
        while relay.visits() == 0 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("nobody came to this relay");
}

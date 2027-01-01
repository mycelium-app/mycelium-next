#![allow(clippy::unwrap_used)]

mod common;

use std::{collections::BTreeSet, time::Duration};

use common::{connected, hears, lost, only, say, secrets, stream_between, until};
use runtime_mesh::{MemoryNetwork, Mesh, Network, OpenError, Priority, Removed};
use runtime_protocol::id::MachineId;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, sleep, timeout},
};

const LOST_AFTER: Duration = Duration::from_secs(5);
const A_WHILE: Duration = Duration::from_secs(60);

fn machines<const N: usize>(network: &MemoryNetwork) -> [Mesh; N] {
    let keys = secrets::<N>().map(|secret| secret.machine());
    let meshes = keys.each_ref().map(|key| network.start(key.clone()));

    for mesh in &meshes {
        mesh.set_network(only(&keys.each_ref()));
    }

    meshes
}

fn keys<'a>(one: &'a Mesh, other: &'a Mesh) -> (&'a MachineId, &'a MachineId) {
    (one.machine(), other.machine())
}

#[tokio::test(start_paused = true)]
async fn carries_named_streams_both_ways() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);

    for (from, to) in [(&atlas, &orion), (&orion, &atlas)] {
        let (mut asking, mut answering) = stream_between(from, to).await;

        say(&mut asking, b"ping").await;
        hears(&mut answering, b"ping").await;
        say(&mut answering, b"pong").await;
        hears(&mut asking, b"pong").await;

        asking.send.shutdown().await.unwrap();
        assert_eq!(answering.recv.read(&mut [0; 1]).await.unwrap(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn refuses_a_machine_that_is_not_on_the_list() {
    let network = MemoryNetwork::new();
    let [atlas, stranger] = secrets::<2>().map(|secret| network.start(secret.machine()));

    stranger.set_network(only(&[atlas.machine()]));
    sleep(A_WHILE).await;

    assert!(atlas.links().borrow().is_empty());
    assert!(stranger.links().borrow().is_empty());

    let opened = stranger.open(atlas.machine(), "test", Priority::High).await;
    assert!(matches!(opened, Err(OpenError::NotConnected)));
}

#[tokio::test(start_paused = true)]
async fn cuts_off_a_removed_machine_at_once() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    let (mut removed, _held) = stream_between(&orion, &atlas).await;
    let _unread = orion
        .open(atlas.machine(), "late", Priority::High)
        .await
        .unwrap();

    atlas.set_network(only(&[]));
    assert!(atlas.links().borrow().is_empty());

    let removed_at = Instant::now();
    assert!(removed.recv.read_u8().await.is_err());
    assert_eq!(removed_at.elapsed(), Duration::ZERO);

    assert!(timeout(A_WHILE, atlas.accept()).await.is_err());
    assert!(orion.links().borrow().is_empty());
}

fn removed(machine: &Mesh, at: u64) -> Removed {
    Removed {
        machines: BTreeSet::from([machine.machine().clone()]),
        at,
    }
}

#[tokio::test(start_paused = true)]
async fn a_removed_machine_hears_it_when_it_is_cut_off_and_when_it_comes_back() {
    for lower_stays in [true, false] {
        let [lower, higher] = machines(&MemoryNetwork::new());
        let (staying, leaving) = match lower_stays {
            true => (&lower, &higher),
            false => (&higher, &lower),
        };
        let mut removals = leaving.removals();
        connected(staying, leaving.machine()).await;
        connected(leaving, staying.machine()).await;

        for at in [5, 6] {
            staying.set_removed(removed(leaving, at));
            staying.set_network(only(&[]));

            let heard = removals.wait_for(|heard| heard.get(staying.machine()) == Some(&at));
            timeout(A_WHILE, heard).await.unwrap().unwrap();
        }

        assert!(staying.removals().borrow().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_is_unknown_or_lost_never_hears_that_it_was_removed() {
    let network = MemoryNetwork::new();
    let [atlas, orion, willow] = machines(&network);
    let all = only(&[atlas.machine(), orion.machine(), willow.machine()]);

    connected(&orion, atlas.machine()).await;
    atlas.set_removed(removed(&willow, 5));
    atlas.set_network(only(&[]));
    lost(&orion, atlas.machine()).await;
    sleep(A_WHILE).await;

    atlas.set_network(all.clone());
    connected(&orion, atlas.machine()).await;
    network.cut(atlas.machine(), orion.machine());
    atlas.set_removed(removed(&orion, 6));
    atlas.set_network(only(&[]));
    lost(&orion, atlas.machine()).await;

    atlas.set_removed(Removed::default());
    atlas.set_network(all);
    network.heal(atlas.machine(), orion.machine());
    connected(&orion, atlas.machine()).await;
    atlas.close().await;
    sleep(A_WHILE).await;

    assert!(orion.removals().borrow().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_cut_link_is_silent_and_then_lost() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
    let (one, other) = keys(&atlas, &orion);

    network.cut(one, other);
    let cut_at = Instant::now();
    say(&mut from_atlas, b"unheard").await;

    assert!(at_orion.recv.read_u8().await.is_err());
    assert_eq!(cut_at.elapsed(), LOST_AFTER);
    lost(&atlas, other).await;
    lost(&orion, one).await;

    sleep(A_WHILE).await;
    assert!(atlas.links().borrow().is_empty());

    network.heal(one, other);
    stream_between(&orion, &atlas).await;
}

#[tokio::test(start_paused = true)]
async fn a_short_cut_only_holds_things_up() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
    let (one, other) = keys(&atlas, &orion);

    network.cut(one, other);
    say(&mut from_atlas, b"late").await;
    sleep(LOST_AFTER / 2).await;
    network.heal(one, other);

    hears(&mut at_orion, b"late").await;
    sleep(A_WHILE).await;
    say(&mut from_atlas, b"still here").await;
    hears(&mut at_orion, b"still here").await;
}

#[tokio::test(start_paused = true)]
async fn delays_what_is_sent_without_adding_up() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
    let delay = Duration::from_millis(300);

    network.delay(atlas.machine(), orion.machine(), delay);
    let sent_at = Instant::now();
    say(&mut from_atlas, b"one").await;
    sleep(Duration::from_millis(100)).await;
    say(&mut from_atlas, b"two").await;

    hears(&mut at_orion, b"one").await;
    assert_eq!(sent_at.elapsed(), delay);
    hears(&mut at_orion, b"two").await;
    assert_eq!(sent_at.elapsed(), delay + Duration::from_millis(100));

    let links = atlas.machine_links();
    assert_eq!(&links[0].to, orion.machine());
    assert_eq!((links.len(), links[0].took_ms), (1, Some(600)));
}

#[tokio::test(start_paused = true)]
async fn splits_the_network_in_two() {
    let network = MemoryNetwork::new();
    let [atlas, orion, willow] = machines(&network);
    connected(&atlas, orion.machine()).await;
    connected(&atlas, willow.machine()).await;
    connected(&orion, willow.machine()).await;

    network.split(&[atlas.machine().clone()]);
    until(&atlas, |links| links.is_empty()).await;
    lost(&orion, atlas.machine()).await;
    stream_between(&orion, &willow).await;

    let late = network.start(MachineId::new("late"));
    late.set_network(only(&[atlas.machine(), orion.machine()]));
    atlas.set_network(only(&[orion.machine(), willow.machine(), late.machine()]));
    orion.set_network(only(&[atlas.machine(), willow.machine(), late.machine()]));
    stream_between(&late, &orion).await;
    sleep(A_WHILE).await;
    assert!(atlas.links().borrow().is_empty());

    network.unsplit(&[atlas.machine().clone()]);
    until(&atlas, |links| links.len() == 3).await;
}

#[tokio::test(start_paused = true)]
async fn reconnects_after_a_dropped_connection() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    let (mut from_atlas, _at_orion) = stream_between(&atlas, &orion).await;

    network.drop_connection(atlas.machine(), orion.machine());

    assert!(from_atlas.recv.read_u8().await.is_err());
    stream_between(&atlas, &orion).await;
}

#[tokio::test(start_paused = true)]
async fn accepts_the_lower_key_again_after_it_restarts() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);

    restart(&network, atlas, &orion).await;
}

#[tokio::test(start_paused = true)]
async fn accepts_the_higher_key_again_after_it_restarts() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);

    restart(&network, orion, &atlas).await;
}

/// As after a power cut: the machine that stays is not told.
async fn restart(network: &MemoryNetwork, stopping: Mesh, staying: &Mesh) {
    let key = &stopping.machine().clone();
    let other = staying.machine();
    stream_between(staying, &stopping).await;

    network.cut(key, other);
    drop(stopping);

    let restarted = network.start(key.clone());
    restarted.set_network(only(&[other]));
    network.heal(key, other);

    stream_between(&restarted, staying).await;
}

#[tokio::test(start_paused = true)]
async fn keeps_the_first_connection_when_both_machines_dial() {
    for head_start in [-900_i64, -300, 0, 300, 900] {
        let network = MemoryNetwork::new();
        let [atlas, orion] = secrets::<2>().map(|secret| network.start(secret.machine()));
        let (one, other) = keys(&atlas, &orion);
        let wait =
            |milliseconds: i64| sleep(Duration::from_millis(milliseconds.max(0).unsigned_abs()));

        network.delay(one, other, Duration::from_millis(200));
        tokio::join!(
            async {
                wait(-head_start).await;
                atlas.set_network(only(&[other]));
            },
            async {
                wait(head_start).await;
                orion.set_network(only(&[one]));
            },
        );

        let (mut from_atlas, mut at_orion) = stream_between(&atlas, &orion).await;
        sleep(A_WHILE).await;
        say(&mut from_atlas, b"kept").await;
        hears(&mut at_orion, b"kept").await;
    }
}

/// The higher key gives up at every possible moment of the greeting.
#[tokio::test(start_paused = true)]
async fn leaves_no_false_link_when_a_greeting_is_abandoned() {
    for abandoned_after in (0..1500).step_by(50) {
        let network = MemoryNetwork::new();
        let [atlas, orion] = secrets::<2>().map(|secret| network.start(secret.machine()));
        let (one, other) = keys(&atlas, &orion);

        network.delay(one, other, Duration::from_millis(200));
        atlas.set_network(only(&[other]));
        orion.set_network(only(&[one]));
        sleep(Duration::from_millis(abandoned_after)).await;
        orion.set_network(only(&[]));
        sleep(Duration::from_secs(1)).await;
        assert!(atlas.links().borrow().is_empty());

        orion.set_network(only(&[one]));
        stream_between(&atlas, &orion).await;
    }
}

#[tokio::test(start_paused = true)]
async fn streams_nobody_accepts_end_with_their_connection() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    connected(&orion, atlas.machine()).await;
    let mut unaccepted = Vec::new();

    for _ in 0..200 {
        unaccepted.push(
            orion
                .open(atlas.machine(), "old", Priority::Low)
                .await
                .unwrap(),
        );
    }

    sleep(A_WHILE).await;
    network.drop_connection(atlas.machine(), orion.machine());
    sleep(A_WHILE).await;
    let _new = orion
        .open(atlas.machine(), "new", Priority::Low)
        .await
        .unwrap();

    let mut old = 0;

    while atlas.accept().await.name == "old" {
        old += 1;
    }

    assert!(old < unaccepted.len());
}

#[tokio::test(start_paused = true)]
async fn refuses_a_name_that_is_too_long() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = machines(&network);
    connected(&atlas, orion.machine()).await;

    let name = "n".repeat(256);
    let opened = atlas.open(orion.machine(), &name, Priority::Low).await;

    assert!(matches!(opened, Err(OpenError::NameTooLong)));
}

#[tokio::test(start_paused = true)]
async fn connects_to_a_resting_machine_only_for_a_call() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = secrets::<2>().map(|secret| network.start(secret.machine()));
    let calling = |machine: &MachineId| Network {
        called: BTreeSet::from([machine.clone()]),
        ..only(&[machine])
    };
    atlas.set_network(calling(orion.machine()));
    orion.set_network(calling(atlas.machine()));

    sleep(A_WHILE).await;
    assert!(atlas.links().borrow().is_empty());

    atlas.call(orion.machine()).await.unwrap();
    connected(&orion, atlas.machine()).await;

    network.drop_connection(atlas.machine(), orion.machine());
    lost(&atlas, orion.machine()).await;
    sleep(A_WHILE).await;
    assert!(atlas.links().borrow().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_call_that_nobody_answers_fails() {
    let network = MemoryNetwork::new();
    let [atlas, orion] = secrets::<2>().map(|secret| secret.machine());
    let atlas = network.start(atlas);
    atlas.set_network(only(&[&orion]));

    assert!(matches!(
        atlas.call(&orion).await,
        Err(OpenError::NotConnected)
    ));
}

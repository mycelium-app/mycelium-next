#![allow(clippy::unwrap_used)]

#[path = "../tests/network/mod.rs"]
mod network;

use std::{fs, time::Duration};

use network::{ATLAS, CEDAR, MAPLE, Name, Network, ORION, WILLOW, id, set_machine};
use openraft::{alias::VoteOf, async_runtime::WatchReceiver, raft::VoteRequest};
use runtime_protocol::settings::Role;
use rusqlite::Connection;
use tokio::{
    task::JoinHandle,
    time::{Instant, sleep, timeout},
};

use crate::{
    Ledger, LedgerError, LedgerKey,
    ledger::write_first,
    renewal::RenewalRequest,
    voter::{DISK_IS_SLOW_AFTER, Question, SAVED_WITHIN, Seat, Types, Voter},
};

/// Until every node has heard that the last change was agreed.
const SETTLES_WITHIN: Duration = Duration::from_secs(2);

async fn takes(network: &Network, of: Name, each: Duration) {
    let slow = async |ledger: &Ledger| ledger.voter().store.disk().takes(each);
    network.with(of, slow).await.unwrap();
}

async fn stands_still(network: &Network, of: Name, stands_still: bool) {
    let stop = async |ledger: &Ledger| ledger.voter().store.disk().stands_still(stands_still);
    network.with(of, stop).await.unwrap();
}

fn change(network: &Network, by: Name, value: &'static str) -> JoinHandle<Result<(), LedgerError>> {
    let network = network.clone();
    tokio::spawn(async move {
        let set = async |ledger: &Ledger| ledger.set_secret("secret", None, Some(value)).await;
        network.with(by, set).await.unwrap()
    })
}

/// Opens what the disk had at this moment, as after a power cut.
fn after_a_power_cut<T>(network: &Network, of: Name, read: impl FnOnce(&Connection) -> T) -> T {
    let copy = tempfile::tempdir().unwrap();
    let path = network.path(of);
    let to = copy.path().join("copy.db");
    fs::copy(&path, &to).unwrap();
    fs::copy(path.with_extension("db-wal"), to.with_extension("db-wal")).unwrap();
    read(&Connection::open(to).unwrap())
}

fn last_entry(database: &Connection) -> u64 {
    let last = "SELECT MAX(position) FROM log";
    let last: i64 = database.query_row(last, [], |row| row.get(0)).unwrap();
    last as u64
}

fn saved_vote(database: &Connection) -> VoteOf<Types> {
    let vote = "SELECT value FROM meta WHERE name = 'vote'";
    let vote: String = database.query_row(vote, [], |row| row.get(0)).unwrap();
    serde_json::from_str(&vote).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_change_waits_for_a_disk_that_stands_still_for_eleven_seconds() {
    for slow in [ATLAS, ORION] {
        for by in [ATLAS, ORION] {
            let network = Network::alone().await;
            network.add_control_plane_node(ORION).await;
            stands_still(&network, slow, true).await;
            let changing = change(&network, by, "after");
            sleep(Duration::from_secs(11)).await;
            assert!(!changing.is_finished(), "{by} did not wait for {slow}");

            stands_still(&network, slow, false).await;

            changing.await.unwrap().unwrap();
            network.secret_arrives(ATLAS, "after").await;
            network.secret_arrives(ORION, "after").await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_joins_and_changes_are_made_while_each_write_takes_long() {
    let each = Duration::from_millis(600);
    let network = Network::alone().await;
    network.add_control_plane_node(ORION).await;
    takes(&network, ATLAS, each).await;
    takes(&network, ORION, each).await;
    network.start(WILLOW).await;
    takes(&network, WILLOW, each).await;

    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::ControlPlane).await
        })
        .await;
    for (by, value) in [(ORION, "one"), (ATLAS, "two"), (ORION, "three")] {
        change(&network, by, value).await.unwrap().unwrap();
    }

    network.secret_arrives(WILLOW, "three").await;
}

#[tokio::test(start_paused = true)]
async fn another_node_leads_while_the_disk_of_the_leader_stands_still() {
    let network = Network::three().await;
    let leader = network.leader_among(&[ATLAS]).await;
    network.set_secret(leader, "before").await;
    sleep(SETTLES_WITHIN).await;
    stands_still(&network, leader, true).await;
    let began = Instant::now();
    let changing = change(&network, leader, "after");
    sleep(Duration::from_secs(5)).await;
    assert!(network.leads(ORION));

    let renew = async |ledger: &Ledger| {
        let request = RenewalRequest { seen: None };
        ledger.renew(&id(ORION), request).await
    };
    while !changing.is_finished() {
        assert!(began.elapsed() < SAVED_WITHIN + Duration::from_secs(5));
        network.with(ORION, renew).await.unwrap().unwrap();
        sleep(Duration::from_secs(1)).await;
    }

    let result = changing.await.unwrap();
    assert!(matches!(result, Err(LedgerError::SlowDisk)), "{result:?}");
    assert!(began.elapsed() >= SAVED_WITHIN);

    network.set_secret(ORION, "later").await;
    stands_still(&network, leader, false).await;
    network.secret_arrives(leader, "later").await;
}

#[tokio::test(start_paused = true)]
async fn a_change_is_only_confirmed_once_most_disks_have_it() {
    let network = Network::alone().await;
    network.add_control_plane_node(ORION).await;
    network.set_secret(ATLAS, "before").await;
    network.secret_arrives(ORION, "before").await;
    let before = network.facts(ATLAS).at;
    stands_still(&network, ORION, true).await;

    let changing = change(&network, ATLAS, "after");
    sleep(Duration::from_secs(8)).await;

    assert!(!changing.is_finished());
    assert_eq!(network.facts(ATLAS).secrets["secret"], "before");
    assert_eq!(after_a_power_cut(&network, ORION, last_entry), before);

    stands_still(&network, ORION, false).await;
    changing.await.unwrap().unwrap();

    let confirmed = network.facts(ATLAS).at;
    assert!(confirmed > before);
    for node in [ATLAS, ORION] {
        assert!(after_a_power_cut(&network, node, last_entry) >= confirmed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_vote_is_only_given_once_the_disk_has_it() {
    const TERM: u64 = 100;
    let network = Network::three().await;
    sleep(SETTLES_WITHIN).await;
    network.cut_off(ORION);
    sleep(Duration::from_secs(10)).await;
    stands_still(&network, ORION, true).await;
    let asking = tokio::spawn({
        let network = network.clone();
        async move {
            let ask = async |ledger: &Ledger| {
                let last = ledger.voter().raft.metrics().borrow_watched().last_applied;
                let vote = VoteOf::<Types>::new(TERM, id(ATLAS));
                let question = Question::Vote(VoteRequest::new(vote, last));
                let question = serde_json::to_vec(&question).unwrap();
                ledger.voter().answer(&question).await
            };
            network.with(ORION, ask).await.unwrap()
        }
    });
    sleep(Duration::from_secs(4)).await;
    assert!(!asking.is_finished());
    assert!(
        after_a_power_cut(&network, ORION, saved_vote)
            .leader_id
            .term
            < TERM
    );

    stands_still(&network, ORION, false).await;

    let answer = timeout(Duration::from_secs(5), asking).await.unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&answer.unwrap().unwrap()).unwrap();
    assert_eq!(answer["vote_granted"], true, "{answer}");
    assert_eq!(
        after_a_power_cut(&network, ORION, saved_vote)
            .leader_id
            .term,
        TERM
    );
}

#[tokio::test(start_paused = true)]
async fn a_power_cut_before_old_entries_are_removed_loses_nothing() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "before").await;
    let raft = network
        .with(ATLAS, async |ledger| ledger.voter().raft.clone())
        .await
        .unwrap();
    let last = raft.metrics().borrow_watched().last_applied.unwrap().index;
    stands_still(&network, ATLAS, true).await;
    raft.trigger().snapshot().await.unwrap();
    let purged = raft.wait(Some(Duration::from_secs(5)));
    let purged = purged.metrics(
        |now| now.purged.is_some_and(|purged| purged.index >= last),
        "openraft to count the entries as removed",
    );
    purged.await.unwrap();

    let (path, copy) = (network.path(ATLAS), tempfile::tempdir().unwrap());
    let kept = after_a_power_cut(&network, ATLAS, |database| {
        let kept = copy.path().join("kept.db");
        let copied = database.execute("VACUUM INTO ?1", [kept.to_str().unwrap()]);
        copied.unwrap();
        kept
    });
    assert!(last_entry(&Connection::open(&kept).unwrap()) >= last);

    drop(raft);
    stands_still(&network, ATLAS, false).await;
    network.stop(ATLAS).await;
    for beside in ["db-wal", "db-shm"] {
        let _ = fs::remove_file(path.with_extension(beside));
    }

    fs::copy(kept, &path).unwrap();
    network.start(ATLAS).await;

    network.secret_arrives(ATLAS, "before").await;
    network.set_secret(ATLAS, "after").await;
    network.secret_arrives(ATLAS, "after").await;
}

#[tokio::test(start_paused = true)]
async fn a_network_starts_on_a_disk_that_stands_still_for_eleven_seconds() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("atlas.db");
    let (voter, _delivery) = Voter::open(id(ATLAS), Seat::ControlPlane, &path)
        .await
        .unwrap();
    let store = voter.store.clone();
    store.disk().stands_still(true);
    let starting = tokio::spawn(async move {
        write_first(voter, &id(ATLAS), &LedgerKey::generate(), Vec::new()).await
    });
    sleep(Duration::from_secs(11)).await;
    assert!(!starting.is_finished());

    store.disk().stands_still(false);
    drop(store);

    let voter = starting.await.unwrap().unwrap();
    voter.close().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn starting_a_network_gives_up_on_a_disk_that_never_answers() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("atlas.db");
    let (voter, _delivery) = Voter::open(id(ATLAS), Seat::ControlPlane, &path)
        .await
        .unwrap();
    voter.store.disk().stands_still(true);
    let began = Instant::now();

    let key = LedgerKey::generate();
    let started = write_first(voter, &id(ATLAS), &key, Vec::new()).await;

    assert!(matches!(started, Err(LedgerError::SlowDisk)));
    assert!(began.elapsed() >= SAVED_WITHIN);
    assert!(began.elapsed() < Duration::from_secs(60));
}

#[tokio::test(start_paused = true)]
async fn a_change_of_leader_does_not_look_like_a_loss() {
    let network = Network::three().await;
    network.leader_among(&[ATLAS]).await;
    for name in [ATLAS, ORION] {
        takes(&network, name, Duration::from_millis(200)).await;
    }

    for (old, new) in [(ATLAS, ORION), (ORION, ATLAS)] {
        sleep(Duration::from_secs(20)).await;
        let hand_over = async |ledger: &Ledger| {
            let trigger = ledger.voter().raft.trigger();
            trigger.transfer_leader(id(new)).await
        };
        network.with(old, hand_over).await.unwrap().unwrap();
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(3) {
            for name in [ATLAS, ORION] {
                let asked = network.with(name, async |ledger: &Ledger| ledger.is_in_touch());
                let is_in_touch = asked.await.unwrap();
                assert!(is_in_touch, "{name} after {:?}", began.elapsed());
            }

            sleep(Duration::from_millis(1)).await;
        }

        assert!(network.leads(new));
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_cannot_catch_up_says_whether_it_lost_the_others() {
    let within = Duration::from_secs(10);
    let network = Network::alone().await;
    network.add_control_plane_node(ORION).await;
    network.set_secret(ATLAS, "before").await;
    sleep(SETTLES_WITHIN).await;
    let catch_up = async |ledger: &Ledger| ledger.catch_up(within).await;
    network.with(ORION, catch_up).await.unwrap().unwrap();

    stands_still(&network, ATLAS, true).await;
    let changing = change(&network, ATLAS, "after");
    sleep(Duration::from_millis(100)).await;
    let behind = network.with(ORION, catch_up).await.unwrap();
    assert!(matches!(behind, Err(LedgerError::Behind)), "{behind:?}");

    network.cut_off(ORION);
    let lost = network.with(ORION, catch_up).await.unwrap();
    assert!(matches!(lost, Err(LedgerError::Unavailable)), "{lost:?}");
    changing.abort();
}

#[tokio::test(start_paused = true)]
async fn a_slow_disk_does_not_hide_that_the_other_nodes_are_out_of_reach() {
    let network = Network::three().await;
    let leader = network.leader_among(&[ATLAS]).await;
    network.set_secret(leader, "before").await;
    sleep(SETTLES_WITHIN).await;
    network.cut_off(leader);
    stands_still(&network, leader, true).await;
    let began = Instant::now();

    let result = change(&network, leader, "after").await.unwrap();

    assert!(
        matches!(result, Err(LedgerError::Unavailable)),
        "{result:?}"
    );
    assert!(began.elapsed() < Duration::from_secs(20));
}

#[tokio::test(start_paused = true)]
async fn a_node_that_is_out_of_reach_is_not_asked_to_lead() {
    let nodes = [ATLAS, ORION, WILLOW, CEDAR, MAPLE];
    let network = Network::alone().await;
    for node in &nodes[1..] {
        network.add_control_plane_node(node).await;
    }

    let leader = network.leader_among(&[ATLAS]).await;
    network.set_secret(leader, "before").await;
    sleep(SETTLES_WITHIN).await;
    let mut others: Vec<_> = nodes.into_iter().filter(|node| *node != leader).collect();
    others.sort_by_key(|node| id(node));
    network.cut_off(others[0]);
    sleep(Duration::from_secs(3)).await;
    stands_still(&network, leader, true).await;
    let snapshot = async |ledger: &Ledger| ledger.voter().raft.trigger().snapshot().await;
    network.with(leader, snapshot).await.unwrap().unwrap();
    sleep(DISK_IS_SLOW_AFTER + Duration::from_secs(1)).await;

    assert!(network.leads(others[1]));
    network.set_secret(others[1], "later").await;
}

#[tokio::test(start_paused = true)]
async fn closing_tells_of_a_write_that_failed_meanwhile() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "before").await;
    network.stop(ATLAS).await;
    let path = network.path(ATLAS);
    let opened = Ledger::open(id(ATLAS), network.key(), &path).await;
    let (ledger, _delivery) = opened.unwrap();
    sleep(Duration::from_secs(5)).await;
    let store = ledger.voter().store.clone();
    store.disk().stands_still(true);
    ledger.voter().raft.trigger().snapshot().await.unwrap();
    sleep(Duration::from_secs(1)).await;
    let refuse =
        "CREATE TRIGGER refuse BEFORE DELETE ON log BEGIN SELECT RAISE(ABORT, 'no room'); END";
    Connection::open(&path)
        .unwrap()
        .execute_batch(refuse)
        .unwrap();

    let closing = tokio::spawn(ledger.close());
    sleep(Duration::from_secs(1)).await;
    store.disk().stands_still(false);
    drop(store);

    let error = closing.await.unwrap().unwrap_err().to_string();
    assert!(error.contains("no room"), "{error}");
}

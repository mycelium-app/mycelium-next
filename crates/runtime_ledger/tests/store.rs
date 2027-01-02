#![allow(clippy::unwrap_used)]

mod network;

use std::{collections::BTreeSet, fs, path::Path, time::Duration};

use network::{
    ARBITER, ATLAS, LONG_ENOUGH, Name, Network, ORION, Trouble, WILLOW, anyone, eventually, id,
    machine, set, set_group, set_machine,
};
use runtime_ledger::{
    Facts, Ledger, LedgerError, LedgerKey, Limit, NewChat, News, Page, Refusal, WriteId,
    renewal::{RenewalRequest, RightToRun},
};
use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    id::{AppId, ChatId, GroupId},
    raw::RawJson,
    settings::{Role, SettingId},
};
use tokio::time::{Instant, sleep, timeout};

const NETWORK: [Scope; 1] = [Scope::Network];

fn swarm() -> AppId {
    AppId::new("swarm")
}

fn at(scope: Scope, key: &str) -> Address {
    Address {
        scope,
        key: key.to_owned(),
    }
}

fn put(key: &str, value: &str, expects: Expects) -> Change {
    Change {
        address: at(Scope::Network, key),
        value: Some(RawJson::of(&value).unwrap()),
        expects,
    }
}

fn delete(key: &str, expects: Expects) -> Change {
    Change {
        address: at(Scope::Network, key),
        value: None,
        expects,
    }
}

async fn write(network: &Network, by: Name, changes: &[Change]) -> Result<u64, LedgerError> {
    let written = network.with(by, async |ledger| {
        ledger.write_records(&swarm(), changes, anyone).await
    });
    written.await.unwrap()
}

async fn write_once(
    network: &Network,
    by: Name,
    change: &Change,
    id: WriteId,
    tried_since: Option<Instant>,
) -> Result<u64, LedgerError> {
    let (app, changes) = (swarm(), std::slice::from_ref(change));
    let written = network.with(by, async |ledger| {
        let written = ledger.write_records_once(&app, changes, id, tried_since, anyone);
        written.await
    });
    written.await.unwrap()
}

async fn read(network: &Network, by: Name, key: &str) -> Option<Record> {
    let address = at(Scope::Network, key);
    network
        .change(by, async |ledger| ledger.record(&swarm(), &address))
        .await
}

async fn news(network: &Network, by: Name, since: Option<u64>) -> News {
    let scopes = BTreeSet::from(NETWORK);
    network
        .change(by, async |ledger| {
            ledger.records_since(&swarm(), &scopes, "", since)
        })
        .await
}

fn keys(records: &[Record]) -> Vec<&str> {
    let keys = records.iter().map(|record| record.address.key.as_str());
    keys.collect()
}

fn refusal(result: Result<u64, LedgerError>) -> Refusal {
    match result {
        Err(LedgerError::Refused(refusal)) => refusal,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn only_one_of_two_nodes_claims_a_record() {
    let network = Network::three().await;
    for run in 0..10 {
        let key = format!("runs/{run}");
        let claims = [ATLAS, ORION].map(|name| [put(&key, name, Expects::Nothing)]);

        let (atlas, orion) = tokio::join!(
            write(&network, ATLAS, &claims[0]),
            write(&network, ORION, &claims[1]),
        );

        let (winner, version, loser) = match (atlas, orion) {
            (Ok(version), lost) => (ATLAS, version, lost),
            (lost, Ok(version)) => (ORION, version, lost),
            (atlas, orion) => panic!("nobody won: {atlas:?}, {orion:?}"),
        };
        assert_eq!(refusal(loser), Refusal::RecordChanged);
        let claimed = read(&network, winner, &key).await.unwrap();
        assert_eq!(claimed.value.read::<String>().unwrap(), winner);
        assert_eq!(claimed.version, version);
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_was_cut_off_can_wait_for_what_another_one_saw() {
    let network = Network::three().await;
    let chat = ChatId::generate();
    network.cut_off(ORION);
    network.leader_among(&[ATLAS]).await;
    network
        .change(ATLAS, async |ledger| {
            ledger
                .create_chat(chat, &NewChat::default(), &id(ATLAS), anyone)
                .await
        })
        .await;
    let written = write(&network, ATLAS, &[put("a", "one", Expects::Nothing)]).await;
    let seen = network.facts(ATLAS).at;
    assert_eq!(written.unwrap(), seen);

    let waited = network.with(ORION, async |ledger| {
        let waiting = ledger.has_reached(seen);
        tokio::pin!(waiting);
        assert!(timeout(LONG_ENOUGH, &mut waiting).await.is_err());
        network.heal();
        timeout(LONG_ENOUGH, waiting).await.unwrap();
        ledger.facts().unwrap()
    });

    let facts = waited.await.unwrap();
    assert!(facts.at >= seen);
    assert_eq!(facts.chats[&chat].owner, id(ATLAS));
    assert!(read(&network, ORION, "a").await.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_write_whose_answer_is_lost_counts_once() {
    let network = Network::three().await;
    network.trouble(
        7,
        Trouble {
            lost: 20,
            repeated: 50,
            longest_delay: 100,
        },
    );

    let mut written = 0;
    for run in 0..100 {
        let key = format!("runs/{run}");
        for by in [ATLAS, ORION] {
            let key = format!("{key}/{by}");
            match write(&network, by, &[put(&key, by, Expects::Nothing)]).await {
                Ok(version) => {
                    written += 1;
                    let now = read(&network, by, &key).await.unwrap();
                    assert_eq!(now.version, version);
                }
                Err(LedgerError::Unavailable | LedgerError::SlowDisk) => {}
                Err(error) => panic!("{key}: {error}"),
            }
        }
    }

    assert!(written > 100, "only {written} writes were made");
}

#[tokio::test(start_paused = true)]
async fn a_refused_write_changes_nothing() {
    let network = Network::three().await;
    let first = write(&network, ATLAS, &[put("a", "1", Expects::Nothing)]).await;
    let first = first.unwrap();
    let changes = [
        put("b", "new", Expects::Anything),
        delete("a", Expects::Version(first)),
        put("c", "new", Expects::Version(first)),
    ];

    let refused = write(&network, ATLAS, &changes).await;

    assert_eq!(refusal(refused), Refusal::RecordChanged);
    let all = news(&network, ATLAS, None).await.records;
    assert_eq!(keys(&all), ["a"]);
    assert_eq!(all[0].version, first);

    let not_allowed = network
        .with(ATLAS, async |ledger| {
            let changes = [put("a", "2", Expects::Anything)];
            let no_one = |_: &Facts| Err("not this machine".into());
            ledger.write_records(&swarm(), &changes, no_one).await
        })
        .await
        .unwrap();
    assert!(matches!(not_allowed, Err(LedgerError::NotAllowed(_))));
    assert_eq!(read(&network, ATLAS, "a").await.unwrap().version, first);
}

#[tokio::test(start_paused = true)]
async fn a_key_that_was_deleted_never_gets_an_old_version_again() {
    let network = Network::alone().await;
    let mut versions = Vec::new();
    for _ in 0..3 {
        versions.push(write(&network, ATLAS, &[put("a", "x", Expects::Nothing)]).await);
        versions.push(write(&network, ATLAS, &[delete("a", Expects::Anything)]).await);
    }

    network.stop(ATLAS).await;
    let (ledger, _delivery) = Ledger::start_over(
        id(ATLAS),
        machine(Role::ControlPlane),
        network.key(),
        &network.path(ATLAS),
        &network.path("new"),
    )
    .await
    .unwrap();
    let changes = [put("a", "x", Expects::Nothing)];
    versions.push(ledger.write_records(&swarm(), &changes, anyone).await);

    let versions: Vec<u64> = versions.into_iter().map(Result::unwrap).collect();
    assert!(
        versions.is_sorted_by(|one, next| one < next),
        "{versions:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn records_survive_a_restart_and_starting_over() {
    let network = Network::alone().await;
    let written = write(&network, ATLAS, &[put("a", "kept", Expects::Nothing)]).await;
    network.stop(ATLAS).await;
    network.start(ATLAS).await;
    let after_restart = read(&network, ATLAS, "a").await.unwrap();
    assert_eq!(after_restart.version, written.unwrap());

    network.stop(ATLAS).await;
    let (ledger, _delivery) = Ledger::start_over(
        id(ATLAS),
        machine(Role::ControlPlane),
        network.key(),
        &network.path(ATLAS),
        &network.path("new"),
    )
    .await
    .unwrap();

    let after_starting_over = ledger.record(&swarm(), &at(Scope::Network, "a"));
    assert_eq!(after_starting_over.unwrap(), Some(after_restart));
}

#[tokio::test(start_paused = true)]
async fn a_malformed_or_large_write_is_refused() {
    let network = Network::alone().await;
    let value = |bytes: usize| "x".repeat(bytes - 2);
    let put = |key: &str, value: &str| put(key, value, Expects::Anything);
    let many = |count: usize, bytes: usize| -> Vec<Change> {
        let keys = (0..count).map(|number| format!("{number:03}"));
        keys.map(|key| put(&key, &value(bytes))).collect()
    };
    let fits = [
        vec![put(&"k".repeat(200), "x")],
        vec![put("a", &value(64 * 1024))],
        many(100, 2),
        many(4, 64 * 1024 - 3),
    ];
    for changes in fits {
        write(&network, ATLAS, &changes).await.unwrap();
    }

    let refused = [
        (vec![], Refusal::EmptyWrite),
        (vec![put("", "x")], Refusal::BadKey),
        (vec![put("a\nb", "x")], Refusal::BadKey),
        (vec![put("a", "x"), put("a", "y")], Refusal::RepeatedAddress),
        (
            vec![put(&"k".repeat(201), "x")],
            Refusal::TooLarge(Limit::Key),
        ),
        (
            vec![put("a", &value(64 * 1024 + 1))],
            Refusal::TooLarge(Limit::Value),
        ),
        (many(101, 2), Refusal::TooLarge(Limit::Changes)),
        (many(4, 64 * 1024 - 2), Refusal::TooLarge(Limit::Write)),
    ];
    for (changes, why) in refused {
        assert_eq!(refusal(write(&network, ATLAS, &changes).await), why);
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_that_is_too_large_to_send_is_refused_and_leaves_nothing() {
    let network = Network::three().await;
    let id = SettingId::Group(Some(GroupId::generate()));
    let large = RawJson::of(&"x".repeat(13 * 1024 * 1024)).unwrap();
    for by in [ATLAS, ORION] {
        let change = async |ledger: &Ledger| {
            let changes = [(id.clone(), Some(large.clone()))];
            ledger.change_settings(&changes, &[], |_, _| Ok(())).await
        };

        let refused = network.with(by, change).await.unwrap();

        let refused = refusal(refused.map(|()| 0));
        assert_eq!(refused, Refusal::TooLarge(Limit::Change));
        write(&network, by, &[put("after", by, Expects::Anything)])
            .await
            .unwrap();
        assert!(!network.facts(by).settings.contains_key(&id));
    }
}

async fn fill(network: &Network, app: &AppId, count: usize, value: &str) {
    let numbers: Vec<usize> = (0..count).collect();
    for some in numbers.chunks(100) {
        let keys = some.iter().map(|number| format!("{number:05}"));
        let changes: Vec<Change> = keys
            .map(|key| put(&key, value, Expects::Anything))
            .collect();
        network
            .change(ATLAS, async |ledger| {
                ledger.write_records(app, &changes, anyone).await
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn deleting_what_is_not_there_changes_nothing() {
    let network = Network::three().await;
    let written = write(&network, ATLAS, &[put("a", "x", Expects::Nothing)]).await;
    let written = written.unwrap();
    network.stop(ATLAS).await;
    network.start(ATLAS).await;

    let missing = [delete("b", Expects::Anything)];
    let replaced = [put("a", "y", Expects::Version(written))];
    let (one, other) = tokio::join!(
        write(&network, ATLAS, &missing),
        write(&network, ATLAS, &replaced),
    );

    one.unwrap();
    let newest = other.unwrap();
    assert!(write(&network, ATLAS, &missing).await.unwrap() >= newest);
    assert_eq!(read(&network, ATLAS, "a").await.unwrap().version, newest);
}

#[tokio::test(start_paused = true)]
async fn an_app_stores_at_most_20_000_records() {
    let network = Network::alone().await;
    fill(&network, &swarm(), 20_000, "x").await;
    let one_more = put("one more", "x", Expects::Anything);

    let refused = write(&network, ATLAS, std::slice::from_ref(&one_more)).await;
    assert_eq!(refusal(refused), Refusal::TooLarge(Limit::Records));

    let instead = [delete("00000", Expects::Anything), one_more.clone()];
    write(&network, ATLAS, &instead).await.unwrap();
    network
        .change(ATLAS, async |ledger| {
            let other = AppId::new("memories");
            ledger.write_records(&other, &[one_more], anyone).await
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn an_app_stores_at_most_16_mib() {
    let network = Network::alone().await;
    let value = "x".repeat(64 * 1024 - 2);
    for number in 0..255 {
        let change = put(&format!("{number}"), &value, Expects::Anything);
        write(&network, ATLAS, &[change]).await.unwrap();
    }

    let last = put("last", &value, Expects::Anything);
    let refused = write(&network, ATLAS, std::slice::from_ref(&last)).await;
    assert_eq!(refusal(refused), Refusal::TooLarge(Limit::App));

    let instead = [delete("0", Expects::Anything), last];
    write(&network, ATLAS, &instead).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_removed_group_takes_its_records_with_it() {
    let network = Network::three().await;
    let (gone, stays) = (GroupId::generate(), GroupId::generate());
    let apps = [swarm(), AppId::new("memories")];
    let scopes = [
        Scope::Network,
        Scope::Group(None),
        Scope::Group(Some(gone)),
        Scope::Group(Some(stays)),
    ];
    let changes = scopes.map(|scope| Change {
        address: at(scope, "a"),
        value: Some(RawJson::of(&1).unwrap()),
        expects: Expects::Nothing,
    });
    network
        .change(ATLAS, async |ledger| {
            set_group(ledger, gone, false).await?;
            set_group(ledger, stays, false).await?;
            for app in &apps {
                ledger.write_records(app, &changes, anyone).await?;
            }

            set(ledger, SettingId::Group(Some(gone)), None).await
        })
        .await;

    for app in &apps {
        for by in [ATLAS, ORION] {
            let removed = async |ledger: &Ledger| {
                let all = ledger.records(app, &BTreeSet::from(scopes), "", None, 500);
                let left = all.unwrap().records.into_iter();
                let left: Vec<Scope> = left.map(|record| record.address.scope).collect();
                left == [scopes[0], scopes[1], scopes[3]]
            };
            let started = Instant::now();
            while !network.with(by, &removed).await.unwrap() {
                assert!(started.elapsed() < Duration::from_secs(10));
                sleep(Duration::from_millis(20)).await;
            }
        }
    }

    let late = Change {
        expects: Expects::Anything,
        ..changes[2].clone()
    };
    let refused = write(&network, ORION, &[late]).await;
    assert_eq!(refusal(refused), Refusal::UnknownGroup);
}

#[tokio::test(start_paused = true)]
async fn a_list_is_ordered_and_goes_on_where_it_stopped() {
    let network = Network::alone().await;
    let group = Scope::Group(None);
    let everywhere = [(Scope::Network, "b/2"), (group, "b/1"), (group, "a")];
    let mut changes: Vec<Change> = everywhere
        .map(|(scope, key)| Change {
            address: at(scope, key),
            value: Some(RawJson::of(&1).unwrap()),
            expects: Expects::Nothing,
        })
        .to_vec();
    changes.extend(["b/1", "a", "b", "c"].map(|key| put(key, "x", Expects::Nothing)));
    write(&network, ATLAS, &changes).await.unwrap();
    let scopes = BTreeSet::from([Scope::Network, group]);
    let list = async |after: Option<Address>| -> Page {
        network
            .change(ATLAS, async |ledger| {
                ledger.records(&swarm(), &scopes, "b/", after.as_ref(), 2)
            })
            .await
    };

    let first = list(None).await;
    let second = list(Some(first.records[1].address.clone())).await;
    let third = list(Some(second.records[0].address.clone())).await;

    assert_eq!(keys(&first.records), ["b/1", "b/2"]);
    assert!(first.has_more);
    assert_eq!(second.records[0].address, at(group, "b/1"));
    assert_eq!((second.records.len(), second.has_more), (1, false));
    assert_eq!(third, Page::default());
}

#[tokio::test(start_paused = true)]
async fn following_tells_what_changed_and_what_is_gone() {
    let network = Network::alone().await;
    let first = ["a", "b", "c"].map(|key| put(key, "1", Expects::Nothing));
    write(&network, ATLAS, &first).await.unwrap();
    let start = news(&network, ATLAS, None).await;
    assert!(start.is_everything);
    assert_eq!(keys(&start.records), ["a", "b", "c"]);

    write(&network, ATLAS, &[delete("b", Expects::Anything)])
        .await
        .unwrap();
    let again = [
        put("b", "2", Expects::Nothing),
        put("c", "2", Expects::Anything),
    ];
    write(&network, ATLAS, &again).await.unwrap();
    let version = write(&network, ATLAS, &[delete("a", Expects::Anything)]).await;
    let next = news(&network, ATLAS, Some(start.at)).await;

    assert!(!next.is_everything);
    assert_eq!(keys(&next.records), ["b", "c"]);
    assert_eq!(next.gone, [(at(Scope::Network, "a"), version.unwrap())]);
    let nothing = news(&network, ATLAS, Some(next.at)).await;
    assert!(!nothing.is_everything && nothing.records.is_empty() && nothing.gone.is_empty());
}

#[tokio::test(start_paused = true)]
async fn only_what_changed_wakes_who_waits_for_it() {
    let network = Network::alone().await;
    let (mut facts, mut records, mut others) = network
        .with(ATLAS, async |ledger| {
            (
                ledger.changes(),
                ledger.record_changes(swarm()),
                ledger.record_changes(AppId::new("memories")),
            )
        })
        .await
        .unwrap();
    let soon = Duration::from_secs(1);

    write(&network, ATLAS, &[put("a", "1", Expects::Nothing)])
        .await
        .unwrap();
    assert_eq!(tokio::time::timeout(soon, records.next()).await, Ok(true));
    assert!(tokio::time::timeout(soon, facts.next()).await.is_err());
    assert!(tokio::time::timeout(soon, others.next()).await.is_err());

    network.set_secret(ATLAS, "x").await;
    assert_eq!(tokio::time::timeout(soon, facts.next()).await, Ok(true));
    assert!(tokio::time::timeout(soon, records.next()).await.is_err());

    network.stop(ATLAS).await;
    assert!(!facts.next().await && !records.next().await);
}

#[tokio::test(start_paused = true)]
async fn a_node_knows_that_it_lost_the_others() {
    for alone in [ATLAS, ORION] {
        let network = Network::three().await;
        let is_in_touch = async |by: Name| {
            let asked = async |ledger: &Ledger| ledger.is_in_touch();
            network.with(by, asked).await.unwrap()
        };
        assert!(is_in_touch(alone).await);

        for other in [ATLAS, ORION, ARBITER] {
            if other != alone {
                network.cut(alone, other);
            }
        }

        sleep(Duration::from_secs(12)).await;
        assert!(!is_in_touch(alone).await, "{alone} did not notice");
        network.heal();
        sleep(Duration::from_secs(12)).await;
        assert!(is_in_touch(alone).await, "{alone} is not back");
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_was_cut_off_reads_its_last_copy_and_catches_up() {
    let network = Network::three().await;
    write(&network, ATLAS, &[put("a", "old", Expects::Nothing)])
        .await
        .unwrap();
    eventually_reads(&network, ORION, "a", "old").await;
    let before = news(&network, ORION, None).await;
    network.cut_off(ORION);

    for number in 0..150 {
        let value = number.to_string();
        write(&network, ATLAS, &[put("a", &value, Expects::Anything)])
            .await
            .unwrap();
    }

    write(&network, ATLAS, &[put("b", "new", Expects::Nothing)])
        .await
        .unwrap();
    let last = read(&network, ORION, "a").await.unwrap();
    assert_eq!(last.value.read::<String>().unwrap(), "old");
    let refused = write(&network, ORION, &[put("c", "x", Expects::Anything)]).await;
    assert!(matches!(refused, Err(LedgerError::Unavailable)));

    network.heal();
    eventually_reads(&network, ORION, "b", "new").await;
    eventually_reads(&network, ORION, "a", "149").await;
    let after = news(&network, ORION, Some(before.at)).await;
    assert_eq!(keys(&after.records), ["a", "b"]);
}

async fn eventually_reads(network: &Network, by: Name, key: &str, value: &str) {
    let started = Instant::now();
    loop {
        let now = read(network, by, key).await;
        if now.is_some_and(|now| now.value.read::<String>().unwrap() == value) {
            return;
        }

        assert!(started.elapsed() < network::LONG_ENOUGH, "{by}: {key}");
        sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_stores_records_it_cannot_read() {
    let network = Network::three().await;
    let secret = "only control plane nodes read this";
    write(&network, ATLAS, &[put(secret, secret, Expects::Nothing)])
        .await
        .unwrap();
    eventually("the arbiter to have the record", || {
        let database = rusqlite::Connection::open(network.path(ARBITER)).unwrap();
        let rows = database.query_row("SELECT count(*) FROM row", [], |row| row.get::<_, i64>(0));
        (rows == Ok(6)).then_some(())
    })
    .await;

    for suffix in ["", "-wal"] {
        let mut path = network.path(ARBITER).into_os_string();
        path.push(suffix);
        let disk = fs::read(path).unwrap_or_default();
        let mut parts = disk.windows(secret.len());
        assert!(!parts.any(|part| part == secret.as_bytes()));
    }
}

#[tokio::test(start_paused = true)]
async fn busy_apps_do_not_hold_up_the_right_to_run() {
    let network = Network::three().await;
    let chat = ChatId::generate();
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await?;
            ledger
                .create_chat(chat, &NewChat::default(), &id(WILLOW), anyone)
                .await
        })
        .await;
    let writers = [ATLAS, ORION].map(|by| {
        let network = network.clone();
        tokio::spawn(async move {
            loop {
                let _ = write(&network, by, &[put(by, "x", Expects::Anything)]).await;
            }
        })
    });

    let (started, mut right) = (Instant::now(), RightToRun::default());
    for _ in 0..50 {
        let (asked, request): (_, RenewalRequest) = right.ask(started.elapsed());
        let asked_at = Instant::now();
        let renewed = network.with(ORION, async |ledger| {
            ledger.renew(&id(WILLOW), request).await
        });
        right.renewed(asked, renewed.await.unwrap().unwrap());
        assert!(asked_at.elapsed() < Duration::from_millis(500));
    }

    for writer in writers {
        writer.abort();
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_that_another_node_made_is_not_made_again() {
    let network = Network::three().await;
    for (key, expects) in [("a", Expects::Nothing), ("b", Expects::Anything)] {
        let (began, id) = (Instant::now(), WriteId::generate());
        let mine = put(key, "mine", expects);
        let made = write_once(&network, ORION, &mine, id, None).await.unwrap();
        let theirs = put(key, "theirs", Expects::Version(made));
        write(&network, ATLAS, &[theirs]).await.unwrap();

        let again = write_once(&network, ATLAS, &mine, id, Some(began)).await;

        assert_eq!(again.unwrap(), made);
        let kept = read(&network, ATLAS, key).await.unwrap();
        assert_eq!(kept.value.read::<String>().unwrap(), "theirs");
    }
}

#[tokio::test(start_paused = true)]
async fn a_write_that_two_nodes_make_at_once_is_made_once() {
    let network = Network::three().await;
    for expects in [Expects::Nothing, Expects::Anything] {
        let (began, id) = (Instant::now(), WriteId::generate());
        let key = format!("{expects:?}");
        let mine = put(&key, "mine", expects);

        let (one, other) = tokio::join!(
            write_once(&network, ATLAS, &mine, id, None),
            write_once(&network, ORION, &mine, id, Some(began)),
        );

        let version = one.unwrap();
        assert_eq!(other.unwrap(), version);
        let kept = read(&network, ATLAS, &key).await.unwrap();
        assert_eq!(kept.version, version);
    }
}

#[tokio::test(start_paused = true)]
async fn a_node_that_cannot_rule_out_an_earlier_write_says_so() {
    let network = Network::three().await;
    let began = Instant::now();
    let [lost, last, new] = [(); 3].map(|()| WriteId::generate());
    let [a, b, c] = ["a", "b", "c"].map(|key| put(key, "x", Expects::Anything));
    write_once(&network, ATLAS, &a, lost, None).await.unwrap();
    let made = write_once(&network, ATLAS, &b, last, None).await.unwrap();
    sleep(Duration::from_secs(1)).await;
    network.stop(ORION).await;
    network.start(ORION).await;

    let unknown = write_once(&network, ORION, &a, lost, Some(began)).await;
    let known = write_once(&network, ORION, &b, last, Some(began)).await;
    assert!(
        matches!(unknown, Err(LedgerError::Unavailable)),
        "{unknown:?}"
    );
    assert_eq!(known.unwrap(), made);
    assert!(read(&network, ORION, "a").await.unwrap().version < made);

    sleep(Duration::from_secs(1)).await;
    let began = Instant::now();
    sleep(Duration::from_secs(1)).await;
    let written = write_once(&network, ORION, &c, new, Some(began)).await;
    written.unwrap();
    for number in 0..1_000 {
        let change = put("d", &number.to_string(), Expects::Anything);
        write(&network, ORION, &[change]).await.unwrap();
    }

    let forgotten = write_once(&network, ORION, &c, new, Some(began)).await;
    assert!(
        matches!(forgotten, Err(LedgerError::Unavailable)),
        "{forgotten:?}"
    );
}

/// The file is what `tests/write_older_file.rs` wrote with Mycelium Runtime
/// 5fc4b27.
#[tokio::test(start_paused = true)]
async fn a_file_from_before_there_were_records_still_opens() {
    let network = Network::alone().await;
    let path = network.path("older");
    let older = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/older/5fc4b27.db");
    fs::copy(older, &path).unwrap();

    let key = LedgerKey::from_bytes([7; 32]);
    let (ledger, _delivery) = Ledger::open(id(ATLAS), key, &path).await.unwrap();

    let facts = ledger.facts().unwrap();
    assert_eq!(facts.secrets["secret"], "kept");
    assert_eq!(facts.chats.len(), 1);
    let changes = [put("a", "x", Expects::Nothing)];
    let version = ledger.write_records(&swarm(), &changes, anyone).await;
    let record = ledger.record(&swarm(), &at(Scope::Network, "a")).unwrap();
    assert_eq!(record.unwrap().version, version.unwrap());
}

/// Prints what a change and a renewal cost while three apps store all they can.
#[tokio::test(start_paused = true)]
#[ignore = "measures instead of testing"]
async fn cost_of_full_stores() {
    let network = Network::alone().await;
    let measure = async |what: &str| {
        for (name, work) in [("change", true), ("renewal", false)] {
            let started = std::time::Instant::now();
            for number in 0..20 {
                network
                    .change(ATLAS, async |ledger| {
                        if work {
                            let value = number.to_string();
                            ledger.set_secret("secret", None, Some(&value)).await
                        } else {
                            let request = RenewalRequest { seen: Some(1) };
                            ledger.renew(&id(ATLAS), request).await.map(|_| ())
                        }
                    })
                    .await;
            }

            println!("{what}, one {name}: {:?}", started.elapsed() / 20);
        }
    };
    measure("empty stores").await;
    for app in ["swarm", "memories", "workspaces"] {
        fill(&network, &AppId::new(app), 20_000, &"x".repeat(800)).await;
    }

    measure("60,000 records").await;
    network.stop(ATLAS).await;
    let started = std::time::Instant::now();
    network.start(ATLAS).await;
    println!("opening 60,000 records: {:?}", started.elapsed());
}

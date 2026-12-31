#![allow(clippy::unwrap_used)]

mod network;

use std::time::Duration;

use network::{
    ARBITER, ATLAS, CEDAR, LONG_ENOUGH, MAPLE, Name, Network, ORION, WILLOW, anyone, eventually,
    id, machine, remove_machine, set_group, set_machine,
};
use runtime_ledger::{
    Ledger, LedgerError, LedgerKey, NewChat, Refusal, WhenCutOff,
    voter::{Seat, Voter},
};
use runtime_protocol::{
    id::{ChatId, GroupId, MachineId},
    settings::{Role, SettingId},
};
use tokio::time::{Instant, sleep};

fn all_but(gone: Name) -> Vec<Name> {
    [ATLAS, ORION, ARBITER]
        .into_iter()
        .filter(|id| *id != gone)
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_machine_alone_works_at_once_also_after_a_restart() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "first").await;
    network.stop(ATLAS).await;

    let started = Instant::now();
    network.start(ATLAS).await;
    network.set_secret(ATLAS, "second").await;

    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn a_copy_that_is_in_use_cannot_be_opened_twice() {
    let network = Network::alone().await;

    let second = Ledger::open(id(ATLAS), network.key(), &network.path(ATLAS)).await;

    assert!(second.is_err_and(|error| error.to_string().contains("already in use")));
}

#[tokio::test(start_paused = true)]
async fn any_one_machine_can_stop_and_return() {
    for gone in [ATLAS, ORION, ARBITER] {
        let network = Network::three().await;
        network.set_secret(ATLAS, "before").await;
        network.stop(gone).await;

        let started = Instant::now();
        let leader = network.leader_among(&all_but(gone)).await;
        println!("{gone:?} stopped: a leader after {:?}", started.elapsed());
        assert_ne!(leader, ARBITER);
        network.set_secret(leader, "without it").await;
        network.start(gone).await;

        for id in [ATLAS, ORION] {
            network.secret_arrives(id, "without it").await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_is_cut_off_cannot_make_changes_and_catches_up_later() {
    for lost in [ATLAS, ORION] {
        let network = Network::three().await;
        network.set_secret(ATLAS, "before").await;
        network.cut_off(lost);

        let alone = network
            .with(lost, async |ledger| {
                ledger
                    .set_secret("secret", None, Some("never agreed"))
                    .await
            })
            .await
            .unwrap();
        assert!(matches!(alone, Err(LedgerError::Unavailable)), "{alone:?}");
        let leader = network.leader_among(&all_but(lost)).await;
        assert_ne!(leader, ARBITER);
        network.set_secret(leader, "without it").await;

        network.heal();
        network.secret_arrives(lost, "without it").await;
    }
}

#[tokio::test(start_paused = true)]
async fn any_one_machine_can_be_removed_while_it_is_off() {
    for gone in [ATLAS, ORION, ARBITER] {
        let network = Network::three().await;
        network.stop(gone).await;
        let leader = network.leader_among(&all_but(gone)).await;

        network
            .change(leader, async |ledger| remove_machine(ledger, gone).await)
            .await;

        eventually("the voters to change", || {
            (!network.voters(leader).contains(&gone)).then_some(())
        })
        .await;
        network.set_secret(leader, "two left").await;
        network
            .change(leader, async |ledger| {
                let back = set_machine(ledger, gone, Role::Worker).await;
                assert!(matches!(
                    back,
                    Err(LedgerError::Refused(Refusal::MachineRemoved))
                ));
                Ok::<_, ()>(())
            })
            .await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_machine_that_never_appears_does_not_stop_the_others() {
    let network = Network::alone().await;
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, ORION, Role::ControlPlane).await
        })
        .await;
    sleep(Duration::from_secs(60)).await;

    network.set_secret(ATLAS, "still works").await;
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_passes_on_what_the_other_machine_missed_and_steps_back() {
    let network = Network::three().await;
    network.stop(ORION).await;
    network.set_secret(ATLAS, "orion missed this").await;
    network.stop(ATLAS).await;

    let started = Instant::now();
    network.start(ORION).await;
    let mut arbiter_led = Duration::ZERO;
    while !network.leads(ORION) {
        assert!(started.elapsed() < Duration::from_secs(25));
        if network.leads(ARBITER) {
            arbiter_led += Duration::from_millis(5);
        }

        sleep(Duration::from_millis(5)).await;
    }
    println!(
        "orion leads after {:?}, the arbiter led for {arbiter_led:?}",
        started.elapsed()
    );

    assert!(arbiter_led > Duration::ZERO);
    assert!(arbiter_led < Duration::from_secs(1));
    network.secret_arrives(ORION, "orion missed this").await;
    network.set_secret(ORION, "orion works").await;
    assert!(!network.leads(ARBITER));
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_steps_back_even_if_its_successor_vanishes_first() {
    for returns in [ORION, ATLAS] {
        let network = Network::three().await;
        network.stop(ORION).await;
        network.set_secret(ATLAS, "orion missed this").await;
        network.stop(ATLAS).await;
        network.start(ORION).await;
        network.leader_among(&[ARBITER]).await;
        network.stop(ORION).await;
        sleep(Duration::from_secs(30)).await;

        network.start(returns).await;

        let started = Instant::now();
        network.leader_among(&[returns]).await;
        println!("{returns:?} returned: leads after {:?}", started.elapsed());
        network.secret_arrives(returns, "orion missed this").await;
        network.set_secret(returns, "works").await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_far_behind_catches_up_from_the_arbiter_alone() {
    let network = Network::three().await;
    network.stop(ORION).await;
    for value in 0..150 {
        network.set_secret(ATLAS, &format!("value {value}")).await;
    }
    network.stop(ATLAS).await;

    network.start(ORION).await;

    network.leader_among(&[ORION]).await;
    network.secret_arrives(ORION, "value 149").await;
}

#[tokio::test(start_paused = true)]
async fn a_replaced_value_leaves_every_disk() {
    let network = Network::three().await;
    network.set_secret(ATLAS, "old").await;
    let values = |id| -> Vec<Vec<u8>> {
        let database = rusqlite::Connection::open(network.path(id)).unwrap();
        let mut statement = database.prepare("SELECT value FROM row").unwrap();
        let values = statement.query_map([], |row| row.get(0)).unwrap();
        values.map(Result::unwrap).collect()
    };
    let old = eventually("the arbiter to have the secret", || {
        Some(values(ARBITER)).filter(|values| values.len() == 5)
    })
    .await;

    network
        .change(ATLAS, async |ledger| {
            ledger.set_secret("secret", None, None).await
        })
        .await;
    network.stop(ORION).await;
    network.start(ORION).await;
    sleep(Duration::from_secs(190)).await;

    let kept = values(ARBITER);
    let gone: Vec<_> = old.iter().filter(|value| !kept.contains(value)).collect();
    assert_eq!(gone.len(), 1);
    for id in [ATLAS, ORION, ARBITER] {
        for suffix in ["", "-wal"] {
            let mut path = network.path(id).into_os_string();
            path.push(suffix);
            let disk = std::fs::read(path).unwrap_or_default();
            let raw = gone[0].as_slice();
            let text =
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD_NO_PAD, raw);
            for old in [raw, text.as_bytes()] {
                assert!(!disk.windows(old.len()).any(|part| part == old), "{id:?}");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn both_control_plane_nodes_can_change_things_at_once() {
    let network = Network::three().await;
    let from = |id: Name, name: &'static str| {
        let network = network.clone();
        async move {
            for value in 0..20 {
                let name = format!("{name} {value}");
                network
                    .change(id, async |ledger| {
                        ledger.set_secret(&name, None, Some("x")).await
                    })
                    .await;
            }
        }
    };

    tokio::join!(from(ATLAS, "atlas"), from(ORION, "orion"));

    for id in [ATLAS, ORION] {
        eventually("every secret", || {
            (network.facts(id).secrets.len() == 40).then_some(())
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_last_node_starts_a_new_network_from_its_copy() {
    let network = Network::three().await;
    network.set_secret(ATLAS, "kept").await;
    network.stop(ORION).await;
    network.stop(ARBITER).await;
    network.stop(ATLAS).await;

    let path = network.path("new");
    let (ledger, _delivery) = Ledger::start_over(
        id(ATLAS),
        machine(Role::ControlPlane),
        network.key(),
        &network.path(ATLAS),
        &path,
    )
    .await
    .unwrap();

    let facts = ledger.facts().unwrap();
    assert_eq!(facts.secrets["secret"], "kept");
    let machines: Vec<&MachineId> = facts.machines().map(|(id, _)| id).collect();
    assert_eq!(machines, [&id(ATLAS)]);
    assert!(facts.removed_machines.contains(&id(ORION)));
    ledger
        .set_secret("secret", None, Some("changed"))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn another_key_does_not_open_the_ledger() {
    let network = Network::alone().await;
    network.stop(ATLAS).await;

    let opened = Ledger::open(id(ATLAS), LedgerKey::generate(), &network.path(ATLAS)).await;

    assert!(matches!(opened, Err(LedgerError::Fact(_))));
    network.start(ATLAS).await;
}

#[tokio::test(start_paused = true)]
async fn a_ledger_whose_storage_failed_says_so_when_it_closes() {
    let network = Network::alone().await;
    network.stop(ATLAS).await;
    let path = network.path(ATLAS);
    let (ledger, _delivery) = Ledger::open(id(ATLAS), network.key(), &path).await.unwrap();
    let database = rusqlite::Connection::open(&path).unwrap();
    database.execute("DROP TABLE log", []).unwrap();
    let saved = ledger.set_secret("secret", None, Some("value")).await;
    assert!(saved.is_err());

    assert!(ledger.close().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_secret_saved_late_does_not_replace_a_newer_one() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "newer").await;

    network
        .change(ATLAS, async |ledger| {
            let late = ledger
                .set_secret("secret", Some("old"), Some("refreshed"))
                .await;
            assert!(matches!(
                late,
                Err(LedgerError::Refused(Refusal::SecretChanged))
            ));
            for _ in 0..2 {
                ledger
                    .set_secret("secret", Some("newer"), Some("newest"))
                    .await?;
            }
            Ok::<_, LedgerError>(())
        })
        .await;

    assert_eq!(network.facts(ATLAS).secrets["secret"], "newest");
}

#[tokio::test(start_paused = true)]
async fn a_machine_alone_can_be_replaced_once_the_new_one_votes() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "kept").await;
    let early = network
        .with(ATLAS, async |ledger| {
            set_machine(ledger, ORION, Role::ControlPlane).await?;
            remove_machine(ledger, ATLAS).await
        })
        .await
        .unwrap();
    assert!(matches!(
        early,
        Err(LedgerError::Refused(Refusal::LastControlPlane))
    ));

    network.start(ORION).await;
    eventually("orion to vote", || {
        network.voters(ATLAS).contains(ORION).then_some(())
    })
    .await;
    network
        .change(ORION, async |ledger| remove_machine(ledger, ATLAS).await)
        .await;

    eventually("orion to be alone", || {
        (network.leads(ORION) && network.voters(ORION).len() == 1).then_some(())
    })
    .await;
    network.stop(ATLAS).await;
    network.secret_arrives(ORION, "kept").await;
    network.set_secret(ORION, "works").await;
}

#[tokio::test(start_paused = true)]
async fn starting_over_needs_a_ledger_to_start_from() {
    let network = Network::alone().await;

    let started = Ledger::start_over(
        id(ATLAS),
        machine(Role::ControlPlane),
        network.key(),
        &network.path("missing"),
        &network.path("new"),
    )
    .await;

    assert!(matches!(started, Err(LedgerError::NothingToStartFrom)));
    assert!(!network.path("missing").exists());
}

#[tokio::test(start_paused = true)]
async fn two_machines_can_be_removed_at_once_while_one_of_them_is_off() {
    let network = Network::three().await;
    network.stop(ORION).await;
    let both = [ORION, ARBITER].map(|gone| (SettingId::Machine(id(gone)), None));

    network
        .change(ATLAS, async |ledger| {
            ledger.change_settings(&both, &[], |_, _| Ok(())).await
        })
        .await;

    eventually("atlas to be alone", || {
        (network.voters(ATLAS).len() == 1).then_some(())
    })
    .await;
    network.stop(ARBITER).await;
    network.set_secret(ATLAS, "works").await;
}

#[tokio::test(start_paused = true)]
async fn a_vote_that_is_still_needed_stays_until_the_other_machine_returns() {
    let network = Network::three().await;
    network.stop(ORION).await;

    network
        .change(ATLAS, async |ledger| remove_machine(ledger, ARBITER).await)
        .await;
    sleep(Duration::from_secs(60)).await;
    network.set_secret(ATLAS, "still works").await;
    network.start(ORION).await;

    eventually("the arbiter to lose its vote", || {
        (network.voters(ATLAS).len() == 2).then_some(())
    })
    .await;
    network.secret_arrives(ORION, "still works").await;
}

#[tokio::test(start_paused = true)]
async fn a_chat_can_be_taken_over_after_starting_over() {
    let network = Network::alone().await;
    let (chat, group) = (ChatId::generate(), GroupId::generate());
    network
        .change(ATLAS, async |ledger| {
            set_group(ledger, group, false).await?;
            ledger
                .create_chat(
                    chat,
                    &NewChat {
                        group: Some(group),
                        ..NewChat::default()
                    },
                    &id(ATLAS),
                    anyone,
                )
                .await?;
            set_group(ledger, group, true).await
        })
        .await;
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

    let facts = ledger.facts().unwrap();
    assert_eq!(facts.chats[&chat].when_cut_off, WhenCutOff::Stops);
}

#[tokio::test(start_paused = true)]
async fn a_leader_that_is_cut_off_gives_up_on_a_change_from_another_node() {
    let network = Network::three().await;
    network.leader_among(&[ATLAS]).await;
    network.set_secret(ATLAS, "before").await;
    sleep(Duration::from_secs(2)).await;
    let asking = tokio::spawn({
        let network = network.clone();
        async move {
            let after =
                async |ledger: &Ledger| ledger.set_secret("secret", None, Some("after")).await;
            network.with(ORION, after).await
        }
    });
    sleep(Duration::from_millis(7)).await;
    network.cut_off(ATLAS);
    let cut_off = Instant::now();

    network.stop(ATLAS).await;

    assert!(cut_off.elapsed() > Duration::from_secs(5));
    let asked = asking.await.unwrap().unwrap();
    assert!(matches!(asked, Ok(()) | Err(LedgerError::Unavailable)));
}

#[tokio::test(start_paused = true)]
async fn a_node_beside_a_leader_without_a_majority_soon_says_that_nodes_are_out_of_reach() {
    let network = Network::alone().await;
    for node in [ORION, WILLOW, CEDAR] {
        network.add_control_plane_node(node).await;
    }

    network.set_secret(ATLAS, "before").await;
    let leader = network.leader_among(&[ATLAS]).await;
    let nodes = [ATLAS, ORION, WILLOW, CEDAR].into_iter();
    let others: Vec<_> = nodes.filter(|node| *node != leader).collect();
    for near in [leader, others[0]] {
        network.cut(near, others[1]);
        network.cut(near, others[2]);
    }

    let after = async |ledger: &Ledger| ledger.set_secret("secret", None, Some("after")).await;
    let asked = Instant::now();
    let beside = network.with(others[0], after).await.unwrap();
    assert!(
        matches!(beside, Err(LedgerError::Unavailable)),
        "{beside:?}"
    );
    assert!(asked.elapsed() < Duration::from_secs(25));

    let on_leader = network.with(leader, after).await.unwrap();
    assert!(matches!(on_leader, Err(LedgerError::Unavailable)));
    let asked = Instant::now();
    let behind_another = network.with(others[0], after).await.unwrap();
    assert!(
        matches!(behind_another, Err(LedgerError::Unavailable)),
        "{behind_another:?} after {:?}",
        asked.elapsed()
    );
    assert!(asked.elapsed() < Duration::from_secs(25));
}

#[tokio::test(start_paused = true)]
async fn a_leader_that_cannot_remove_old_entries_stops_leading_and_says_why() {
    let network = Network::three().await;
    let leader = network.leader_among(&[ATLAS]).await;
    network.set_secret(leader, "before").await;
    let database = rusqlite::Connection::open(network.path(leader)).unwrap();
    let refuse =
        "CREATE TRIGGER refuse BEFORE DELETE ON log BEGIN SELECT RAISE(ABORT, 'no room'); END";
    database.execute_batch(refuse).unwrap();

    sleep(Duration::from_secs(150)).await;
    assert!(network.leads(ORION));
    network.set_secret(ORION, "after").await;

    let set = async |ledger: &Ledger| ledger.set_secret("secret", None, Some("later")).await;
    let refused = network.with(leader, set).await.unwrap().unwrap_err();
    assert!(refused.to_string().contains("no room"), "{refused}");
}

#[tokio::test(start_paused = true)]
async fn only_machines_that_vote_or_will_are_told_who_the_members_are() {
    let network = Network::three().await;
    let atlas = network.leader_among(&[ATLAS]).await;
    network
        .change(atlas, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await
        })
        .await;
    assert!(network.tells_members(atlas, ORION).await);
    assert!(network.tells_members(atlas, ARBITER).await);
    assert!(!network.tells_members(atlas, WILLOW).await);

    network
        .change(atlas, async |ledger| remove_machine(ledger, ARBITER).await)
        .await;
    eventually("the arbiter to lose its place", || {
        (!network.members(atlas).contains(&ARBITER)).then_some(())
    })
    .await;

    assert!(!network.tells_members(atlas, ARBITER).await);
}

#[tokio::test(start_paused = true)]
async fn an_arbiter_that_was_removed_loses_touch() {
    let network = Network::three().await;
    let atlas = network.leader_among(&[ATLAS]).await;
    assert!(network.arbiter_is_in_touch());

    network
        .change(atlas, async |ledger| remove_machine(ledger, ARBITER).await)
        .await;

    eventually("the arbiter to lose touch", || {
        (!network.arbiter_is_in_touch()).then_some(())
    })
    .await;
    sleep(LONG_ENOUGH).await;
    assert!(!network.arbiter_is_in_touch());
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_was_away_does_not_bring_back_a_removed_one() {
    let network = Network::three().await;
    network.leader_among(&[ATLAS]).await;
    network.add_control_plane_node(WILLOW).await;
    network.add_control_plane_node(CEDAR).await;
    network.stop(ARBITER).await;
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, MAPLE, Role::ControlPlane).await
        })
        .await;
    eventually("cedar to hear of maple", || {
        network.members(CEDAR).contains(&MAPLE).then_some(())
    })
    .await;
    network.stop(CEDAR).await;
    network
        .change(ATLAS, async |ledger| remove_machine(ledger, MAPLE).await)
        .await;
    eventually("orion to forget maple", || {
        (!network.members(ORION).contains(&MAPLE)).then_some(())
    })
    .await;
    network.stop(ATLAS).await;
    network.stop(WILLOW).await;
    network.cut(ORION, CEDAR);

    network.start(ARBITER).await;
    network.start(CEDAR).await;

    let until = Instant::now() + LONG_ENOUGH;
    while Instant::now() < until {
        assert!(!network.members(ARBITER).contains(&MAPLE));
        assert!(!network.members(ORION).contains(&MAPLE));
        sleep(Duration::from_millis(20)).await;
    }
    assert!(network.members(CEDAR).contains(&MAPLE));
}

#[tokio::test(start_paused = true)]
async fn an_arbiter_asks_the_machines_it_was_told_about() {
    let network = Network::three().await;
    network.leader_among(&[ATLAS]).await;
    network.add_control_plane_node(WILLOW).await;
    network.stop(ARBITER).await;
    network.add_control_plane_node(CEDAR).await;
    eventually("orion to hear of cedar", || {
        network.members(ORION).contains(&CEDAR).then_some(())
    })
    .await;
    network.stop(ORION).await;
    network.add_control_plane_node(MAPLE).await;
    for apart in [ATLAS, WILLOW, MAPLE] {
        network.cut(ARBITER, apart);
    }
    for apart in [ATLAS, WILLOW, CEDAR, MAPLE] {
        network.cut(ORION, apart);
    }

    network.start(ORION).await;
    network.start(ARBITER).await;

    assert!(!network.members(ARBITER).contains(&CEDAR));
    eventually("the arbiter to hear of maple", || {
        network.members(ARBITER).contains(&MAPLE).then_some(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn a_voter_that_was_added_long_ago_does_not_need_who_let_it_in() {
    let network = Network::three().await;
    network.stop(ARBITER).await;

    let (arbiter, _outgoing) = Voter::open(id(ARBITER), Seat::Arbiter, &network.path(ARBITER))
        .await
        .unwrap();
    arbiter.joined_through(id(MAPLE));

    assert!(arbiter.members().contains(&id(ATLAS)));
    assert!(!arbiter.members().contains(&id(MAPLE)));
}

#[tokio::test(start_paused = true)]
async fn a_new_network_can_start_from_a_copy_of_a_ledger_in_use() {
    let network = Network::alone().await;
    network.set_secret(ATLAS, "copied").await;
    let copy = network.path("copy");
    let new = network.path("new");
    network
        .change(ATLAS, async |ledger| ledger.copy_to(&copy))
        .await;
    network.set_secret(ATLAS, "written later").await;

    let started = Ledger::start_over(
        id(ORION),
        machine(Role::ControlPlane),
        network.key(),
        &copy,
        &new,
    );
    let (ledger, _delivery) = started.await.unwrap();

    assert_eq!(ledger.facts().unwrap().secrets["secret"], "copied");
}

#[tokio::test(start_paused = true)]
async fn a_machine_can_restart_while_the_others_that_are_online_keep_the_vote() {
    async fn can_restart(network: &Network, machine: Name, online: &[Name]) -> bool {
        let online = online.iter().map(|name| id(name)).collect();
        let asked = network.with(ATLAS, async |ledger| {
            ledger.can_restart(&id(machine), &online)
        });
        asked.await.unwrap()
    }

    let network = Network::alone().await;
    assert!(can_restart(&network, ATLAS, &[ATLAS]).await);

    network.add_control_plane_node(ORION).await;
    assert!(can_restart(&network, ATLAS, &[ATLAS, ORION]).await);
    assert!(!can_restart(&network, ATLAS, &[ATLAS]).await);

    let network = Network::three().await;
    assert!(can_restart(&network, ORION, &[ATLAS, ORION, ARBITER]).await);
    assert!(!can_restart(&network, ORION, &[ATLAS, ORION]).await);
    assert!(can_restart(&network, WILLOW, &[ATLAS, ORION, WILLOW]).await);
}

#![allow(clippy::unwrap_used)]

mod network;

use std::{collections::BTreeSet, error::Error, time::Duration};

use network::{
    ARBITER, ATLAS, Name, Network, ORION, WILLOW, anyone, eventually, id, machine, remove_machine,
    set, set_group, set_machine,
};
use runtime_ledger::{
    Facts, LedgerError, NewChat, NewOwner, Refusal, WhenCutOff,
    renewal::{MayRun, OwnedChat, PAUSE_AFTER, Renewal, RightToRun, STOP_AFTER},
};
use runtime_protocol::{
    id::{ChatId, GroupId, Term},
    raw::RawJson,
    settings::{GroupPolicy, PlaceChoice, Role, SettingId},
};
use tokio::time::{Instant, sleep};

struct Worker {
    network: Network,
    me: Name,
    right: RightToRun,
    started: Instant,
}

impl Worker {
    fn new(network: &Network, me: Name, started: Instant) -> Self {
        Self {
            network: network.clone(),
            me,
            right: RightToRun::default(),
            started,
        }
    }

    async fn renew(&mut self, through: Name) -> Result<(), LedgerError> {
        let (asked, request) = self.right.ask(self.started.elapsed());
        let renewal = self
            .network
            .with(through, async |ledger| {
                ledger.renew(&id(self.me), request).await
            })
            .await
            .unwrap()?;
        self.right.renewed(asked, renewal);
        Ok(())
    }

    fn may_run(&self, chat: ChatId, term: Term) -> MayRun {
        self.right.may_run(chat, term, self.started.elapsed())
    }
}

async fn with_worker() -> (Network, Worker, ChatId) {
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
    let mut worker = Worker::new(&network, WILLOW, Instant::now());
    worker.renew(ORION).await.unwrap();
    (network, worker, chat)
}

async fn take_over(network: &Network, chat: ChatId, to: Name) -> Result<(), LedgerError> {
    let leader = network.leader_among(&[ATLAS, ORION]).await;
    network
        .with(leader, async |ledger| {
            ledger.take_over(chat, Term::FIRST, &id(to), anyone).await
        })
        .await
        .unwrap()
}

async fn stranded(network: &Network, by: Name) -> Vec<ChatId> {
    network
        .change(by, async |ledger| ledger.stranded_chats().await)
        .await
}

#[tokio::test(start_paused = true)]
async fn a_machine_alone_runs_its_chat_at_once_after_a_restart() {
    let network = Network::alone().await;
    let chat = ChatId::generate();
    network
        .change(ATLAS, async |ledger| {
            ledger
                .create_chat(chat, &NewChat::default(), &id(ATLAS), anyone)
                .await
        })
        .await;
    network.stop(ATLAS).await;

    let started = Instant::now();
    network.start(ATLAS).await;
    let mut atlas = Worker::new(&network, ATLAS, started);
    network.leader_among(&[ATLAS]).await;
    atlas.renew(ATLAS).await.unwrap();

    assert_eq!(atlas.may_run(chat, Term::FIRST), MayRun::Yes);
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[tokio::test(start_paused = true)]
async fn an_owner_out_of_contact_stops_before_another_machine_takes_over() {
    let (network, willow, chat) = with_worker().await;

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::Yes);
    sleep(PAUSE_AFTER).await;
    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::Pause);
    let early = take_over(&network, chat, ORION).await;
    assert!(matches!(
        early,
        Err(LedgerError::Refused(Refusal::OwnerMayBeRunning))
    ));

    eventually("the chat to be stranded", || {
        (willow.may_run(chat, Term::FIRST) == MayRun::No).then_some(())
    })
    .await;
    sleep(Duration::from_secs(1)).await;
    let leader = network.leader_among(&[ATLAS, ORION]).await;
    assert_eq!(stranded(&network, leader).await, [chat]);
    take_over(&network, chat, ORION).await.unwrap();

    let now = &network.facts(leader).chats[&chat];
    assert_eq!(
        (now.owner.clone(), now.term),
        (id(ORION), Term::FIRST.next())
    );
}

#[tokio::test(start_paused = true)]
async fn an_owner_that_returns_after_a_takeover_does_not_run_the_chat() {
    let (network, mut willow, chat) = with_worker().await;
    sleep(STOP_AFTER + Duration::from_secs(1)).await;
    take_over(&network, chat, ORION).await.unwrap();

    willow.renew(ATLAS).await.unwrap();

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);
    assert_eq!(willow.right.chats().count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_new_leader_waits_before_it_gives_chats_away() {
    let (network, _willow, chat) = with_worker().await;
    sleep(Duration::from_secs(29)).await;
    network.stop(ATLAS).await;
    network.leader_among(&[ORION]).await;
    sleep(Duration::from_secs(25)).await;

    assert!(stranded(&network, ORION).await.is_empty());
    let early = take_over(&network, chat, ORION).await;
    assert!(matches!(
        early,
        Err(LedgerError::Refused(Refusal::OwnerMayBeRunning))
    ));
    sleep(Duration::from_secs(6)).await;
    take_over(&network, chat, ORION).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_leader_that_is_cut_off_renews_nothing() {
    let (network, mut willow, _) = with_worker().await;
    network.cut_off(ATLAS);

    let renewed = willow.renew(ATLAS).await;

    assert!(renewed.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_leader_that_is_cut_off_does_not_judge_a_takeover_by_old_rules() {
    let (network, _willow, chat) = with_worker().await;
    network.leader_among(&[ATLAS]).await;
    sleep(STOP_AFTER + Duration::from_secs(1)).await;
    network.cut_off(ATLAS);

    let taken = network
        .with(ATLAS, async |ledger| {
            ledger
                .take_over(chat, Term::FIRST, &id(ORION), |_| Err("closed".into()))
                .await
        })
        .await
        .unwrap();

    assert!(matches!(
        taken,
        Err(LedgerError::NotLeading | LedgerError::Unavailable)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_given_up_chat_moves_at_once_and_does_not_come_back_by_itself() {
    let (network, mut willow, chat) = with_worker().await;
    willow.right.give_up(chat, Term::FIRST);
    willow.renew(ATLAS).await.unwrap();
    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);

    for _ in 0..2 {
        network
            .change(ORION, async |ledger| {
                ledger
                    .move_chat(chat, Term::FIRST, &id(ATLAS), anyone)
                    .await
            })
            .await;
    }
    assert_eq!(network.facts(ORION).chats[&chat].term, Term(2));

    network
        .change(ORION, async |ledger| {
            ledger.move_chat(chat, Term(2), &id(WILLOW), anyone).await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();
    assert_eq!(willow.may_run(chat, Term(3)), MayRun::Yes);
}

fn told(right: &mut RightToRun, at: u64, owned: &[(ChatId, Term)]) {
    let (asked, _) = right.ask(Duration::ZERO);
    let chats = owned.iter().map(|(chat, term)| OwnedChat {
        chat: *chat,
        term: *term,
        kind: None,
        place: PlaceChoice::default(),
        answers_since: None,
        stops_when_cut_off: true,
    });
    right.renewed(
        asked,
        Renewal {
            at,
            chats: Some(chats.collect()),
        },
    );
}

#[test]
fn giving_up_an_earlier_term_late_does_not_bring_a_chat_back() {
    let chat = ChatId::generate();
    let mut right = RightToRun::default();
    told(&mut right, 1, &[(chat, Term(3))]);

    right.give_up(chat, Term(3));
    right.give_up(chat, Term::FIRST);

    assert_eq!(right.may_run(chat, Term(3), Duration::ZERO), MayRun::No);
    assert_eq!(right.chats().count(), 0);
}

#[test]
fn a_chat_given_up_before_its_renewal_arrives_does_not_come_back() {
    let chat = ChatId::generate();
    let mut right = RightToRun::default();
    told(&mut right, 1, &[(chat, Term::FIRST)]);
    right.give_up(chat, Term(3));

    told(&mut right, 2, &[]);
    told(&mut right, 3, &[(chat, Term(3))]);
    assert_eq!(right.may_run(chat, Term(3), Duration::ZERO), MayRun::No);

    told(&mut right, 4, &[(chat, Term(5))]);
    assert_eq!(right.may_run(chat, Term(5), Duration::ZERO), MayRun::Yes);
}

#[tokio::test(start_paused = true)]
async fn an_answer_overtaken_by_a_later_one_is_ignored() {
    let (network, mut willow, chat) = with_worker().await;
    let (early, request) = willow.right.ask(willow.started.elapsed());
    let late_answer = network
        .change(ATLAS, async |ledger| {
            ledger.renew(&id(WILLOW), request).await
        })
        .await;
    network
        .change(ATLAS, async |ledger| ledger.delete_chat(chat, anyone).await)
        .await;
    willow.renew(ATLAS).await.unwrap();

    willow.right.renewed(early, late_answer);

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_keeps_working_offline_is_never_taken_over() {
    let (network, mut willow, chat) = with_worker().await;
    network
        .change(ATLAS, async |ledger| {
            ledger.set_keeps_working_offline(chat, true, anyone).await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();
    sleep(Duration::from_secs(600)).await;

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::Yes);
    let restarted: RightToRun =
        serde_json::from_str(&serde_json::to_string(&willow.right).unwrap()).unwrap();
    assert_eq!(
        restarted.may_run(chat, Term::FIRST, Duration::ZERO),
        MayRun::Yes
    );
    let taken = take_over(&network, chat, ORION).await;
    assert!(matches!(
        taken,
        Err(LedgerError::Refused(Refusal::OwnerMayBeRunning))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_chat_with_a_chosen_machine_waits_for_it_until_the_choice_is_taken_back() {
    let (network, mut willow, chat) = with_worker().await;
    let pinned = PlaceChoice {
        machine: Some(id(WILLOW)),
        policy: None,
    };
    network
        .change(ATLAS, async |ledger| {
            ledger.set_place(chat, &pinned, anyone).await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();
    sleep(Duration::from_secs(600)).await;

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::Yes);
    assert!(take_over(&network, chat, ORION).await.is_err());

    network
        .change(ATLAS, async |ledger| {
            ledger
                .set_place(chat, &PlaceChoice::default(), anyone)
                .await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();
    willow.renew(ATLAS).await.unwrap();
    sleep(Duration::from_secs(31)).await;
    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);
    take_over(&network, chat, ORION).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_owner_learns_the_chosen_place_and_every_later_owner_keeps_it() {
    let network = Network::three().await;
    let chat = ChatId::generate();
    let place = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::Isolated),
    };
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await?;
            ledger
                .create_chat(
                    chat,
                    &NewChat {
                        group: None,
                        place: place.clone(),
                        ..NewChat::default()
                    },
                    &id(WILLOW),
                    anyone,
                )
                .await
        })
        .await;
    let mut willow = Worker::new(&network, WILLOW, Instant::now());
    willow.renew(ATLAS).await.unwrap();
    let told = willow.right.chats().next().unwrap();
    assert_eq!(told.place, place);

    willow.right.give_up(chat, Term::FIRST);
    network
        .change(ATLAS, async |ledger| {
            ledger
                .move_chat(chat, Term::FIRST, &id(ORION), anyone)
                .await
        })
        .await;
    assert_eq!(network.facts(ORION).chats[&chat].place, place);
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_waits_for_another_machine_goes_there_when_its_own_is_lost() {
    let (network, mut willow, chat) = with_worker().await;
    let place = PlaceChoice {
        machine: Some(id(ORION)),
        policy: None,
    };
    network
        .change(ATLAS, async |ledger| {
            ledger.set_place(chat, &place, anyone).await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();
    sleep(Duration::from_secs(31)).await;

    take_over(&network, chat, ORION).await.unwrap();

    let leader = network.leader_among(&[ATLAS, ORION]).await;
    let taken = &network.facts(leader).chats[&chat];
    assert_eq!(taken.owner, id(ORION));
    assert_eq!(taken.when_cut_off, WhenCutOff::KeepsRunning);
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_chose_a_removed_machine_loses_the_choice_and_can_be_taken_over() {
    let (network, mut willow, chat) = with_worker().await;
    let place = PlaceChoice {
        machine: Some(id(WILLOW)),
        policy: Some(GroupPolicy::None),
    };
    network
        .change(ATLAS, async |ledger| {
            ledger.set_place(chat, &place, anyone).await
        })
        .await;
    willow.renew(ATLAS).await.unwrap();

    network
        .change(ATLAS, async |ledger| remove_machine(ledger, WILLOW).await)
        .await;

    let freed = network.facts(ATLAS).chats[&chat].clone();
    assert_eq!(freed.place, PlaceChoice::default());
    assert!(!freed.is_place_protected);
    assert!(take_over(&network, chat, ORION).await.is_err());
    sleep(Duration::from_secs(31)).await;
    take_over(&network, chat, ORION).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn only_a_protected_policy_outlives_the_machine_it_was_chosen_with() {
    for is_protected in [true, false] {
        let (network, _willow, chat) = with_worker().await;
        let policy = Some(GroupPolicy::Isolated);
        let place = PlaceChoice {
            machine: Some(id(WILLOW)),
            policy,
        };

        network
            .change(ATLAS, async |ledger| {
                let allowed = |_: &Facts| Ok(is_protected);
                ledger.set_place(chat, &place, allowed).await?;
                remove_machine(ledger, WILLOW).await
            })
            .await;

        let freed = &network.facts(ATLAS).chats[&chat];
        assert_eq!(freed.place.machine, None);
        assert_eq!(freed.place.policy, policy.filter(|_| is_protected));
        assert_eq!(freed.is_place_protected, is_protected);
    }
}

#[tokio::test(start_paused = true)]
async fn chats_of_a_removed_machine_can_be_taken_over_without_its_word() {
    let network = Network::three().await;
    let (chat, group) = (ChatId::generate(), GroupId::generate());
    let new = NewChat {
        group: Some(group),
        ..NewChat::default()
    };
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await?;
            set_group(ledger, group, false).await?;
            ledger.create_chat(chat, &new, &id(WILLOW), anyone).await
        })
        .await;
    let when_cut_off = || network.facts(ATLAS).chats[&chat].when_cut_off;

    network
        .change(ATLAS, async |ledger| {
            set_group(ledger, group, true).await?;
            remove_machine(ledger, WILLOW).await
        })
        .await;
    assert_eq!(when_cut_off(), WhenCutOff::Stops);

    for (moves, expected) in [(false, WhenCutOff::KeepsRunning), (true, WhenCutOff::Stops)] {
        network
            .change(ATLAS, async |ledger| set_group(ledger, group, moves).await)
            .await;
        assert_eq!(when_cut_off(), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn a_policy_stays_protected_until_the_answer_to_a_change_says_otherwise() {
    let (network, _willow, chat) = with_worker().await;
    let place = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::Isolated),
    };
    for is_protected in [false, true, false] {
        network
            .change(ATLAS, async |ledger| {
                let allowed = |_: &Facts| Ok(is_protected);
                ledger.set_place(chat, &place, allowed).await
            })
            .await;

        let now = &network.facts(ATLAS).chats[&chat];
        assert_eq!(now.is_place_protected, is_protected);
    }
}

#[tokio::test(start_paused = true)]
async fn what_was_allowed_for_a_chat_goes_along_only_if_the_move_says_so() {
    let (network, mut willow, chat) = with_worker().await;
    for (term, to, keeps_answers, since) in [
        (Term::FIRST, ORION, true, None),
        (Term(2), ATLAS, false, Some(Term(3))),
        (Term(3), WILLOW, true, Some(Term(3))),
    ] {
        network
            .change(ATLAS, async |ledger| {
                let with = NewOwner {
                    keeps_answers,
                    clears_machine: false,
                };
                let allowed = |_: &Facts| Ok(with);
                ledger.move_chat(chat, term, &id(to), allowed).await
            })
            .await;

        assert_eq!(network.facts(ATLAS).chats[&chat].answers_since, since);
    }

    willow.renew(ATLAS).await.unwrap();
    let told = willow.right.chats().next().unwrap();
    assert_eq!(told.answers_since, Some(Term(3)));
}

#[tokio::test(start_paused = true)]
async fn the_kind_of_folder_is_filled_in_once_for_a_chat_of_an_older_version() {
    let (network, _willow, chat) = with_worker().await;
    assert_eq!(network.facts(ATLAS).chats[&chat].has_folder, None);

    for has_folder in [false, true] {
        let kinds = [(chat, has_folder), (ChatId::generate(), has_folder)].into();
        network
            .change(ATLAS, async |ledger| {
                ledger.record_folder_kinds(&kinds).await
            })
            .await;
    }

    let facts = network.facts(ATLAS);
    assert_eq!(facts.chats.len(), 1);
    assert_eq!(facts.chats[&chat].has_folder, Some(false));
}

#[tokio::test(start_paused = true)]
async fn a_place_that_is_not_allowed_changes_nothing() {
    let (network, _willow, chat) = with_worker().await;
    let place = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::None),
    };
    let leader = network.leader_among(&[ATLAS, ORION]).await;

    let refused = network
        .with(leader, async |ledger| {
            let nobody = |_: &_| Err("Only a person may choose".into());
            ledger.set_place(chat, &place, nobody).await
        })
        .await
        .unwrap();

    assert!(matches!(refused, Err(LedgerError::NotAllowed(_))));
    let facts = network.facts(leader);
    assert_eq!(facts.chats[&chat].place, PlaceChoice::default());
}

#[tokio::test(start_paused = true)]
async fn a_chat_can_only_be_taken_over_once_its_owner_knows_that_it_must_stop() {
    let network = Network::three().await;
    let (chat, group) = (ChatId::generate(), GroupId::generate());
    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await?;
            set_group(ledger, group, false).await?;
            ledger
                .create_chat(
                    chat,
                    &NewChat {
                        group: Some(group),
                        ..NewChat::default()
                    },
                    &id(WILLOW),
                    anyone,
                )
                .await
        })
        .await;
    let mut willow = Worker::new(&network, WILLOW, Instant::now());
    willow.renew(ATLAS).await.unwrap();
    network
        .change(ATLAS, async |ledger| set_group(ledger, group, true).await)
        .await;
    sleep(Duration::from_secs(60)).await;

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::Yes);
    assert!(take_over(&network, chat, ORION).await.is_err());

    willow.renew(ATLAS).await.unwrap();
    willow.renew(ATLAS).await.unwrap();
    sleep(Duration::from_secs(31)).await;
    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);
    take_over(&network, chat, ORION).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_deletion_is_kept_until_every_machine_with_a_copy_has_confirmed_it() {
    let (network, _willow, chat) = with_worker().await;
    network
        .change(ORION, async |ledger| ledger.delete_chat(chat, anyone).await)
        .await;
    assert_eq!(
        network.facts(ORION).deleted_chats[&chat],
        BTreeSet::from([ATLAS, ORION, WILLOW].map(id))
    );
    let again = network
        .with(ORION, async |ledger| {
            ledger
                .create_chat(chat, &NewChat::default(), &id(WILLOW), anyone)
                .await
        })
        .await
        .unwrap();
    assert!(matches!(
        again,
        Err(LedgerError::Refused(Refusal::ChatDeleted))
    ));

    network
        .change(ORION, async |ledger| {
            ledger.confirm_deleted(chat, &id(ATLAS)).await?;
            ledger.confirm_deleted(chat, &id(ORION)).await
        })
        .await;
    assert!(network.facts(ORION).deleted_chats.contains_key(&chat));

    network
        .change(ORION, async |ledger| remove_machine(ledger, WILLOW).await)
        .await;
    assert!(network.facts(ORION).deleted_chats.is_empty());
}

#[tokio::test(start_paused = true)]
async fn settings_change_together_and_only_if_the_check_allows_it() {
    let network = Network::alone().await;
    let edits = [
        (SettingId::Machine(id(ORION)), Some(machine(Role::Worker))),
        (SettingId::Named("handover".to_owned()), Some(text("1"))),
    ];

    let refused = network
        .with(ATLAS, async |ledger| {
            ledger
                .change_settings(&edits, &[], |before, after| {
                    assert!(!before.has_machine(&id(ORION)));
                    assert!(after.has_machine(&id(ORION)));
                    Err("not you".into())
                })
                .await
        })
        .await
        .unwrap();

    assert!(matches!(refused, Err(LedgerError::NotAllowed(_))));
    assert_eq!(network.facts(ATLAS).settings.len(), 2);
    network
        .change(ATLAS, async |ledger| {
            ledger.change_settings(&edits, &[], |_, _| Ok(())).await
        })
        .await;
    assert_eq!(network.facts(ATLAS).settings.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn of_two_changes_based_on_the_same_value_only_one_is_made() {
    let network = Network::three().await;
    let id = SettingId::Named("handover".to_owned());
    let first = [(id.clone(), Some(text("1")))];
    let change = async |by: Name, value: &str, based_on: &[(SettingId, Option<RawJson>)]| {
        let changes = [(id.clone(), Some(text(value)))];
        let changed = network.with(by, async |ledger| {
            ledger
                .change_settings(&changes, based_on, |_, _| Ok(()))
                .await
        });
        changed.await.unwrap()
    };
    change(ATLAS, "1", &[(id.clone(), None)]).await.unwrap();

    let (atlas, orion) = tokio::join!(change(ATLAS, "2", &first), change(ORION, "3", &first));

    let (winner, value, loser, lost) = match (atlas, orion) {
        (Ok(()), lost) => (ATLAS, "2", ORION, lost),
        (lost, Ok(())) => (ORION, "3", ATLAS, lost),
        both => panic!("nobody won: {both:?}"),
    };
    assert!(matches!(
        lost,
        Err(LedgerError::Refused(Refusal::SettingChanged))
    ));
    for node in [winner, loser] {
        assert_eq!(network.facts(node).settings.get(&id), Some(&text(value)));
    }

    change(loser, value, &first).await.unwrap();
    change(loser, "4", &[]).await.unwrap();
    assert_eq!(network.facts(loser).settings.get(&id), Some(&text("4")));
}

#[tokio::test(start_paused = true)]
async fn what_the_ledger_needs_for_itself_cannot_be_taken_away() {
    let network = Network::alone().await;
    let (chat, used) = (ChatId::generate(), GroupId::generate());
    network
        .change(ATLAS, async |ledger| {
            set_group(ledger, used, true).await?;
            ledger
                .create_chat(
                    chat,
                    &NewChat {
                        group: Some(used),
                        ..NewChat::default()
                    },
                    &id(ATLAS),
                    anyone,
                )
                .await?;
            set_machine(ledger, ORION, Role::Viewer).await?;
            set_machine(ledger, ARBITER, Role::Arbiter).await
        })
        .await;

    let refusal = async |work: &dyn Fn() -> (SettingId, Option<RawJson>)| {
        let (setting, value) = work();
        let refused = network
            .with(ATLAS, async |ledger| set(ledger, setting, value).await)
            .await
            .unwrap();
        match refused {
            Err(LedgerError::Refused(refusal)) => refusal,
            other => panic!("{other:?}"),
        }
    };
    let atlas = SettingId::Machine(id(ATLAS));
    assert_eq!(
        refusal(&|| (atlas.clone(), None)).await,
        Refusal::LastControlPlane
    );
    assert_eq!(
        refusal(&|| (atlas.clone(), Some(text("{}")))).await,
        Refusal::Unreadable
    );
    assert_eq!(
        refusal(&|| (SettingId::Group(Some(used)), None)).await,
        Refusal::GroupInUse
    );
    let arbiter = SettingId::Machine(id(ARBITER));
    assert_eq!(
        refusal(&|| (arbiter.clone(), Some(machine(Role::Worker)))).await,
        Refusal::ArbiterIsSeparate
    );
    for holds_none in [ORION, ARBITER] {
        let created = network
            .with(ATLAS, async |ledger| {
                ledger
                    .create_chat(
                        ChatId::generate(),
                        &NewChat::default(),
                        &id(holds_none),
                        anyone,
                    )
                    .await
            })
            .await
            .unwrap();
        assert!(matches!(
            created,
            Err(LedgerError::Refused(Refusal::CannotHoldChats))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_group_this_version_cannot_read_only_blocks_its_own_chats() {
    let network = Network::alone().await;
    let strange = GroupId::generate();
    network
        .change(ATLAS, async |ledger| {
            let value = text("{\"from\":\"a later version\"}");
            set(ledger, SettingId::Group(Some(strange)), Some(value)).await?;
            ledger
                .create_chat(ChatId::generate(), &NewChat::default(), &id(ATLAS), anyone)
                .await
        })
        .await;

    let created = network
        .with(ATLAS, async |ledger| {
            ledger
                .create_chat(
                    ChatId::generate(),
                    &NewChat {
                        group: Some(strange),
                        ..NewChat::default()
                    },
                    &id(ATLAS),
                    anyone,
                )
                .await
        })
        .await
        .unwrap();

    assert!(matches!(
        created,
        Err(LedgerError::Refused(Refusal::Unreadable))
    ));
}

fn text(json: &str) -> RawJson {
    RawJson::parse(json.to_owned()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn an_older_state_of_the_ledger_that_arrives_last_is_ignored() {
    let (network, mut willow, chat) = with_worker().await;
    network
        .change(ATLAS, async |ledger| {
            ledger.set_keeps_working_offline(chat, true, anyone).await
        })
        .await;
    let (first, first_request) = willow.right.ask(willow.started.elapsed());
    let (second, second_request) = willow.right.ask(willow.started.elapsed());
    let before_the_move = network
        .change(ATLAS, async |ledger| {
            ledger.renew(&id(WILLOW), second_request).await
        })
        .await;
    willow.right.give_up(chat, Term::FIRST);
    network
        .change(ATLAS, async |ledger| {
            ledger
                .move_chat(chat, Term::FIRST, &id(ATLAS), anyone)
                .await
        })
        .await;
    let after_the_move = network
        .change(ATLAS, async |ledger| {
            ledger.renew(&id(WILLOW), first_request).await
        })
        .await;

    willow.right.renewed(first, after_the_move);
    willow.right.renewed(second, before_the_move);

    assert_eq!(willow.may_run(chat, Term::FIRST), MayRun::No);
}

#[tokio::test(start_paused = true)]
async fn only_a_control_plane_node_can_renew_for_others() {
    let (network, _willow, _) = with_worker().await;
    let question = br#"{"renew":{"machine":"willow","request":{"seen":null}}}"#;

    for (from, is_answered) in [(ORION, true), (ARBITER, false), (WILLOW, false)] {
        let answer = network
            .with(ATLAS, async |ledger| {
                ledger.answer(&id(from), question).await
            })
            .await
            .unwrap();
        assert_eq!(answer.is_ok(), is_answered, "{from}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_owner_cannot_become_a_viewer_and_a_removed_machine_cannot_return_at_once() {
    let (network, _willow, _) = with_worker().await;
    let willow = SettingId::Machine(id(WILLOW));

    let (as_viewer, back_at_once) = network
        .with(ATLAS, async |ledger| {
            let back = [
                (willow.clone(), None),
                (willow.clone(), Some(machine(Role::ControlPlane))),
            ];
            (
                set_machine(ledger, WILLOW, Role::Viewer).await,
                ledger.change_settings(&back, &[], |_, _| Ok(())).await,
            )
        })
        .await
        .unwrap();

    assert!(matches!(
        as_viewer,
        Err(LedgerError::Refused(Refusal::OwnsChats))
    ));
    assert!(matches!(
        back_at_once,
        Err(LedgerError::Refused(Refusal::MachineRemoved))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_node_that_became_a_worker_renews_for_itself_while_it_still_votes() {
    let network = Network::three().await;
    let chat = ChatId::generate();
    network.stop(ARBITER).await;
    network
        .change(ATLAS, async |ledger| {
            ledger
                .create_chat(chat, &NewChat::default(), &id(ORION), anyone)
                .await?;
            set_machine(ledger, ORION, Role::Worker).await
        })
        .await;
    sleep(Duration::from_secs(60)).await;
    assert!(network.voters(ATLAS).contains(ORION));

    let mut orion = Worker::new(&network, ORION, Instant::now());
    orion.renew(ORION).await.unwrap();

    assert_eq!(orion.may_run(chat, Term::FIRST), MayRun::Yes);
}

#[tokio::test(start_paused = true)]
async fn a_removed_machine_is_told_so_through_any_node() {
    let (network, mut willow, _) = with_worker().await;
    network
        .change(ATLAS, async |ledger| remove_machine(ledger, WILLOW).await)
        .await;

    for through in [ATLAS, ORION] {
        let renewed = willow.renew(through).await;
        assert!(matches!(
            renewed,
            Err(LedgerError::Refused(Refusal::MachineRemoved))
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_removed_node_is_told_so_through_its_own_ledger() {
    let network = Network::three().await;
    network.leader_among(&[ATLAS]).await;
    network
        .change(ATLAS, async |ledger| remove_machine(ledger, ORION).await)
        .await;
    while network
        .with(ATLAS, async |ledger| ledger.members().contains(&id(ORION)))
        .await
        .unwrap()
    {
        sleep(Duration::from_millis(20)).await;
    }

    let renewed = Worker::new(&network, ORION, Instant::now())
        .renew(ORION)
        .await;

    assert!(matches!(
        renewed,
        Err(LedgerError::Refused(Refusal::MachineRemoved))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_exists_is_only_created_again_by_its_owner() {
    let (network, _willow, chat) = with_worker().await;
    let create = async |owner: Name| {
        network
            .with(ORION, async |ledger| {
                ledger
                    .create_chat(chat, &NewChat::default(), &id(owner), anyone)
                    .await
            })
            .await
            .unwrap()
    };

    create(WILLOW).await.unwrap();
    let by_another = create(ATLAS).await;

    let Err(LedgerError::Refused(Refusal::ChatOwnedBy(owner))) = by_another else {
        panic!("{by_another:?}");
    };
    assert_eq!(owner, id(WILLOW));
    assert_eq!(network.facts(ORION).chats[&chat].owner, id(WILLOW));
}

#[tokio::test(start_paused = true)]
async fn a_chat_created_again_gets_another_kind_of_folder_only_until_it_was_copied() {
    let network = Network::alone().await;
    let chat = ChatId::generate();
    let create = async |has_folder: bool| {
        let new = NewChat {
            has_folder: Some(has_folder),
            ..NewChat::default()
        };
        network
            .with(ATLAS, async |ledger| {
                ledger.create_chat(chat, &new, &id(ATLAS), anyone).await
            })
            .await
            .unwrap()
    };
    let has_folder = || network.facts(ATLAS).chats[&chat].has_folder;

    create(false).await.unwrap();
    create(true).await.unwrap();
    assert_eq!(has_folder(), Some(true));

    network
        .change(ATLAS, async |ledger| {
            set_machine(ledger, WILLOW, Role::Worker).await?;
            ledger.add_holder(chat, &id(WILLOW), anyone).await
        })
        .await;
    let refused = create(false).await;

    assert!(matches!(
        refused,
        Err(LedgerError::Refused(Refusal::ChatExists))
    ));
    assert_eq!(has_folder(), Some(true));
}

#[tokio::test(start_paused = true)]
async fn a_move_that_clears_the_chosen_machine_keeps_only_a_protected_policy() {
    for is_protected in [true, false] {
        let (network, _willow, chat) = with_worker().await;
        let place = PlaceChoice {
            machine: Some(id(WILLOW)),
            policy: Some(GroupPolicy::None),
        };
        network
            .change(ATLAS, async |ledger| {
                ledger.set_place(chat, &place, |_| Ok(is_protected)).await
            })
            .await;

        let freed = PlaceChoice {
            machine: None,
            policy: place.policy.filter(|_| is_protected),
        };
        for (term, to, clears_machine, expected) in [
            (Term::FIRST, ORION, false, &place),
            (Term(2), ATLAS, true, &freed),
        ] {
            network
                .change(ATLAS, async |ledger| {
                    let with = NewOwner {
                        keeps_answers: true,
                        clears_machine,
                    };
                    ledger.move_chat(chat, term, &id(to), |_| Ok(with)).await
                })
                .await;

            let now = &network.facts(ATLAS).chats[&chat];
            assert_eq!(now.place, *expected);
            assert_eq!(now.is_place_protected, is_protected);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_to_a_chat_is_checked_against_the_newest_rules() {
    let (network, _willow, chat) = with_worker().await;
    network.leader_among(&[ATLAS]).await;
    fn still_open<T: Default>(facts: &Facts) -> Result<T, Box<dyn Error + Send + Sync>> {
        if facts.secrets.contains_key("closed") {
            Err("closed".into())
        } else {
            Ok(T::default())
        }
    }

    network.cut_off(ORION);
    network
        .change(ATLAS, async |ledger| {
            ledger.set_secret("closed", None, Some("yes")).await
        })
        .await;
    assert!(still_open::<()>(&network.facts(ORION)).is_ok());
    network.heal();

    let refused = network
        .with(ORION, async |ledger| {
            let to = id(ATLAS);
            let new = ChatId::generate();
            [
                ledger.delete_chat(chat, still_open).await,
                ledger.move_chat(chat, Term::FIRST, &to, still_open).await,
                ledger.add_holder(chat, &to, still_open).await,
                ledger
                    .set_keeps_working_offline(chat, true, still_open)
                    .await,
                ledger
                    .create_chat(new, &NewChat::default(), &to, still_open)
                    .await,
            ]
        })
        .await
        .unwrap();

    for result in refused {
        assert!(matches!(result, Err(LedgerError::NotAllowed(_))));
    }
    let facts = network.facts(ATLAS);
    assert_eq!(facts.chats.len(), 1);
    assert_eq!(facts.chats[&chat].holders, BTreeSet::from([id(WILLOW)]));

    sleep(Duration::from_secs(31)).await;
    let taken = network
        .with(ATLAS, async |ledger| {
            ledger
                .take_over(chat, Term::FIRST, &id(ORION), still_open)
                .await
        })
        .await
        .unwrap();
    assert!(matches!(taken, Err(LedgerError::NotAllowed(_))));
}

#[tokio::test(start_paused = true)]
async fn a_repeated_change_succeeds_even_if_it_would_be_refused_now() {
    let (network, _willow, chat) = with_worker().await;
    let willow_owns_it = |facts: &Facts| -> Result<NewOwner, Box<dyn Error + Send + Sync>> {
        let now = facts.chats.get(&chat).ok_or("gone")?;
        if now.owner == id(WILLOW) {
            Ok(NewOwner::default())
        } else {
            Err("another machine owns it".into())
        }
    };

    for _ in 0..2 {
        network
            .change(ORION, async |ledger| {
                ledger
                    .move_chat(chat, Term::FIRST, &id(ATLAS), willow_owns_it)
                    .await
            })
            .await;
    }
    for _ in 0..2 {
        let copied = network
            .with(ORION, async |ledger| {
                let allowed = |facts: &Facts| willow_owns_it(facts).map(drop);
                ledger.add_holder(chat, &id(WILLOW), allowed).await
            })
            .await
            .unwrap();
        assert!(matches!(copied, Err(LedgerError::NotAllowed(_))));
    }
}

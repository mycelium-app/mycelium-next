#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use runtime_log::{Batch, Change, Error, Held};
use runtime_protocol::{
    app::{Address, AgentInputs, Scope},
    command::FollowFrom,
    id::{AppId, ChatId, MachineId, Mark, Position, PromptId, Term},
    log::{Entry, InputsGiven, PlaceChanged, PromptWithdrawn, Status, TurnOutcome, WithdrawnBy},
    settings::{GroupPolicy, PlaceChoice},
};
use support::*;

const SECOND: Term = Term(2);

fn write(machine: &TestLog, chat: ChatId, term: Term, texts: &[&str]) -> Vec<Entry> {
    let events: Vec<_> = texts.iter().map(|text| text_chunk(text)).collect();
    machine.log.append(chat, term, NOW, &events, None).unwrap()
}

fn next_batch(from: &TestLog, chat: ChatId, term: Term, held: &Held) -> Batch {
    from.log.missing(chat, term, held).unwrap().unwrap()
}

/// atlas and orion have two shared entries. Then atlas writes on unseen while
/// orion takes over.
fn split_chat() -> (TestLog, TestLog, ChatId, Vec<Entry>, Vec<Entry>) {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    write(&atlas, chat, Term::FIRST, &["shared"]);
    copy(&atlas, &orion, chat, Term::FIRST);
    let extra = write(
        &atlas,
        chat,
        Term::FIRST,
        &["extra 1", "extra 2", "extra 3"],
    );
    let continued = write(&orion, chat, SECOND, &["continued"]);
    (atlas, orion, chat, extra, continued)
}

#[test]
fn a_copy_catches_up_from_nothing_and_then_from_where_it_is() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let prompt = PromptId::generate();
    atlas.append(chat, &[queued(prompt).into(), starting(), ready()]);
    copy(&atlas, &orion, chat, Term::FIRST);
    atlas.append(chat, &[accepted(prompt)]);

    let held = orion.log.held(chat).unwrap();
    let batch = next_batch(&atlas, chat, Term::FIRST, &held);
    let answer = orion.log.receive(chat, Term::FIRST, &batch).unwrap();

    assert_eq!(batch.runs.len(), 1);
    assert_eq!(batch.runs[0].entries.len(), 1);
    assert_eq!(answer, atlas.log.held(chat).unwrap());
    assert_eq!(answer.newest(), Some(atlas.state(chat).newest));
    assert_eq!(orion.read_all(chat), atlas.read_all(chat));
    assert_eq!(orion.state(chat), atlas.state(chat));
    assert_eq!(orion.state(chat).status(), Status::Working);
    assert_eq!(atlas.log.missing(chat, Term::FIRST, &answer).unwrap(), None);
}

#[test]
fn the_chosen_place_goes_along_to_another_machine() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let place = PlaceChoice {
        machine: Some(MachineId::new("orion")),
        policy: Some(GroupPolicy::Isolated),
    };
    let chosen = PlaceChanged {
        place: place.clone(),
    };
    atlas.append(chat, &[chosen.into()]);

    copy(&atlas, &orion, chat, Term::FIRST);
    assert_eq!(orion.state(chat).place, place);

    write(&orion, chat, SECOND, &["continued"]);
    assert_eq!(orion.state(chat).place, place);
}

#[test]
fn the_latest_inputs_of_an_app_go_along_to_another_machine() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let given = |key: &str| InputsGiven {
        app: AppId::new("memories"),
        inputs: AgentInputs {
            instructions: None,
            environment: Some(Address {
                scope: Scope::Network,
                key: key.to_owned(),
            }),
        },
    };
    assert_eq!(atlas.state(chat).inputs, None);
    atlas.append(chat, &[given("first").into(), given("second").into()]);

    copy(&atlas, &orion, chat, Term::FIRST);
    write(&orion, chat, SECOND, &["continued"]);

    let orion = orion.reopen();
    assert_eq!(orion.state(chat).inputs, Some(given("second")));
}

#[test]
fn a_batch_survives_the_journey_as_json() {
    let atlas = TestLog::new();
    let chat = atlas.new_chat();
    write(&atlas, chat, Term::FIRST, &["\u{e9} \"quoted\""]);
    let batch = next_batch(&atlas, chat, Term::FIRST, &Held::default());
    let held = atlas.log.held(chat).unwrap();

    let batch_line = serde_json::to_string(&batch).unwrap();
    let held_line = serde_json::to_string(&held).unwrap();

    assert_eq!(serde_json::from_str::<Batch>(&batch_line).unwrap(), batch);
    assert_eq!(serde_json::from_str::<Held>(&held_line).unwrap(), held);
}

#[test]
fn entries_of_an_unknown_kind_are_copied_unchanged_and_noticed() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    write(&atlas, chat, Term::FIRST, &["a", "b"]);
    let line = serde_json::to_string(&next_batch(&atlas, chat, Term::FIRST, &Held::default()))
        .unwrap()
        .replacen("acp_message", "from_the_future", 1)
        .replacen("\"from\":", "\"new\":[1.10, 2],\"from\":", 2);
    let batch: Batch = serde_json::from_str(&line).unwrap();

    orion.log.receive(chat, Term::FIRST, &batch).unwrap();

    let forwarded = next_batch(&orion, chat, Term::FIRST, &Held::default());
    assert_eq!(serde_json::to_string(&forwarded).unwrap(), line);
    assert_eq!(orion.state(chat).first_unreadable, Some(Position(2)));
}

#[test]
fn a_batch_that_leaves_a_gap_changes_nothing_and_the_answer_says_where_to_continue() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    let first = orion.log.held(chat).unwrap();
    write(&atlas, chat, Term::FIRST, &["lost"]);
    let lost = next_batch(&atlas, chat, Term::FIRST, &first);
    let after_lost = atlas.log.held(chat).unwrap();
    write(&atlas, chat, Term::FIRST, &["early"]);
    let early = next_batch(&atlas, chat, Term::FIRST, &after_lost);

    assert_eq!(orion.log.receive(chat, Term::FIRST, &early).unwrap(), first);
    let willow = TestLog::new();
    let nothing = willow.log.receive(chat, Term::FIRST, &early).unwrap();
    assert_eq!(nothing, Held::default());
    assert!(willow.log.chats(&tag_set(&[])).unwrap().is_empty());

    for batch in [&lost, &early, &lost, &early] {
        orion.log.receive(chat, Term::FIRST, batch).unwrap();
    }

    assert_eq!(orion.read_all(chat), atlas.read_all(chat));
}

#[test]
fn a_sender_that_missed_the_change_of_owner_is_refused() {
    let (atlas, orion, chat, _, _) = split_chat();
    let batch = next_batch(&atlas, chat, Term::FIRST, &Held::default());
    let willow = TestLog::new();

    let known_from_entries = orion.log.receive(chat, Term::FIRST, &batch);
    let known_from_ledger = willow.log.receive(chat, SECOND, &batch);

    for result in [known_from_entries, known_from_ledger] {
        assert!(matches!(
            result,
            Err(Error::OlderTerm {
                given: Term::FIRST,
                current: SECOND
            })
        ));
    }
}

#[test]
fn what_the_old_owner_wrote_unseen_becomes_a_branch_on_every_copy() {
    let (atlas, orion, chat, extra, continued) = split_chat();

    copy(&orion, &atlas, chat, SECOND);
    copy(&atlas, &orion, chat, SECOND);

    for machine in [&atlas, &orion] {
        let entries = machine.read_all(chat);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[2], continued[0]);
        let branches = machine.log.branches(chat).unwrap();
        assert_eq!(branches.len(), 1);
        assert_eq!(branches[0].after, Some(entries[1].mark()));
        assert_eq!(branches[0].newest, extra[2].mark());
        let page = machine
            .log
            .read_branch(
                chat,
                branches[0].newest,
                branches[0]
                    .after
                    .map_or(FollowFrom::Start, FollowFrom::After),
                10,
            )
            .unwrap();
        assert_eq!(page.entries, extra);
        machine.state(chat);
    }

    assert_eq!(atlas.log.held(chat).unwrap(), orion.log.held(chat).unwrap());
}

#[test]
fn a_prompt_that_only_a_branch_has_can_be_queued_in_the_chat() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    let prompt = PromptId::generate();
    atlas.append(chat, &[queued(prompt).into()]);
    write(&orion, chat, SECOND, &["continued"]);
    copy(&orion, &atlas, chat, SECOND);

    assert!(atlas.state(chat).queue.is_empty());
    let queued = atlas
        .log
        .queue_prompt(chat, SECOND, NOW, &queued(prompt))
        .unwrap();

    assert!(matches!(queued, runtime_log::Queued::New(_)));
    assert_eq!(atlas.state(chat).queue.len(), 1);
}

#[tokio::test]
async fn a_reader_whose_entries_became_a_branch_is_told_where_the_chat_continues() {
    let (atlas, orion, chat, extra, continued) = split_chat();
    let mut follower = atlas.log.follow(chat).unwrap();
    let seen = extra[2].mark();

    copy(&orion, &atlas, chat, SECOND);

    assert_eq!(follower.changed(Some(seen)).await, Change::Entries);
    let page = atlas.log.read(chat, FollowFrom::After(seen), 10).unwrap();
    assert_eq!(page.after.unwrap().position, Position(2));
    assert_eq!(page.entries, continued);
}

#[test]
fn different_entries_under_the_same_mark_are_refused_and_change_nothing() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    write(&atlas, chat, Term::FIRST, &["one"]);
    write(&orion, chat, Term::FIRST, &["another"]);
    let before = orion.read_all(chat);

    let batch = next_batch(&atlas, chat, Term::FIRST, &Held::default());
    let result = orion.log.receive(chat, Term::FIRST, &batch);

    assert!(matches!(result, Err(Error::TwoWriters(Term::FIRST))));
    assert_eq!(orion.read_all(chat), before);
}

#[test]
fn a_batch_that_makes_no_sense_is_refused() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    write(&atlas, chat, Term::FIRST, &["a", "b"]);
    let good = next_batch(&atlas, chat, Term::FIRST, &Held::default());
    let far = Mark {
        position: Position(u64::MAX),
        term: Term::FIRST,
    };
    let break_batch = |change: &dyn Fn(&mut Batch)| {
        let mut batch = good.clone();
        change(&mut batch);
        batch
    };
    let bad = [
        break_batch(&|batch| batch.runs[0].entries.clear()),
        break_batch(&|batch| drop(batch.runs[0].entries.remove(1))),
        break_batch(&|batch| batch.runs[0].entries[1].term = SECOND),
        break_batch(&|batch| batch.runs[0].after = Some(far)),
        break_batch(&|batch| batch.runs[0].entries[1].position = Position(u64::MAX)),
    ];

    for batch in bad {
        let result = orion.log.receive(chat, Term::FIRST, &batch);
        assert!(matches!(result, Err(Error::BadBatch(_))), "{result:?}");
    }

    let unknown_parent = break_batch(&|batch| {
        batch.term = SECOND;
        batch.runs[0].term = SECOND;
        batch.runs[0].after = Some(far);
        for entry in &mut batch.runs[0].entries {
            entry.term = SECOND;
        }
    });
    let answer = orion.log.receive(chat, SECOND, &unknown_parent).unwrap();
    assert_eq!(answer, Held::default());
}

#[test]
fn a_long_chat_is_sent_in_several_batches() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let large = "x".repeat(3 * 1024 * 1024);
    write(&atlas, chat, Term::FIRST, &[large.as_str(); 7]);

    let batches = copy(&atlas, &orion, chat, Term::FIRST);

    assert_eq!(batches, 3);
    assert_eq!(orion.read_all(chat), atlas.read_all(chat));
}

#[test]
fn receiving_while_others_read_never_shows_a_gap() {
    let atlas = TestLog::new();
    let orion = Arc::new(TestLog::new());
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            for _ in 0..30 {
                write(&atlas, chat, Term::FIRST, &["a", "b"]);
                copy(&atlas, &orion, chat, Term::FIRST);
            }
        });
        scope.spawn(|| {
            let mut seen = 0;
            while seen < 61 {
                let entries = orion.read_all(chat);
                let positions = entries.iter().map(|entry| entry.position.0);
                assert!(positions.eq(1..=entries.len() as u64));
                seen = entries.len();
            }
        });
    });
}

#[test]
fn what_an_old_owner_still_had_to_save_becomes_part_of_its_branch() {
    let (atlas, orion, chat, extra, _) = split_chat();
    copy(&orion, &atlas, chat, SECOND);
    let before = atlas.read_all(chat);
    let late = [text_chunk("late")];
    let bookmark = raw(&serde_json::json!(7));

    let refused = atlas.log.append(chat, Term::FIRST, NOW, &late, None);
    let saved = atlas
        .log
        .append_late(chat, Term::FIRST, NOW, &late, Some(&bookmark))
        .unwrap();

    assert!(matches!(refused, Err(Error::OlderTerm { .. })));
    assert_eq!(saved[0].position, extra[2].position.next());
    assert_eq!(atlas.read_all(chat), before);
    assert_eq!(atlas.state(chat), orion.state(chat));
    assert_eq!(atlas.log.bookmark(chat).unwrap(), Some(bookmark));
    copy(&atlas, &orion, chat, SECOND);
    assert_eq!(orion.log.branches(chat).unwrap()[0].newest, saved[0].mark());
    assert!(matches!(
        orion.log.append_late(chat, SECOND, NOW, &late, None),
        Err(Error::OlderTerm { .. })
    ));
}

#[test]
fn a_new_owner_notices_entries_that_arrived_after_it_looked() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    let seen = orion.state(chat).newest;
    let newest = write(&atlas, chat, Term::FIRST, &["unseen"])[0].mark();
    copy(&atlas, &orion, chat, SECOND);

    let refused = orion.log.take_over(chat, SECOND, NOW, seen, &starting());
    assert!(matches!(refused, Err(Error::ChatWentOn(mark)) if mark == newest));

    let entry = orion
        .log
        .take_over(chat, SECOND, NOW, newest, &starting())
        .unwrap();
    assert_eq!(entry.position, newest.position.next());
    assert_eq!(entry.term, SECOND);
}

#[test]
fn a_moved_chat_keeps_its_queue_and_pause_but_not_its_failure() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let [ran, waits] = [(); 2].map(|()| PromptId::generate());
    let out_of_usage = TurnOutcome::OutOfUsage { resets_at: None };
    let before = [
        queued(ran).into(),
        starting(),
        ready(),
        accepted(ran),
        queued(waits).into(),
        ended(out_of_usage),
    ];
    atlas.append(chat, &before);
    let newest = atlas.append(chat, &[paused()])[0].mark();
    copy(&atlas, &orion, chat, Term::FIRST);

    let taken = orion
        .log
        .take_over(chat, SECOND, NOW, newest, &moved("/srv/atlas"));
    taken.unwrap();
    copy(&orion, &atlas, chat, SECOND);

    let state = atlas.state(chat);
    assert_eq!(state, orion.state(chat));
    assert_eq!(state.status(), Status::Paused);
    assert_eq!(state.queue[0].prompt, waits);
    assert!(!state.has_agent());
    let withdrawn = PromptWithdrawn {
        prompt: waits,
        by: WithdrawnBy::Person,
    };
    orion
        .log
        .append(chat, SECOND, NOW, &[withdrawn.into()], None)
        .unwrap();
    assert_eq!(orion.state(chat).status(), Status::Idle);
}

#[test]
fn a_term_the_ledger_has_not_confirmed_is_refused() {
    let (atlas, orion, chat, _, _) = split_chat();
    let held = atlas.log.held(chat).unwrap();
    let batch = next_batch(&orion, chat, Term::FIRST, &held);
    assert_eq!(batch.term, SECOND);

    let too_early = atlas.log.receive(chat, Term::FIRST, &batch);

    assert!(matches!(too_early, Err(Error::NewerTerm { .. })));
    assert_eq!(atlas.log.held(chat).unwrap(), held);
    atlas.log.receive(chat, SECOND, &batch).unwrap();
}

#[test]
fn an_impossible_list_of_entries_is_refused_when_it_is_read() {
    let impossible = [
        r#"{"1":{"after":{"position":0,"term":1},"last":5}}"#,
        r#"{"1":{"after":{"position":1,"term":2},"last":5}}"#,
        r#"{"2":{"after":{"position":9,"term":1},"last":5}}"#,
        r#"{"2":{"after":{"position":18446744073709551615,"term":1},"last":5}}"#,
    ];
    for text in impossible {
        assert!(serde_json::from_str::<Held>(text).is_err(), "{text}");
    }
}

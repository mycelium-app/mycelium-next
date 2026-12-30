#![allow(clippy::unwrap_used)]

use runtime_protocol::id::{MachineId, Timestamp};
use serde_json::{Value, json};
use swarm_protocol::{
    action::{Action, Actor, act},
    agent::Place,
    book::Book,
    import::{Found, Part, State},
    timer::Timer,
};
use swarm_server::import::Mycelium;

const NOW: Timestamp = Timestamp(1_798_000_000_000);
const AGENT: &str = "0197f2a0-0000-7000-8000-000000000001";
const GROUP: &str = "0197f2a0-0000-7000-8000-000000000002";

/// What Mycelium exports, with other fields than Swarm reads.
fn mycelium() -> Value {
    json!({
        "groups": [{ "id": GROUP, "name": "Work" }],
        "machines": [
            { "id": "one", "name": "Atlas", "hostname": "atlas", "os": "linux",
              "removed": false, "runtime_machine": "a1" },
            { "id": "two", "name": "willow", "hostname": "willow", "os": "linux",
              "removed": false, "runtime_machine": null },
        ],
        "duties": [{
            "holder": {
                "kind": "agent", "id": AGENT, "name": "Disk keeper", "group_id": GROUP,
                "project_id": "harbour", "machine_id": "one", "folder": "/srv/harbour",
                "agent": "claude", "model": null,
            },
            "text": "Keep every machine below 80% full.\n",
            "role": { "id": "keeper", "name": "Keeper", "text": "Free space without asking.\n" },
            "paused": false,
            "overseer": false,
            "wake_every_seconds": 7200,
            "wake_on": [],
            "five_hour_limit": 50.0,
            "weekly_limit": 70.0,
            "daily_token_cap": 3_000_000,
            "project_ids": ["harbour"],
            "branch_prefix": "keeper/",
            "comment_write_up": false,
            "post_digest": false,
            "docker": false,
            "created_at": "2026-12-01T08:00:00Z",
        }],
        "projects": [{
            "id": "harbour",
            "name": "harbour",
            "repository": "example/harbour",
            "checkouts": [
                { "machine_id": "one", "path": "/srv/harbour" },
                { "machine_id": "two", "path": "/srv/other/harbour" },
            ],
        }],
    })
}

fn with_duty(change: Value) -> Value {
    with(change, |answer| &mut answer["duties"][0])
}

fn with_holder(change: Value) -> Value {
    with(change, |answer| &mut answer["duties"][0]["holder"])
}

fn with(change: Value, part: impl Fn(&mut Value) -> &mut Value) -> Value {
    let mut answer = mycelium();
    let changed = part(&mut answer).as_object_mut().unwrap();
    changed.extend(change.as_object().unwrap().clone());
    answer
}

fn found_in(answer: Value, book: &Book) -> Found {
    let mycelium: Mycelium = serde_json::from_value(answer).unwrap();
    let [found] = mycelium.found(book).try_into().unwrap();
    found
}

fn found(answer: Value) -> Found {
    found_in(answer, &Book::default())
}

fn left_out(found: &Found) -> Vec<&str> {
    let left_out = found.left_out.iter();
    left_out.map(|left_out| left_out.what.as_str()).collect()
}

fn import(book: &mut Book, found: &Found, version: u64) {
    let action = Action::Import(Box::new(found.start.clone()));
    let changes = act(book, Actor::Person, &action, NOW).unwrap();
    book.apply(&changes, version);
}

#[test]
fn an_agent_comes_over_with_its_duty_and_says_what_stays_behind() {
    let found = found(mycelium());

    let start = &found.start;
    assert_eq!(start.agent.to_string(), AGENT);
    assert_eq!(start.name, "Disk keeper");
    assert_eq!(start.group, Some(GROUP.parse().unwrap()));
    assert_eq!(start.instructions, "Free space without asking.");
    assert_eq!(start.duty.text, "Keep every machine below 80% full.");
    assert_eq!(start.duty.timer, Some(Timer::Every { minutes: 120 }));
    assert_eq!(start.duty.tokens_a_day, 3_000_000);
    assert_eq!(start.duty.pushed, None);
    let on_atlas = Place {
        machine: MachineId::new("a1"),
        folder: Some("/srv/harbour".into()),
    };
    assert_eq!(start.duty.works_on, [on_atlas]);
    assert_eq!(found.state, State::New);
    assert!(found.runs_there);
    assert_eq!(
        left_out(&found),
        [
            "The folder of harbour on willow",
            "Its limits of 50% of the 5-hour window and 70% of the weekly one",
            "The start keeper/ of the branches it makes",
            "Its rounds and results so far",
        ]
    );
}

#[test]
fn only_a_push_still_starts_a_round_and_the_approvals_stay_behind() {
    let found = found(with_duty(json!({
        "wake_on": ["issue", "push", "ci_failure", "dependency_release"],
        "docker": true,
        "overseer": true,
        "post_digest": true,
    })));

    assert_eq!(found.start.duty.pushed.as_deref(), Some("main"));
    let left_out = left_out(&found);
    for what in [
        "The name of the default branch",
        "Rounds after a new issue or a comment",
        "Rounds after a failed CI run",
        "Rounds after a release of a dependency",
        "The approval for Docker",
        "What it may do as the Overseer",
        "Its write-ups on issues and its digests",
    ] {
        assert!(left_out.contains(&what), "{what} in {left_out:?}");
    }
}

#[test]
fn a_push_is_not_waited_for_without_a_folder_here() {
    let found = found(with_duty(
        json!({ "wake_on": ["push"], "project_ids": ["gone"] }),
    ));

    assert_eq!(found.start.duty.pushed, None);
    assert!(found.start.duty.works_on.is_empty());
    let left_out = left_out(&found);
    assert!(left_out.contains(&"One of its projects"));
    assert!(left_out.contains(&"Rounds after a push"));
    import(&mut Book::default(), &found, 1);
}

#[test]
fn a_timer_that_swarm_does_not_have_becomes_the_nearest_one() {
    for (seconds, minutes) in [(60, 5), (90 * 60, 90), (7 * 24 * 3600, 24 * 60)] {
        let found = found(with_duty(json!({ "wake_every_seconds": seconds })));
        assert_eq!(found.start.duty.timer, Some(Timer::Every { minutes }));
        let is_told = left_out(&found)
            .iter()
            .any(|what| what.starts_with("Its timer"));
        assert_eq!(is_told, seconds != 90 * 60);
    }
}

#[test]
fn a_group_that_is_gone_from_mycelium_is_named() {
    let mut answer = mycelium();
    answer["groups"] = json!([]);
    let found = found(answer);

    assert_eq!(found.start.group, None);
    assert!(left_out(&found).contains(&"Its group"));
}

#[test]
fn an_agent_without_a_role_or_a_project_says_which_folder_and_model_it_had() {
    let mut answer = with_holder(json!({ "folder": "/srv/notes", "model": "opus" }));
    answer["duties"][0]["role"] = Value::Null;
    answer["duties"][0]["project_ids"] = json!([]);
    let found = found(answer);

    assert_eq!(found.start.instructions, "");
    assert!(found.start.duty.works_on.is_empty());
    let left_out = left_out(&found);
    assert!(left_out.contains(&"The folder /srv/notes of its chat"));
    assert!(left_out.contains(&"Its model opus"));
}

#[test]
fn an_agent_that_is_paused_in_mycelium_does_not_run_there() {
    assert!(!found(with_duty(json!({ "paused": true }))).runs_there);
}

#[test]
fn a_long_title_is_shortened_so_that_it_can_be_a_name() {
    let name = "Keeps the disks free. ".repeat(10);
    let found = found(with_holder(json!({ "name": name })));

    assert_eq!(left_out(&found)[0], "The end of its name");
    import(&mut Book::default(), &found, 1);
}

#[test]
fn what_is_here_already_stays_and_its_differences_are_listed() {
    let mut book = Book::default();
    import(&mut book, &found(mycelium()), 1);
    let same = State::Here {
        differs: Vec::new(),
    };
    assert_eq!(found_in(mycelium(), &book).state, same);

    let agent = AGENT.parse().unwrap();
    let mut duty = book.agent(agent).unwrap().duty.clone();
    duty.text = "Keep every machine below 60% full.".into();
    duty.tokens_a_day = 1_000_000;
    let change = Action::ChangeDuty {
        agent,
        duty: Box::new(duty),
        group: Some(GROUP.parse().unwrap()),
        chat: found(mycelium()).start.chat,
    };
    let changes = act(&book, Actor::Person, &change, NOW).unwrap();
    book.apply(&changes, 2);
    let again = found_in(mycelium(), &book);
    let differs = vec![Part::Duty, Part::TokenLimit];
    assert_eq!(again.state, State::Here { differs });
    let action = Action::Import(Box::new(again.start));
    assert_eq!(act(&book, Actor::Person, &action, NOW), Ok(Vec::new()));

    let changes = act(&book, Actor::Person, &Action::Delete { agent }, NOW).unwrap();
    book.apply(&changes, 3);
    assert_eq!(found_in(mycelium(), &book).state, State::Deleted);
}

use std::collections::BTreeMap;

use runtime_protocol::{
    command::MachineSummary,
    id::{ChatId, MachineId, PromptId, Timestamp},
    log::Status,
};
use swarm_app::words::{self, Mark};
use swarm_protocol::{
    action::{Action, Actor, Start, act},
    agent::{Agent, Archived, Claim, Duty, Place},
    book::Book,
    id::AgentId,
    time::{DAY, HOUR, MINUTE},
    timer::Timer,
};

/// Monday 28 December 2026, 14:00 UTC.
const NOW: Timestamp = Timestamp(20_815 * DAY + 14 * HOUR);

fn before(milliseconds: u64) -> Timestamp {
    Timestamp(NOW.0 - milliseconds)
}

fn duty() -> Duty {
    Duty {
        text: "Keep every machine below 80% full.".into(),
        timer: None,
        pushed: None,
        works_on: Vec::new(),
        may_start: 0,
        route: None,
        tokens_a_day: 5_000_000,
    }
}

#[test]
fn tokens_are_rounded_to_what_can_be_read() {
    let said = [
        (0, "0"),
        (999, "999"),
        (40_000, "40 thousand"),
        (100_000, "0.1 million"),
        (1_230_000, "1.2 million"),
        (1_960_000, "2 million"),
        (13_600_000, "14 million"),
    ];
    for (count, words) in said {
        assert_eq!(words::tokens(count), words);
    }

    assert_eq!(words::tokens_of(1_200_000, 5_000_000), "1.2 of 5 million");
    assert_eq!(
        words::tokens_of(40_000, 5_000_000),
        "40 thousand of 5 million"
    );
    assert_eq!(words::tokens_of(0, 5_000_000), "0 of 5 million");
}

#[test]
fn a_share_is_never_more_than_all() {
    assert_eq!(words::share(1, 4).to_bits(), 0.25_f32.to_bits());
    assert_eq!(words::share(9, 4).to_bits(), 1_f32.to_bits());
    assert_eq!(words::share(1, 0).to_bits(), 1_f32.to_bits());
}

#[test]
fn a_time_of_day_is_read_only_if_there_is_one() {
    assert_eq!(words::minute_of_day("07:30"), Some(450));
    assert_eq!(words::minute_of_day(" 7:05 "), Some(425));
    for wrong in ["", "7", "24:00", "12:60", "+7:00", "07:00 UTC"] {
        assert_eq!(words::minute_of_day(wrong), None, "{wrong}");
    }
}

#[test]
fn a_moment_is_told_as_a_person_would() {
    assert_eq!(words::ago(before(10), NOW), "just now");
    assert_eq!(words::ago(before(5 * MINUTE), NOW), "5 min ago");
    assert_eq!(words::ago(before(HOUR), NOW), "1 hour ago");
    assert_eq!(words::ago(before(3 * DAY), NOW), "3 days ago");
    assert_eq!(words::day_and_time(NOW, NOW), "Today at 14:00 UTC");
    assert_eq!(words::day_name(before(15 * HOUR), NOW), "Yesterday");
    assert_eq!(words::day_name(before(2 * DAY), NOW), "26 December");
}

#[test]
fn a_duty_says_when_it_runs() {
    let every = |minutes| Duty {
        timer: Some(Timer::Every { minutes }),
        ..duty()
    };
    assert_eq!(words::runs(&every(30)), "Every 30 minutes");
    assert_eq!(words::runs(&every(60)), "Every hour");
    assert_eq!(words::runs(&every(120)), "Every 2 hours");
    let pushed = Some("release/".to_owned());
    let both = Duty {
        timer: Some(Timer::Weekdays { minute_of_day: 420 }),
        pushed: pushed.clone(),
        ..duty()
    };
    assert_eq!(
        words::runs(&both),
        "Weekdays at 07:00 UTC, and when a branch named release/ is pushed"
    );
    assert_eq!(
        words::runs(&Duty { pushed, ..duty() }),
        "When a branch named release/ is pushed"
    );
    assert_eq!(words::runs(&duty()), "When it gets a message");
}

#[test]
fn folders_with_the_same_name_are_told_apart_by_machine() {
    let place = |machine: &str, folder: Option<&str>| Place {
        machine: MachineId::new(machine),
        folder: folder.map(ToOwned::to_owned),
    };
    let named = |places: &[Place]| words::places(places, ToString::to_string);
    assert_eq!(named(&[]), "No folder");
    assert_eq!(
        named(&[place("atlas", Some("/srv/harbour/")), place("orion", None)]),
        "harbour, orion"
    );
    assert_eq!(
        named(&[
            place("atlas", Some("/srv/harbour")),
            place("orion", Some("/srv/harbour")),
        ]),
        "harbour on atlas, harbour on orion"
    );
}

fn disk_keeper(duty: Duty) -> (Book, AgentId, Agent) {
    let mut book = Book::default();
    let agent = AgentId::generate();
    let start = Start {
        agent,
        chat: ChatId::generate(),
        name: "Disk keeper".into(),
        group: None,
        duty,
        instructions: String::new(),
    };
    let start = Action::Start(Box::new(start));
    let changes = act(&book, Actor::Person, &start, NOW);
    assert!(changes.is_ok());
    book.apply(&changes.unwrap_or_default(), 1);
    let known = book.agents[&agent].value.clone();
    (book, agent, known)
}

#[test]
fn an_agent_that_needs_an_answer_says_so_before_anything_else() {
    let (book, agent, mut known) = disk_keeper(duty());
    known.waiting.clear();
    let state = |known: &_, status| words::state(&book, agent, known, status, None, &[], NOW);

    assert_eq!(state(&known, None).text, "Waits for a message");
    known.next_at = Some(Timestamp(NOW.0 + 2 * HOUR));
    assert_eq!(state(&known, None).text, "Next at 16:00 UTC");
    known.next_at = Some(Timestamp(NOW.0 + 2 * DAY));
    assert_eq!(state(&known, None).text, "Next on Wednesday at 14:00 UTC");
    known.paused = true;
    assert_eq!(state(&known, Some(Status::Idle)).mark, Mark::Paused);
    let waiting = state(&known, Some(Status::Waiting));
    assert_eq!(
        (waiting.mark, waiting.text.as_str()),
        (Mark::NeedsYou, "Needs you")
    );
}

#[test]
fn an_archived_agent_says_since_when() {
    let (book, agent, mut known) = disk_keeper(duty());
    known.paused = true;
    for (at, expected) in [
        (before(5 * MINUTE), "Archived 5 min ago"),
        (before(16 * DAY), "Archived 12 December"),
    ] {
        known.archived = Some(Archived {
            at,
            by_person: true,
            was_paused: false,
            was_held: false,
            waiting: Vec::new(),
        });
        let state = words::state(&book, agent, &known, None, None, &[], NOW);
        assert_eq!(state.text, expected);
    }
}

#[test]
fn an_agent_whose_machines_are_offline_says_which_it_waits_for() {
    let machine = |name: &str, is_online| MachineSummary {
        machine: MachineId::new(name),
        name: name.into(),
        is_this_machine: false,
        is_online,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: BTreeMap::new(),
        updates: None,
    };
    let on = |names: &[&str]| Duty {
        works_on: names
            .iter()
            .map(|name| Place {
                machine: MachineId::new(*name),
                folder: None,
            })
            .collect(),
        ..duty()
    };
    let machines = [
        machine("atlas", true),
        machine("orion", false),
        machine("willow", false),
    ];
    for (named, chat_on, expected) in [
        (&["orion"][..], None, "Waits for orion, which is offline"),
        (
            &["orion", "willow"],
            None,
            "Waits for orion or willow, which are offline",
        ),
        (&["atlas", "orion"], None, "Starting a round"),
        (
            &["atlas", "orion"],
            Some("orion"),
            "Waits for orion, which is offline",
        ),
        (&["atlas"], Some("orion"), "Starting a round"),
        (
            &["orion"],
            Some("atlas"),
            "Waits for orion, which is offline",
        ),
        (&["juniper"], None, "Waits for a machine that was removed"),
        (&[], None, "Starting a round"),
    ] {
        let (book, agent, mut known) = disk_keeper(on(named));
        known.chat_on = chat_on.map(MachineId::new);
        let state = words::state(&book, agent, &known, None, None, &machines, NOW);
        assert_eq!(state.text, expected, "{named:?}, {chat_on:?}");
    }

    let (book, agent, mut known) = disk_keeper(on(&["atlas"]));
    known.chat_on = Some(MachineId::new("orion"));
    known.claim = Some(Claim {
        prompt: PromptId::generate(),
        machine: MachineId::new("orion"),
        at: NOW,
        until: NOW,
        wakes: Vec::new(),
    });
    let state = words::state(&book, agent, &known, None, None, &machines, NOW);
    assert_eq!(state.text, "Waits for orion, which is offline");

    let (book, agent, mut known) = disk_keeper(on(&["orion"]));
    known.paused = true;
    let state = words::state(&book, agent, &known, None, None, &machines, NOW);
    assert_eq!(state.text, "Paused");
}

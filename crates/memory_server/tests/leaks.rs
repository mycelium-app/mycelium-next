//! A group never learns that memories exist which it may not read.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::{BTreeMap, BTreeSet};

use memory_protocol::{
    access::Level,
    contract::{Audience, Remember},
    memory::{MemoryId, Place},
    message::Update,
};
use memory_server::tools::{Called, KnownGroup, remember_from_app, used_by_app};
use runtime_client::app::ToolError;
use runtime_protocol::{
    id::{ChatId, GroupId},
    settings::Rule,
};
use serde_json::{Value, json};
use support::{World, agent};

fn new(text: &str) -> Value {
    json!({ "text": text, "subject": "harbour", "heading": "Testing" })
}

/// Every call that could tell something about the secret memory `id`.
fn probes(id: &str) -> Vec<(&'static str, Value)> {
    let text = "The greenhouse code is 4711.";
    let side = json!({ "id": id, "label": "4711" });
    let read = json!({ "id": id, "version": "1" });
    vec![
        ("recall", json!({ "query": "greenhouse code" })),
        (
            "recall",
            json!({ "query": "greenhouse code", "groups": "all" }),
        ),
        (
            "recall",
            json!({ "query": "greenhouse code", "groups": ["Home"] }),
        ),
        (
            "recall",
            json!({ "query": "greenhouse code", "groups": "Home" }),
        ),
        ("remember", new(text)),
        ("remember_for_every_group", new(text)),
        ("list_subjects", json!({})),
        ("list_memories", json!({})),
        ("list_memories", json!({ "group": "Home" })),
        ("list_memories", json!({ "subject": "harbour" })),
        ("check_memory", json!({ "id": id })),
        (
            "report_outdated",
            json!({ "id": id, "reason": "It moved." }),
        ),
        (
            "report_disagreement",
            json!({ "first": side, "second": side }),
        ),
        (
            "change_memory",
            json!({ "id": id, "text": text, "version": "1" }),
        ),
        (
            "join_memories",
            json!({ "memories": [read, read], "text": text, "about": "codes" }),
        ),
        (
            "forget_memories",
            json!({ "ids": [id], "about": "codes", "reason": "it changed" }),
        ),
    ]
}

/// What an agent is told, without the IDs, which are new each time.
fn told(called: Result<Called, ToolError>) -> Result<(String, Option<String>), ToolError> {
    let called = called?;
    let words = called.text.split_inclusive([' ', '"', ',']);
    let words = words.filter(|word| {
        let id = word.trim_end_matches([' ', '"', ',']);
        id.parse::<MemoryId>().is_err() && id.parse::<ChatId>().is_err()
    });
    Ok((words.collect(), called.note))
}

#[test]
fn every_tool_answers_as_if_a_memory_that_may_not_be_read_did_not_exist() {
    let mut with_secret = World::new();
    let (work, home) = (with_secret.work, with_secret.home);
    let shown = with_secret.add(Place::Group(work), "The greenhouse is locked.");
    let mut without = World::new();
    without.groups = with_secret.groups.clone();
    without.now = with_secret.now;
    without.work = work;
    without.home = home;
    let same = with_secret.memory(shown).clone();
    without.apply(Update {
        memories: [(shown, Some(same))].into(),
        ..Update::default()
    });
    let id = with_secret.add(Place::Group(home), "The greenhouse code is 4711.");
    let report = json!({ "id": id.to_string(), "reason": "The greenhouse lock is new." });
    with_secret.call(Some(home), "report_outdated", report);
    without.now = with_secret.now;

    let probed: BTreeSet<&str> = probes("").iter().map(|(tool, _)| *tool).collect();
    let tools = memory_server::tools::tools();
    let tools: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(probed, tools);

    for approved in [false, true] {
        let mut caller = agent(Some(work));
        caller.approved = approved;
        for (tool, arguments) in probes(&id.to_string()) {
            let seen = with_secret.call_as(&caller, tool, arguments.clone());
            let expected = without.call_as(&caller, tool, arguments.clone());
            assert_eq!(told(seen), told(expected), "{tool} {arguments}");
        }
    }

    assert_eq!(with_secret.memory(id).used.times, 0);
}

#[test]
fn a_group_that_may_not_be_read_is_as_unknown_as_one_that_does_not_exist() {
    let mut world = World::new();
    let work = Some(world.work);
    let ask = |group: &str| json!({ "query": "port", "groups": [group] });

    let hidden = world.refusal(work, "recall", ask("Home"));
    let missing = world.refusal(work, "recall", ask("Attic"));

    assert_eq!(hidden.replace("Home", "Attic"), missing);
}

#[test]
fn the_order_of_results_does_not_depend_on_hidden_memories() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.add(Place::Group(work), "The queue is slow.");
    world.add(Place::Group(work), "The port is closed.");
    let query = json!({ "query": "queue port" });
    let before = world.call(Some(work), "recall", query.clone()).text;

    for _ in 0..5 {
        world.add(Place::Group(home), "Another port.");
    }

    assert_eq!(world.call(Some(work), "recall", query).text, before);
}

#[test]
fn a_chat_in_no_group_reads_only_what_every_group_knows() {
    let mut world = World::new();
    let work = world.work;
    world.add(Place::Group(work), "The test server uses port 4100.");
    world.add(Place::EveryGroup, "atlas answers SSH on port 2222.");

    let found = world.call(None, "recall", json!({ "query": "port" }));

    assert!(found.text.contains("2222"));
    assert!(!found.text.contains("4100"));
}

#[test]
fn asking_first_names_the_group_and_says_nothing_about_its_memories() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.set_access(Some(home), Place::Group(work), Level::AskFirst);
    let query = json!({ "query": "port" });
    let empty = world.call(Some(home), "recall", query.clone()).text;
    let id = world.add(Place::Group(work), "The test server uses port 4100.");

    assert_eq!(world.call(Some(home), "recall", query).text, empty);
    assert!(empty.contains("Work"));
    let check = json!({ "id": id.to_string() });
    world.refusal(Some(home), "check_memory", check);
}

#[test]
fn memories_behind_ask_first_are_read_only_when_a_person_allowed_it() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.set_access(Some(home), Place::Group(work), Level::AskFirst);
    world.add(Place::Group(work), "The test server uses port 4100.");
    let mut caller = agent(Some(home));

    for (tool, arguments) in [
        ("recall", json!({ "groups": ["Work"], "query": "port" })),
        ("list_memories", json!({ "group": "Work" })),
    ] {
        caller.approved = false;
        let asked = world.call_as(&caller, tool, arguments.clone());
        caller.approved = true;
        let allowed = world.call_as(&caller, tool, arguments).unwrap();

        assert_eq!(asked, Err(ToolError::AskFirst), "{tool}");
        assert!(allowed.text.contains("4100"), "{tool}");
    }
}

#[test]
fn a_person_who_allowed_one_group_is_asked_again_for_another() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    let club = GroupId::generate();
    let name = "Club".to_owned();
    let is_here = true;
    world.groups.insert(club, KnownGroup { name, is_here });
    for (group, text) in [(work, "The port is 4100."), (club, "The port is 4200.")] {
        world.set_access(Some(home), Place::Group(group), Level::AskFirst);
        world.add(Place::Group(group), text);
    }
    let of = |group: &str| json!({ "groups": [group], "query": "port" });
    let mut caller = agent(Some(home));

    caller.approved = true;
    let work = world.call_as(&caller, "recall", of("Work")).unwrap();
    caller.approved = false;
    let club = world.call_as(&caller, "recall", of("Club"));

    assert!(work.text.contains("4100"), "{}", work.text);
    assert!(!work.text.contains("4200"), "{}", work.text);
    assert_eq!(club, Err(ToolError::AskFirst));
}

#[test]
fn a_group_that_only_reads_changes_nothing() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.set_access(Some(home), Place::Group(work), Level::Read);
    let id = world.add(Place::Group(work), "The test server uses port 4100.");
    let before = world.everything.clone();
    let version = world.version(id);
    let id = id.to_string();

    for (tool, arguments) in [
        ("check_memory", json!({ "id": id })),
        (
            "change_memory",
            json!({ "id": id, "text": "Port 1.", "version": version }),
        ),
        (
            "forget_memories",
            json!({ "ids": [id], "about": "ports", "reason": "it changed" }),
        ),
    ] {
        world.refusal(Some(home), tool, arguments);
    }

    assert_eq!(world.everything, before);
}

#[test]
fn reading_and_saving_start_allowed_and_everything_that_forgets_starts_denied() {
    let rules = memory_server::tools::tools();
    let rules = rules
        .iter()
        .map(|tool| (tool.name.as_str(), tool.kind.start_rule()));
    let rules: BTreeMap<&str, Rule> = rules.collect();

    for tool in ["recall", "list_subjects", "list_memories", "remember"] {
        assert_eq!(rules[tool], Rule::Allow, "{tool}");
    }

    assert_eq!(rules["change_memory"], Rule::Ask);
    assert_eq!(rules["join_memories"], Rule::Deny);
    assert_eq!(rules["forget_memories"], Rule::Deny);
}

#[test]
fn a_group_that_this_machine_may_not_use_is_named_as_left_out() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.groups.get_mut(&work).unwrap().is_here = false;
    let line = "Not included, because this computer may not use them: Work.";
    let named = json!({ "query": "port", "groups": ["Work"] });

    let hidden = world.call(Some(home), "recall", json!({ "query": "port" }));
    world.set_access(Some(home), Place::Group(work), Level::AskFirst);
    let recalled = world.call(Some(home), "recall", named);
    let listed = world.call(Some(home), "list_memories", json!({ "group": "Work" }));
    world.set_access(Some(home), Place::Group(work), Level::Read);
    let id = world.add(Place::Group(work), "The test server uses port 4100.");
    let outdated = json!({ "id": id.to_string(), "reason": "It moved." });
    let reported = world.refusal(Some(home), "report_outdated", outdated);

    assert!(!hidden.text.contains("Work"), "{}", hidden.text);
    assert!(recalled.text.ends_with(line), "{}", recalled.text);
    assert!(listed.text.ends_with(line), "{}", listed.text);
    assert!(reported.ends_with(line), "{reported}");
}

#[test]
fn an_app_is_answered_as_if_a_memory_that_may_not_be_read_did_not_exist() {
    let mut with_secret = World::new();
    let (work, home) = (with_secret.work, with_secret.home);
    let id = with_secret.add(Place::Group(home), "The greenhouse code is 4711.");
    let mut without = World::new();
    without.groups = with_secret.groups.clone();
    without.now = with_secret.now;
    let every = [Place::EveryGroup, Place::Group(work), Place::Group(home)];
    let without_home = [Place::EveryGroup, Place::Group(work)];

    for here in [BTreeSet::from(every), BTreeSet::from(without_home)] {
        for r#for in [Audience::Group, Audience::EveryGroup] {
            for approved in [false, true] {
                let request = Remember {
                    id: MemoryId::generate(),
                    at: with_secret.now,
                    chat: ChatId::generate(),
                    group: Some(work),
                    project: Some("harbour".to_owned()),
                    text: "The greenhouse code is 4711.".to_owned(),
                    r#for,
                    approved,
                };
                let [seen, expected] = [&with_secret, &without].map(|world| {
                    let answer = remember_from_app(
                        &world.everything,
                        &world.index,
                        &world.groups,
                        &here,
                        &request,
                        world.now,
                    );
                    answer.map(|(answer, _)| answer)
                });

                assert_eq!(seen, expected, "{request:?}");
            }
        }

        let used = used_by_app(
            &with_secret.everything,
            &here,
            Some(work),
            ChatId::generate(),
            &[id],
            with_secret.now,
        );
        assert_eq!(used, Update::default());
    }
}

#![allow(clippy::unwrap_used)]

mod world;

use runtime_protocol::{
    app::{Address, Record, Scope},
    id::{ChatId, GroupId, PromptId},
    raw::RawJson,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use swarm_protocol::{
    action::{Action, Actor, act},
    agent::Wake,
    book::Book,
    id::{AgentId, EventId, MessageId, TalkId},
    key::Key,
    settings::Limits,
};
use world::{NOW, World, duty, world};

fn record(key: &str, value: &str, version: u64) -> Record {
    Record {
        address: Address {
            scope: Scope::Group(None),
            key: key.into(),
        },
        value: RawJson::parse(value.into()).unwrap(),
        version,
    }
}

#[test]
fn a_key_is_read_as_it_was_written() {
    let agent = AgentId::generate();
    let talk = TalkId::generate();
    for key in [
        Key::Agent(agent),
        Key::Instructions(agent),
        Key::Round(agent, PromptId::generate()),
        Key::Talk(talk),
        Key::Message(talk, MessageId::generate()),
        Key::Event(EventId::generate()),
        Key::Gone(agent),
        Key::Group,
        Key::Limits,
    ] {
        assert_eq!(key.to_string().parse(), Ok(key));
    }
}

#[test]
fn an_agent_of_an_older_version_is_read_with_defaults() {
    let agent = AgentId::generate();
    let chat = ChatId::generate();
    let value = format!(
        r#"{{"name":"Gardener","chat":"{chat}","started_by":null,"started_at":1,
            "duty":{{"text":"Tidy.","timer":null,"tokens_a_day":5}}}}"#
    );
    let mut book = Book::default();
    book.put(&record(&format!("agent/{agent}"), &value, 1));

    let agent = book.agent(agent).unwrap();
    assert_eq!(agent.duty.may_start, 0);
    assert!(!agent.paused && agent.waiting.is_empty());
}

#[test]
fn a_record_of_a_newer_version_is_left_alone() {
    let agent = AgentId::generate();
    let mut book = Book::default();
    book.put(&record(&format!("agent/{agent}"), r#"{"shape":"new"}"#, 1));
    book.put(&record("something/else", "1", 2));

    assert!(book.agents.is_empty());
    assert!(book.is_unreadable(Key::Agent(agent)));
    let pause = act(&book, Actor::Person, &Action::Pause { agent }, NOW);
    assert!(pause.is_err());
}

/// A newer version of Swarm adds a field to a record, and to the duty in it.
fn add_fields(world: &mut World, key: Key) {
    let mut record = stored(world, key);
    let mut value: Value = record.value.read().unwrap();
    value["newer"] = json!(7);
    if let Some(duty) = value.get_mut("duty") {
        duty["newer"] = json!(8);
    }

    record.value = RawJson::of(&value).unwrap();
    world.book.put(&record);
}

fn stored(world: &World, key: Key) -> Record {
    let mut records = world.book.records().into_iter();
    records
        .find(|record| record.address.key == key.to_string())
        .unwrap()
}

fn fields(world: &World, key: Key) -> Value {
    stored(world, key).value.read().unwrap()
}

#[test]
fn a_changed_agent_keeps_what_a_newer_version_added() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let key = Key::Agent(agent);
    add_fields(&mut world, key);

    world.person(Action::Pause { agent });
    let paused = fields(&world, key);
    assert_eq!(paused["paused"], true);
    assert_eq!(
        (&paused["newer"], &paused["duty"]["newer"]),
        (&json!(7), &json!(8))
    );

    let mut changed = duty();
    changed.text = "Keep atlas below 70% full.".into();
    let group = Some(GroupId::generate());
    world.person(Action::ChangeDuty {
        agent,
        duty: Box::new(changed),
        group,
        chat: ChatId::generate(),
    });
    assert_eq!(world.book.group_of(agent), Some(group));
    let moved = fields(&world, key);
    assert_eq!(moved["duty"]["text"], "Keep atlas below 70% full.");
    assert_eq!(
        (&moved["newer"], &moved["duty"]["newer"]),
        (&json!(7), &json!(8))
    );
}

/// The fields of an agent that decide in Swarm of Mycelium Runtime 0.14.8 whether it
/// runs and who may resume it.
#[derive(Serialize, Deserialize)]
struct OlderAgent {
    paused: bool,
    held: bool,
    waiting: Vec<Wake>,
}

#[test]
fn an_older_version_keeps_an_archived_agent_paused_and_archived() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let key = Key::Agent(agent);
    world.person(Action::Archive { agent });

    let mut record = stored(&world, key);
    let mut older: OlderAgent = record.value.read().unwrap();
    assert!(older.paused && older.held);

    older.waiting.push(Wake::Resumed);
    record.value = RawJson::keeping_unknown(&older, &record.value).unwrap();
    world.book.put(&record);
    assert!(world.agent(agent).is_archived());

    world.person(Action::Restore { agent });
    assert!(world.agent(agent).paused && world.agent(agent).waiting.is_empty());
}

#[test]
fn an_agent_that_a_person_resumed_with_an_older_version_is_not_archived() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    world.person(Action::Archive { agent });

    let mut record = stored(&world, Key::Agent(agent));
    let mut older: OlderAgent = record.value.read().unwrap();
    older.paused = false;
    older.held = false;
    record.value = RawJson::keeping_unknown(&older, &record.value).unwrap();
    world.book.put(&record);
    assert!(!world.agent(agent).is_archived());

    world.person(Action::Pause { agent });
    assert!(!world.agent(agent).is_archived());
}

#[test]
fn a_changed_talk_keeps_what_a_newer_version_added() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let talk = world.talk(Actor::Person, &[lead]).unwrap();
    add_fields(&mut world, Key::Talk(talk));

    world.say(Actor::Person, talk, "Billing can wait.").unwrap();
    world.person(Action::EndTalk {
        talk,
        agreement: None,
        memory: None,
    });
    let ended = fields(&world, Key::Talk(talk));
    assert!(!ended["ended"].is_null());
    assert_eq!(ended["newer"], 7);
}

#[test]
fn changed_choices_keep_what_a_newer_version_added() {
    let mut world = world();
    world.person(Action::ChangeLimits(Limits { tokens_a_day: 1000 }));
    world.link(None, &[]);
    add_fields(&mut world, Key::Limits);
    add_fields(&mut world, Key::Group);

    world.person(Action::ChangeLimits(Limits { tokens_a_day: 2000 }));
    let limits = fields(&world, Key::Limits);
    assert_eq!(limits, json!({ "tokens_a_day": 2000, "newer": 7 }));

    let mut off = world.book.choices(None);
    off.on = false;
    world.person(Action::ChangeGroup {
        group: None,
        choices: off,
    });
    let choices = fields(&world, Key::Group);
    assert_eq!(
        (&choices["on"], &choices["newer"]),
        (&json!(false), &json!(7))
    );
}

#[test]
fn an_older_report_does_not_undo_a_newer_one() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let old = world.book.agents[&agent].clone();
    world.person(Action::Pause { agent });
    let late = Record {
        address: Address {
            scope: old.scope,
            key: Key::Agent(agent).to_string(),
        },
        value: RawJson::of(&old.value).unwrap(),
        version: old.version,
    };
    world.book.put(&late);
    assert!(world.agent(agent).paused);
}

#[test]
fn an_agent_that_moved_to_another_group_stays_when_its_old_record_goes() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let gone = Address {
        scope: Scope::Network,
        key: Key::Agent(agent).to_string(),
    };
    world.book.remove(&gone);
    assert!(world.book.agent(agent).is_some());
}

#![allow(clippy::unwrap_used)]

mod world;

use runtime_protocol::{
    app::{Address, Record, Scope},
    id::{ChatId, PromptId},
    raw::RawJson,
};
use swarm_protocol::{
    action::{Action, Actor, act},
    book::Book,
    id::{AgentId, EventId, MessageId, TalkId},
    key::Key,
};
use world::{NOW, duty, world};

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

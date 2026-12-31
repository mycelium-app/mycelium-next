#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::MachineSummary,
    notifications::{NoticeQuestion, Show},
};
use serde::Deserialize;
use serde_json::{Value, json};

fn show() -> Value {
    json!({
        "chat": "0197f0a0-0000-7000-8000-000000000001",
        "app": "chat",
        "title": "Plan the harbour",
        "text": "Finished",
        "about": { "position": 4, "term": 1 },
        "is_question": false,
        "question": null,
        "sound": true,
    })
}

#[test]
fn a_notice_of_an_older_version_is_read() {
    let read: NoticeQuestion = serde_json::from_value(json!({ "show": show() })).unwrap();

    let NoticeQuestion::Show(read) = read else {
        panic!("expected something to show, got {read:?}");
    };
    assert!(!read.needs_person);
}

/// As the version before `needs_person` reads it.
#[derive(Deserialize)]
struct OlderShow {
    title: String,
    sound: bool,
}

#[test]
fn an_older_version_reads_a_notice() {
    let show: Show = serde_json::from_value(show()).unwrap();

    let sent = serde_json::to_value(show).unwrap();
    let read: OlderShow = serde_json::from_value(sent).unwrap();

    assert_eq!(
        (read.title.as_str(), read.sound),
        ("Plan the harbour", true)
    );
}

/// As the version before `is_resting` reads it.
#[derive(Deserialize)]
struct OlderMachine {
    name: String,
    is_online: bool,
}

#[test]
fn versions_that_do_not_know_of_resting_machines_and_this_one_read_each_other() {
    let older = json!({
        "machine": "willow",
        "name": "willow",
        "is_this_machine": false,
        "is_online": false,
        "version": null,
        "joined_at": null,
        "offline_since": null,
        "links": [],
        "chats": null,
        "sandbox_gaps": [],
    });
    let mut machine: MachineSummary = serde_json::from_value(older).unwrap();
    assert!(!machine.is_resting);

    machine.is_resting = true;
    let sent = serde_json::to_value(machine).unwrap();
    let read: OlderMachine = serde_json::from_value(sent).unwrap();

    assert_eq!((read.name.as_str(), read.is_online), ("willow", false));
}

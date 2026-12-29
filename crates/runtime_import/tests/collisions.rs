#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use runtime_import::{ImportedChat, read};
use runtime_log::{Batch, Error, Held, Log, Run};
use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, GroupId, PromptId, Term, Timestamp},
    log::{ChatCreated, ChatFolder, Entry, PromptQueued, Status},
    raw::RawJson,
    settings::LimitChoices,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const CHAT: &str = "8a6e0f5c-3b1d-4c55-9a70-2f1f6f7f0a01";
const OTHER_CHAT: &str = "8a6e0f5c-3b1d-4c55-9a70-2f1f6f7f0a02";
const GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";
const OTHER_GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de11";
const NOW: Timestamp = Timestamp(2_000_000_000_000);

fn imported(chat: &str, group: Option<&str>, messages: &[&str]) -> ImportedChat {
    let conversation = json!({
        "id": chat, "group_id": group, "cwd": "/srv/harbour", "title": "Plan the harbour",
        "status": "done", "created_at": "2026-12-01T08:00:00Z", "archived_at": null,
    });
    let events = messages.iter().flat_map(|text| {
        [
            ("user_message", json!({ "text": text })),
            ("turn_end", json!({ "stop_reason": "end_turn" })),
        ]
    });
    let events: Value = (1..)
        .zip(events)
        .map(|(seq, (kind, payload))| {
            json!({
                "conversation_id": chat, "seq": seq, "kind": kind, "payload": payload,
                "created_at": "2026-12-01T08:00:01Z",
            })
        })
        .collect();
    let conversation = serde_json::from_value(conversation).unwrap();
    let events: Vec<_> = serde_json::from_value(events).unwrap();
    read(&conversation, &events, &BTreeMap::new(), BTreeSet::new()).unwrap()
}

fn save(log: &Log, chat: &ImportedChat) -> runtime_log::Result<Held> {
    let run = Run {
        term: Term::FIRST,
        after: None,
        entries: chat.entries.clone(),
    };
    let batch = Batch {
        term: Term::FIRST,
        runs: vec![run],
    };
    log.receive(chat.chat, Term::FIRST, &batch)
}

fn new_log() -> (TempDir, Log) {
    let folder = tempfile::tempdir().unwrap();
    let log = Log::open(folder.path().join("log.db")).unwrap();
    (folder, log)
}

fn entries(log: &Log, chat: ChatId) -> Vec<Entry> {
    log.read(chat, FollowFrom::Start, usize::MAX)
        .unwrap()
        .entries
}

fn prompt(text: &str) -> PromptQueued {
    PromptQueued {
        prompt: PromptId::generate(),
        content: RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap(),
    }
}

#[test]
fn an_imported_chat_is_saved_whole_and_waits_for_a_person() {
    let (_folder, log) = new_log();
    let chat = imported(CHAT, Some(GROUP), &["Hello", "Again"]);

    save(&log, &chat).unwrap();

    assert_eq!(chat.chat, CHAT.parse().unwrap());
    assert_eq!(entries(&log, chat.chat), chat.entries);
    let state = log.state(chat.chat).unwrap();
    assert_eq!(state, log.state_from_entries(chat.chat).unwrap());
    assert_eq!(state.group, Some(GROUP.parse().unwrap()));
    assert_eq!(state.title(), Some("Plan the harbour"));
    assert_eq!(state.status(), Status::Idle);
    assert!(state.queue.is_empty());
    assert_eq!(state.interrupted, None);
    assert_eq!(state.session, None);
    assert_eq!(state.first_unreadable, None);
}

#[test]
fn the_same_import_again_changes_nothing_also_after_the_chat_went_on() {
    let (_folder, log) = new_log();
    let chat = imported(CHAT, None, &["Hello"]);
    save(&log, &chat).unwrap();
    save(&log, &chat).unwrap();
    assert_eq!(entries(&log, chat.chat), chat.entries);
    log.queue_prompt(chat.chat, Term::FIRST, NOW, &prompt("Go on"))
        .unwrap();
    let went_on = entries(&log, chat.chat);

    save(&log, &chat).unwrap();

    assert_eq!(entries(&log, chat.chat), went_on);
}

#[test]
fn a_chat_of_runtime_with_the_same_id_is_not_overwritten() {
    let (_folder, log) = new_log();
    let chat = imported(CHAT, Some(GROUP), &["Hello"]);
    let created = ChatCreated {
        group: Some(OTHER_GROUP.parse::<GroupId>().unwrap()),
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: None,
        limits: LimitChoices::default(),
    };
    log.create_chat(chat.chat, Term::FIRST, NOW, &created)
        .unwrap();
    log.queue_prompt(chat.chat, Term::FIRST, NOW, &prompt("Mine"))
        .unwrap();
    let before = entries(&log, chat.chat);

    let refused = save(&log, &chat);

    assert!(matches!(refused, Err(Error::TwoWriters(_))), "{refused:?}");
    assert_eq!(entries(&log, chat.chat), before);
    let state = log.state(chat.chat).unwrap();
    assert_eq!(state.group, created.group);
}

#[test]
fn an_import_with_other_content_or_another_group_is_refused() {
    let (_folder, log) = new_log();
    let chat = imported(CHAT, Some(GROUP), &["Hello"]);
    save(&log, &chat).unwrap();

    for other in [
        imported(CHAT, Some(GROUP), &["Hello", "More"]),
        imported(CHAT, Some(GROUP), &["Something else"]),
        imported(CHAT, Some(OTHER_GROUP), &["Hello"]),
        imported(CHAT, None, &["Hello"]),
    ] {
        let refused = save(&log, &other);

        assert!(matches!(refused, Err(Error::TwoWriters(_))), "{refused:?}");
        assert_eq!(entries(&log, chat.chat), chat.entries);
        assert_eq!(log.state(chat.chat).unwrap().group, chat.group);
    }
}

#[test]
fn an_import_leaves_other_chats_as_they_are() {
    let (_folder, log) = new_log();
    let other = imported(OTHER_CHAT, None, &["Hello"]);
    save(&log, &other).unwrap();

    save(&log, &imported(CHAT, Some(GROUP), &["Hello"])).unwrap();

    assert_eq!(entries(&log, other.chat), other.entries);
    assert_eq!(log.state(other.chat).unwrap().group, None);
    assert_eq!(log.chats(&BTreeSet::new()).unwrap().len(), 2);
}

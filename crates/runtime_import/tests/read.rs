#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};

use runtime_import::{Conversation, Error, ImportedChat, images, read};
use runtime_protocol::{
    id::{Position, Tag, Term, Timestamp},
    import::{FILES, PICTURES, QUEUED_MESSAGES, TOOL_OUTPUTS, UNKNOWN_QUEUE},
    log::{ChatFolder, Entry, Event, TurnOutcome},
};
use serde_json::{Value, json};

const CHAT: &str = "8a6e0f5c-3b1d-4c55-9a70-2f1f6f7f0a01";
const OTHER_CHAT: &str = "8a6e0f5c-3b1d-4c55-9a70-2f1f6f7f0a02";
const GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";
const MAP: &str = "5a105e8b9d40e1329780d62ea2265d8a5a105e8b9d40e1329780d62ea2265d8a";
const NOTES: &str = "c0ffee8b9d40e1329780d62ea2265d8a5a105e8b9d40e1329780d62ea2265d8a";

fn conversation(changes: Value) -> Conversation {
    let mut conversation = json!({
        "id": CHAT,
        "owner": "11111111-1111-4111-8111-111111111111",
        "node_id": "22222222-2222-4222-8222-222222222222",
        "agent": "claude",
        "cwd": "/srv/harbour",
        "title": "Plan the harbour",
        "status": "review",
        "acp_session_id": "session-1",
        "mode": null,
        "model": null,
        "project": null,
        "group_id": GROUP,
        "created_at": "2026-12-01T08:00:00Z",
        "updated_at": "2026-12-01T09:00:00Z",
        "archived_at": null,
        "queued_messages": 0,
    });
    for (name, value) in changes.as_object().unwrap() {
        conversation[name] = value.clone();
    }

    serde_json::from_value(conversation).unwrap()
}

/// Events numbered from 1, one second apart.
fn events(events: &[(&str, Value)]) -> Vec<runtime_import::Event> {
    let events = (1..).zip(events).map(|(seq, (kind, payload))| {
        json!({
            "conversation_id": CHAT,
            "seq": seq,
            "kind": kind,
            "payload": payload,
            "created_at": format!("2026-12-01T08:00:{seq:02}.250Z"),
        })
    });
    serde_json::from_value(events.collect()).unwrap()
}

fn said(text: &str) -> (&'static str, Value) {
    let content = json!({ "type": "text", "text": text });
    let update = json!({ "sessionUpdate": "agent_message_chunk", "content": content });
    ("acp_update", json!({ "update": update }))
}

fn asked(text: &str) -> (&'static str, Value) {
    let prompt = "99999999-9999-4999-8999-999999999999";
    (
        "user_message",
        json!({ "text": text, "prompt_id": prompt, "attachments": [] }),
    )
}

fn turn_end(reason: &str) -> (&'static str, Value) {
    ("turn_end", json!({ "stop_reason": reason }))
}

fn import(changes: Value, given: &[(&str, Value)]) -> ImportedChat {
    let tags = BTreeSet::from([Tag::new("chat")]);
    read(
        &conversation(changes),
        &events(given),
        &BTreeMap::new(),
        tags,
    )
    .unwrap()
}

fn read_all(entries: &[Entry]) -> Vec<Event> {
    let events = entries.iter().map(|entry| entry.read().unwrap().unwrap());
    events.collect()
}

fn prompts(chat: &ImportedChat) -> Vec<Value> {
    let events = read_all(&chat.entries).into_iter();
    let prompts = events.filter_map(|event| match event {
        Event::PromptQueued(queued) => Some(queued.content.read().unwrap()),
        _ => None,
    });
    prompts.collect()
}

fn updates(chat: &ImportedChat) -> Vec<Value> {
    let events = read_all(&chat.entries).into_iter();
    let updates = events.filter_map(|event| match event {
        Event::AcpMessage(message) => {
            let message: Value = message.message.read().unwrap();
            Some(message["params"]["update"].clone())
        }
        _ => None,
    });
    updates.collect()
}

fn outcomes(chat: &ImportedChat) -> Vec<TurnOutcome> {
    let events = read_all(&chat.entries).into_iter();
    let outcomes = events.filter_map(|event| match event {
        Event::TurnEnded(ended) => Some(ended.outcome),
        _ => None,
    });
    outcomes.collect()
}

#[test]
fn a_chat_keeps_its_id_group_folder_and_title() {
    let chat = import(
        json!({}),
        &[asked("Hello"), said("Hi"), turn_end("end_turn")],
    );

    assert_eq!(chat.chat.to_string(), CHAT);
    assert_eq!(chat.group.unwrap().to_string(), GROUP);
    let Event::ChatCreated(created) = &read_all(&chat.entries)[0] else {
        panic!("the log does not begin with the chat");
    };
    assert_eq!(created.group, chat.group);
    assert_eq!(created.folder, ChatFolder::Chosen("/srv/harbour".into()));
    assert_eq!(created.tags, BTreeSet::from([Tag::new("chat")]));
    assert_eq!(updates(&chat).last().unwrap()["title"], "Plan the harbour");
}

#[test]
fn a_chat_without_a_group_stays_without_one() {
    let mut given = json!({
        "id": CHAT, "cwd": "", "title": "Loose", "status": "done",
        "created_at": "2026-12-01T08:00:00Z", "archived_at": null,
    });
    let absent = serde_json::from_value(given.clone()).unwrap();
    given["group_id"] = Value::Null;
    let null = serde_json::from_value(given).unwrap();

    for conversation in [absent, null] {
        let chat = read(&conversation, &[], &BTreeMap::new(), BTreeSet::new()).unwrap();

        assert_eq!(chat.group, None);
        let Event::ChatCreated(created) = &read_all(&chat.entries)[0] else {
            panic!("the log does not begin with the chat");
        };
        assert_eq!(created.group, None);
        assert_eq!(created.folder, ChatFolder::Throwaway);
    }
}

#[test]
fn messages_keep_their_text_order_and_times() {
    let first = "  Räume auf:\n\n\t- \"quotes\" \\ and 🐚\u{200b}\n";
    let second = "Same words";

    let chat = import(
        json!({}),
        &[
            asked(first),
            said("One, "),
            said("two.\n"),
            turn_end("end_turn"),
            asked(second),
            asked(second),
            said("Three."),
            turn_end("end_turn"),
        ],
    );

    let text = |text: &str| json!([{ "type": "text", "text": text }]);
    assert_eq!(prompts(&chat), [text(first), text(second), text(second)]);
    let answers: Vec<_> = updates(&chat)
        .into_iter()
        .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
        .collect();
    let texts: Vec<_> = answers.iter().map(|it| &it["content"]["text"]).collect();
    assert_eq!(texts, ["One, ", "two.\n", "Three."]);
    assert_eq!(answers[0]["messageId"], answers[1]["messageId"]);
    assert_ne!(answers[1]["messageId"], answers[2]["messageId"]);

    let started = 1_796_112_000_000;
    assert_eq!(chat.entries[0].at, Timestamp(started));
    assert_eq!(chat.entries[1].kind, "prompt_queued");
    assert_eq!(chat.entries[1].at, Timestamp(started + 1_250));
    let last = chat.entries.last().unwrap();
    assert_eq!(last.at, Timestamp(started + 8_250));
}

#[test]
fn entries_are_a_complete_first_term() {
    let chat = import(
        json!({}),
        &[asked("Hello"), said("Hi"), turn_end("end_turn")],
    );

    for (position, entry) in (1..).zip(&chat.entries) {
        assert_eq!(entry.position, Position(position));
        assert_eq!(entry.term, Term::FIRST);
    }
}

#[test]
fn tool_calls_and_plans_are_kept_and_the_rest_is_counted() {
    let update = |update: Value| ("acp_update", json!({ "update": update }));

    let chat = import(
        json!({}),
        &[
            asked("Look"),
            update(json!({ "sessionUpdate": "usage_update", "used": 5 })),
            update(json!({
                "sessionUpdate": "tool_call", "toolCallId": "call-1", "title": "Read map.txt",
                "kind": "read", "status": "pending",
            })),
            ("permission_request", json!({ "request_id": "1" })),
            (
                "permission_resolved",
                json!({ "request_id": "1", "option_id": "allow" }),
            ),
            update(json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "call-1", "status": "completed",
            })),
            update(json!({
                "sessionUpdate": "plan",
                "entries": [{ "content": "Measure", "priority": "high", "status": "pending" }],
            })),
            ("a_kind_of_a_later_version", json!({})),
            update(json!({ "sessionUpdate": "usage_update", "used": 9 })),
            turn_end("end_turn"),
        ],
    );

    let updates = updates(&chat);
    assert_eq!(updates[0]["title"], "Read map.txt");
    assert_eq!(updates[1]["toolCallId"], "call-1");
    assert_eq!(updates[1]["status"], "completed");
    assert_eq!(updates[2]["plan"]["entries"][0]["content"], "Measure");
    let counted = [
        ("a_kind_of_a_later_version", 1),
        ("permission_request", 1),
        ("permission_resolved", 1),
        ("usage_update", 2),
    ];
    let counted = counted.map(|(kind, count)| (kind.to_owned(), count));
    assert_eq!(chat.left_out, BTreeMap::from(counted));
}

#[test]
fn outputs_that_mycelium_may_have_cut_and_queued_messages_are_counted() {
    let call = |id: &str, kind: &str| {
        let update = json!({ "sessionUpdate": "tool_call", "toolCallId": id, "kind": kind });
        ("acp_update", json!({ "update": update }))
    };
    let done = |id: &str, text: &str| {
        let content = json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
        let update = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": id, "status": "completed",
            "content": content,
        });
        ("acp_update", json!({ "update": update }))
    };

    let chat = import(
        json!({ "queued_messages": 2 }),
        &[
            asked("Look"),
            call("1", "read"),
            done("1", "First line"),
            call("2", "search"),
            done("2", ""),
            call("3", "execute"),
            done("3", "Whole output"),
            call("4", "fetch"),
            done("4", "First line"),
            turn_end("end_turn"),
        ],
    );

    let counted = [(QUEUED_MESSAGES, 2), (TOOL_OUTPUTS, 2)];
    let counted = counted.map(|(kind, count)| (kind.to_owned(), count));
    assert_eq!(chat.left_out, BTreeMap::from(counted));
}

#[test]
fn a_mycelium_that_does_not_count_its_queue_is_not_taken_to_have_none() {
    let chat = import(json!({ "queued_messages": null }), &[asked("Look")]);

    let unknown = BTreeMap::from([(UNKNOWN_QUEUE.to_owned(), 1)]);
    assert_eq!(chat.left_out, unknown);
}

#[test]
fn an_image_is_kept_and_other_files_are_named() {
    let given = events(&[
        (
            "user_message",
            json!({ "text": "See", "attachments": [
                { "sha256": MAP, "name": "map.png", "media_type": "image/png", "size": 3 },
                { "sha256": NOTES, "name": "notes.pdf", "media_type": "application/pdf", "size": 9 },
            ] }),
        ),
        turn_end("end_turn"),
    ]);
    assert_eq!(images(&given), BTreeSet::from([MAP.to_owned()]));
    let link = |sha256: &str, name: &str, kind: &str, size: u64| {
        json!({
            "type": "resource_link", "name": name, "mimeType": kind, "size": size,
            "uri": format!("/api/v1/attachments/{sha256}"),
        })
    };
    let notes = link(NOTES, "notes.pdf", "application/pdf", 9);
    let text = json!({ "type": "text", "text": "See" });
    let image = json!({ "type": "image", "mimeType": "image/png", "data": "AQID" });
    let missing = link(MAP, "map.png", "image/png", 3);

    for (files, expected, lost) in [
        (
            BTreeMap::from([(MAP.to_owned(), vec![1, 2, 3])]),
            image,
            None,
        ),
        (BTreeMap::new(), missing, Some(&1)),
    ] {
        let chat = read(&conversation(json!({})), &given, &files, BTreeSet::new()).unwrap();

        assert_eq!(prompts(&chat), [json!([expected, notes, text])]);
        assert_eq!(chat.left_out.get(PICTURES), lost);
        assert_eq!(chat.left_out.get(FILES), Some(&1));
    }
}

#[test]
fn turns_end_as_they_did() {
    let chat = import(
        json!({}),
        &[
            asked("1"),
            turn_end("cancelled"),
            asked("2"),
            turn_end("max_tokens"),
            asked("3"),
            ("error", json!({ "message": "The provider is down." })),
            turn_end("error"),
            asked("4"),
        ],
    );

    assert_eq!(
        outcomes(&chat),
        [
            TurnOutcome::Stopped,
            TurnOutcome::CutShort {
                reason: "max_tokens".into()
            },
            TurnOutcome::Failed {
                message: "The provider is down.".into()
            },
            TurnOutcome::Stopped,
        ]
    );
}

#[test]
fn the_next_agent_gets_a_summary() {
    let chat = import(
        json!({ "archived_at": "2026-12-02T10:00:00Z" }),
        &[
            asked("Where is the key?"),
            said("Under the mat."),
            turn_end("end_turn"),
        ],
    );

    let events = read_all(&chat.entries);
    let [
        ..,
        Event::SummaryWritten(summary),
        Event::ArchiveChanged(archive),
    ] = &events[..]
    else {
        panic!("the log does not end with a summary: {events:?}");
    };
    assert!(summary.text.contains("Where is the key?"));
    assert!(summary.text.contains("Under the mat."));
    assert!(archive.archived);
}

#[test]
fn importing_twice_gives_the_same_entries() {
    let given = [asked("Hello"), said("Hi"), turn_end("end_turn")];

    assert_eq!(import(json!({}), &given), import(json!({}), &given));
}

#[test]
fn a_chat_that_still_works_is_refused() {
    for changes in [
        json!({ "status": "working" }),
        json!({ "status": "input" }),
        json!({ "agent_active": true }),
    ] {
        let refused = read(
            &conversation(changes),
            &[],
            &BTreeMap::new(),
            BTreeSet::new(),
        );

        assert!(matches!(refused, Err(Error::StillWorking)), "{refused:?}");
    }
}

#[test]
fn an_event_of_another_chat_is_refused() {
    let given = json!([{
        "conversation_id": CHAT, "seq": 1, "kind": "user_message",
        "payload": { "text": "Mine" }, "created_at": "2026-12-01T08:00:01Z",
    }, {
        "conversation_id": OTHER_CHAT, "seq": 2, "kind": "user_message",
        "payload": { "text": "Not mine" }, "created_at": "2026-12-01T08:00:02Z",
    }]);
    let given: Vec<_> = serde_json::from_value(given).unwrap();

    let refused = read(
        &conversation(json!({})),
        &given,
        &BTreeMap::new(),
        BTreeSet::new(),
    );

    assert!(
        matches!(&refused, Err(Error::OtherChat { found, .. }) if found.to_string() == OTHER_CHAT),
        "{refused:?}"
    );
}

#[test]
fn a_missing_page_of_events_is_refused() {
    let given = [
        asked("1"),
        turn_end("end_turn"),
        asked("2"),
        turn_end("end_turn"),
    ];
    let mut from_the_middle = events(&given);
    from_the_middle.remove(0);
    let mut with_a_gap = events(&given);
    with_a_gap.remove(2);

    for (given, missing) in [(from_the_middle, 1), (with_a_gap, 3)] {
        let refused = read(
            &conversation(json!({})),
            &given,
            &BTreeMap::new(),
            BTreeSet::new(),
        );

        assert!(
            matches!(refused, Err(Error::MissingEvent { expected, .. }) if expected == missing),
            "{refused:?}"
        );
    }
}

#[test]
fn a_message_that_cannot_be_read_is_refused() {
    let given = events(&[("user_message", json!({ "words": "Hello" }))]);

    let refused = read(
        &conversation(json!({})),
        &given,
        &BTreeMap::new(),
        BTreeSet::new(),
    );

    assert!(
        matches!(refused, Err(Error::UnreadableEvent { event: 1, .. })),
        "{refused:?}"
    );
}

#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::{
        ChatProgress, Command, Context, FromClient, FromServer, MachineSummary, ProgressAmount,
        Reply,
    },
    id::{ChatId, Position, PromptId, Term, Timestamp},
    log::{AcpMessage, AcpSide, Entry, Event, Status, WithdrawnBy},
    raw::RawJson,
    settings::LimitChoices,
};
use serde_json::json;

const ODDLY_FORMATTED_ACP: &str =
    r#"{"z": 1.10, "a" : 12345678901234567890123, "text":"\u00e9", "z": 2}"#;

fn acp_entry() -> serde_json::Result<Entry> {
    let event = Event::from(AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::parse(ODDLY_FORMATTED_ACP.to_owned())?,
    });
    Ok(Entry {
        position: Position::FIRST,
        term: Term::FIRST,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data()?,
    })
}

#[test]
fn an_acp_message_reaches_a_client_byte_for_byte() {
    let sent = FromServer::Entries {
        chat: ChatId::generate(),
        entries: vec![acp_entry().unwrap()],
    };

    let received = serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();

    let FromServer::Entries { entries, .. } = received else {
        panic!("expected entries, got {received:?}");
    };
    let Some(Event::AcpMessage(message)) = entries[0].read().unwrap() else {
        panic!("expected an ACP message, got {:?}", entries[0]);
    };
    assert_eq!(message.message.as_str(), ODDLY_FORMATTED_ACP);
}

#[test]
fn prompt_content_reaches_the_server_byte_for_byte() {
    let content = r#"[ {"type":"text", "text":"hi"} ]"#;
    let sent = FromClient::Request {
        id: 1,
        command: Command::SendPrompt {
            chat: ChatId::generate(),
            prompt: PromptId::generate(),
            content: RawJson::parse(content.to_owned()).unwrap(),
        },
    };

    let line = serde_json::to_string(&sent).unwrap();

    assert!(line.contains(content));
    assert_eq!(serde_json::from_str::<FromClient>(&line).unwrap(), sent);
}

#[test]
fn an_entry_from_a_newer_version_is_forwarded_unchanged() {
    let line = r#"{"position":4,"term":2,"at":5,"kind":"from_the_future","data":{"new": [1]}}"#;

    let entry: Entry = serde_json::from_str(line).unwrap();

    assert_eq!(entry.read().unwrap(), None);
    assert_eq!(serde_json::to_string(&entry).unwrap(), line);
}

#[test]
fn a_known_entry_keeps_fields_added_by_a_newer_version() {
    let line = r#"{"position":4,"term":2,"at":5,"kind":"stop_requested","data":{"by":"willow"}}"#;

    let entry: Entry = serde_json::from_str(line).unwrap();

    assert!(matches!(
        entry.read().unwrap(),
        Some(Event::StopRequested(_))
    ));
    assert_eq!(serde_json::to_string(&entry).unwrap(), line);
}

#[test]
fn a_known_entry_with_broken_data_is_an_error() {
    let line = r#"{"position":4,"term":2,"at":5,"kind":"turn_ended","data":{}}"#;

    let entry: Entry = serde_json::from_str(line).unwrap();

    assert!(entry.read().is_err());
}

/// An entry as version 1 of the protocol stored it.
fn old_event(kind: &str, data: &str) -> Event {
    let entry = Entry {
        kind: kind.to_owned(),
        data: RawJson::parse(data.to_owned()).unwrap(),
        ..acp_entry().unwrap()
    };
    entry.read().unwrap().unwrap()
}

#[test]
fn entries_from_before_routes_and_limits_can_still_be_read() {
    let created = r#"{"group":null,"folder":"throwaway","tags":[],"agent":null}"#;
    let withdrawn = r#"{"prompt":"00000000-0000-4000-8000-000000000001"}"#;
    let starting = r#"{"harness":"claude","model":null,"folder":"/work"}"#;

    let Event::ChatCreated(created) = old_event("chat_created", created) else {
        panic!("not a created chat");
    };
    let Event::PromptWithdrawn(withdrawn) = old_event("prompt_withdrawn", withdrawn) else {
        panic!("not a withdrawn prompt");
    };
    let Event::AgentStarting(starting) = old_event("agent_starting", starting) else {
        panic!("not a starting agent");
    };

    assert_eq!(created.route, None);
    assert_eq!(created.limits, LimitChoices::default());
    assert_eq!(withdrawn.by, WithdrawnBy::Person);
    assert_eq!(starting.machine, None);
}

#[test]
fn a_machine_that_says_nothing_about_versions_is_still_read() {
    let told = serde_json::json!({
        "machine": "orion", "name": "orion", "is_this_machine": false, "is_online": true,
        "version": null, "joined_at": null, "offline_since": null, "links": [], "chats": null,
        "sandbox_gaps": [],
    });

    let machine: MachineSummary = serde_json::from_value(told).unwrap();

    assert!(machine.harness_versions.is_empty());
    assert_eq!(machine.updates, None);
}

#[test]
fn an_older_server_sends_a_status_without_progress() {
    let chat = ChatId::generate();
    let changed = json!({ "status_changed": { "chat": chat, "status": "working" } });
    let following = json!({ "following": { "newest": null, "status": "working" } });

    let read: FromServer = serde_json::from_value(changed.clone()).unwrap();
    let answer: Reply = serde_json::from_value(following.clone()).unwrap();

    let status = Status::Working;
    let progress = None;
    let expected = FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: progress.clone(),
    };
    assert_eq!(read, expected);
    assert_eq!(serde_json::to_value(read).unwrap(), changed);
    let expected = Reply::Following {
        newest: None,
        status,
        progress,
        context: None,
    };
    assert_eq!(answer, expected);
    assert_eq!(serde_json::to_value(answer).unwrap(), following);
}

#[test]
fn the_progress_of_a_chat_reaches_a_client() {
    let amount = ProgressAmount {
        done: 340_000_000,
        total: 1_200_000_000,
    };
    let sent = FromServer::StatusChanged {
        chat: ChatId::generate(),
        status: Status::Working,
        waits_for: None,
        progress: Some(ChatProgress {
            text: "Moving to orion".to_owned(),
            amount: Some(amount),
            percent: None,
        }),
    };

    let line = serde_json::to_string(&sent).unwrap();

    assert_eq!(serde_json::from_str::<FromServer>(&line).unwrap(), sent);
}

#[test]
fn a_client_learns_what_came_before_the_newest_entries() {
    let sent = Reply::Following {
        newest: None,
        status: Status::Idle,
        progress: None,
        context: Some(Context {
            entries: Vec::new(),
            has_earlier: true,
        }),
    };

    let message = serde_json::to_value(&sent).unwrap();

    let context = json!({ "entries": [], "has_earlier": true });
    assert_eq!(message["following"]["context"], context);
    assert_eq!(serde_json::from_value::<Reply>(message).unwrap(), sent);
}

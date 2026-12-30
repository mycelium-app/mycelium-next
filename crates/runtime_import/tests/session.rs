//! Sessions that agents keep on this machine, as `runtime_harness` reads them.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use runtime_import::{ImportedChat, Session, read_session};
use runtime_protocol::{
    id::{HarnessId, SessionId, Tag, Timestamp},
    log::{ChatFolder, Event, TurnOutcome},
};
use serde_json::{Value, json};

fn session() -> Session {
    Session {
        harness: HarnessId::new("claude"),
        id: SessionId::new("session-1"),
        group: None,
        folder: "/srv/garden".to_owned(),
        title: "Plan the garden".to_owned(),
        updated_at: Timestamp(1_796_112_000_000),
    }
}

fn import(updates: &[Value]) -> ImportedChat {
    let tags = BTreeSet::from([Tag::new("chat")]);
    read_session(&session(), updates.to_vec(), tags).unwrap()
}

fn events(chat: &ImportedChat) -> Vec<Event> {
    let events = chat.entries.iter().map(|it| it.read().unwrap().unwrap());
    events.collect()
}

fn part(kind: &str, message: &str, text: &str) -> Value {
    json!({
        "sessionUpdate": kind, "messageId": message,
        "content": { "type": "text", "text": text },
    })
}

/// The prompts, the ends of turns and the agent's updates, in order.
fn story(chat: &ImportedChat) -> Vec<String> {
    let lines = events(chat).into_iter().filter_map(|event| match event {
        Event::PromptQueued(it) => {
            let content: Value = it.content.read().unwrap();
            let parts = content.as_array().unwrap().iter();
            let texts: Vec<_> = parts.map(|it| it["text"].as_str().unwrap()).collect();
            Some(format!("asked {}", texts.join("|")))
        }
        Event::AcpMessage(it) => {
            let message: Value = it.message.read().unwrap();
            let update = &message["params"]["update"];
            Some(update["sessionUpdate"].as_str().unwrap().to_owned())
        }
        Event::TurnEnded(it) => {
            assert_eq!(it.outcome, TurnOutcome::Finished);
            Some("end".to_owned())
        }
        _ => None,
    });
    lines.collect()
}

#[test]
fn a_session_becomes_turns_between_what_the_person_said() {
    let chat = import(&[
        json!({ "sessionUpdate": "user_message", "messageId": "a", "content": [] }),
        part("user_message_chunk", "a", "Hello"),
        part("user_message_chunk", "a", "there"),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "1", "title": "Read" }),
        part("agent_message_chunk", "b", "Hi"),
        json!({ "sessionUpdate": "cursor_update", "cursorId": "x" }),
        part("user_message_chunk", "c", "And now?"),
        part("user_message_chunk", "d", "Quickly"),
        part("agent_message_chunk", "e", "Done"),
        json!({ "sessionUpdate": "replay_complete" }),
        json!({ "sessionUpdate": "a_kind_of_a_later_version" }),
    ]);

    let wanted = [
        "asked Hello|there",
        "tool_call_update",
        "agent_message_chunk",
        "end",
        "asked And now?",
        "end",
        "asked Quickly",
        "agent_message_chunk",
        "end",
        "session_info_update",
    ];
    assert_eq!(story(&chat), wanted);
    assert_eq!(chat.left_out.len(), 1);
    assert_eq!(chat.left_out["a_kind_of_a_later_version"], 1);
    let events = events(&chat);
    let Event::ChatCreated(created) = &events[0] else {
        panic!("the log does not begin with the chat");
    };
    assert_eq!(created.folder, ChatFolder::Chosen("/srv/garden".into()));
    assert!(matches!(events.last(), Some(Event::SummaryWritten(it)) if it.text.contains("Hello")));
}

#[test]
fn parts_without_an_id_that_come_in_a_row_are_one_message() {
    let said = |text: &str| {
        let content = json!({ "type": "text", "text": text });
        json!({ "sessionUpdate": "user_message_chunk", "content": content })
    };
    let answer = part("agent_message_chunk", "b", "Hi");

    let chat = import(&[said("One"), said("Two"), answer.clone(), said("Three")]);

    let wanted = [
        "asked One|Two",
        "agent_message_chunk",
        "end",
        "asked Three",
        "end",
        "session_info_update",
    ];
    assert_eq!(story(&chat), wanted);
}

#[test]
fn a_session_is_always_the_same_chat() {
    let updates = [part("user_message_chunk", "a", "Hello")];

    let chat = import(&updates);

    assert_eq!(chat, import(&updates));
    let of_codex = Session {
        harness: HarnessId::new("codex"),
        ..session()
    };
    let of_codex = read_session(&of_codex, updates.to_vec(), BTreeSet::new()).unwrap();
    assert_ne!(chat.chat, of_codex.chat);
}

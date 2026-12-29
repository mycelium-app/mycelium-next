#![allow(clippy::unwrap_used)]

use runtime_harness::summary::{changed_options, summary};
use runtime_protocol::{
    id::{Position, PromptId, SessionId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, Entry, Event, PromptAccepted, PromptQueued, SessionOrigin,
        SessionReady,
    },
    raw::RawJson,
};
use serde_json::{Value, json};

fn log(events: Vec<Event>) -> Vec<Entry> {
    let entries = events.into_iter().zip(1..).map(|(event, number)| Entry {
        position: Position(number),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    });
    entries.collect()
}

fn asked(words: &str, is_accepted: bool) -> Vec<Event> {
    sent(&json!([{ "type": "text", "text": words }]), is_accepted)
}

fn sent(blocks: &Value, is_accepted: bool) -> Vec<Event> {
    let prompt = PromptId::generate();
    let content = RawJson::of(blocks).unwrap();
    let mut events = vec![PromptQueued { prompt, content }.into()];
    if is_accepted {
        events.push(
            PromptAccepted {
                prompt,
                message_id: "m1".to_owned(),
            }
            .into(),
        );
    }

    events
}

fn update(update: Value) -> Event {
    let message = json!({ "method": "session/update", "params": { "update": update } });
    AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(&message).unwrap(),
    }
    .into()
}

fn chunk(id: &str, words: &str) -> Event {
    update(
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id,
        "content": { "type": "text", "text": words } }),
    )
}

#[test]
fn it_tells_who_said_what_in_order_and_once() {
    let mut events = asked("Fix the bug", true);
    events.push(chunk("m1", "Look"));
    events.push(chunk("m1", "ing."));
    events.push(update(
        json!({ "sessionUpdate": "agent_message", "messageId": "m1",
        "content": [{ "type": "text", "text": "Looking." }] }),
    ));
    events.push(update(
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
        "title": "Run the tests" }),
    ));
    events.extend(asked("Not sent yet", false));

    assert_eq!(
        summary(&log(events)),
        "Person: Fix the bug\n\nYou: Looking.\n\nYou used a tool: Run the tests"
    );
}

#[test]
fn it_says_where_a_person_sent_an_image() {
    let image = json!({ "type": "image", "data": "aGVyb24=", "mimeType": "image/png" });
    let mut events = sent(
        &json!([image, { "type": "text", "text": "Like this" }]),
        true,
    );
    events.extend(sent(&json!([image]), true));

    let image = "[An image]";
    assert_eq!(
        summary(&log(events)),
        format!("Person: {image}\nLike this\n\nPerson: {image}")
    );
}

#[test]
fn a_long_chat_keeps_its_end() {
    let mut events = asked("the beginning", true);
    events.push(chunk("m1", &"é".repeat(60_000)));
    events.extend(asked("the end", true));

    let text = summary(&log(events));

    assert!(text.contains("the end") && !text.contains("the beginning"));
    assert!(text.chars().count() < 41_000);
}

#[test]
fn only_what_a_person_changed_and_the_agent_accepted_is_kept() {
    let says = |from, message: Value| -> Event {
        let message = RawJson::of(&message).unwrap();
        AcpMessage { from, message }.into()
    };
    let asks = |id: &str, option: &str, value: Value| {
        let params = json!({ "sessionId": "s1", "configId": option, "type": "id", "value": value });
        let method = "session/set_config_option";
        says(
            AcpSide::Client,
            json!({ "id": id, "method": method, "params": params }),
        )
    };
    let accepts = |id: &str| {
        let result = json!({ "configOptions": [] });
        says(AcpSide::Agent, json!({ "id": id, "result": result }))
    };
    let refuses = says(
        AcpSide::Agent,
        json!({ "id": "option", "error": { "code": -32602, "message": "No" } }),
    );
    let events = vec![
        asks("setting", "mode", json!("ours")),
        accepts("setting"),
        asks("option", "model", json!("small")),
        accepts("option"),
        asks("option", "fast", json!(true)),
        accepts("option"),
        asks("option", "model", json!("large")),
        accepts("option"),
        asks("option", "model", json!("refused")),
        refuses,
    ];

    let changed = changed_options(&log(events));
    let changed: Vec<_> = changed
        .iter()
        .map(|it| (it.option.as_str(), it.value.as_str()))
        .collect();
    assert_eq!(changed, [("fast", "true"), ("model", "\"large\"")]);
}

#[test]
fn an_option_the_agent_changed_later_keeps_its_newest_value() {
    let says = |message: Value| -> Event {
        let message = RawJson::of(&message).unwrap();
        AcpMessage {
            from: AcpSide::Agent,
            message,
        }
        .into()
    };
    let mode = |value: &str| {
        json!([{ "configId": "mode", "name": "Mode", "category": "mode", "type": "select",
            "currentValue": value, "options": [{ "value": value, "name": value }] }])
    };
    let reports = |session: &str, value: &str| {
        let update =
            json!({ "sessionUpdate": "config_option_update", "configOptions": mode(value) });
        let params = json!({ "sessionId": session, "update": update });
        says(json!({ "method": "session/update", "params": params }))
    };
    let ready = || -> Event {
        SessionReady {
            session: SessionId::new("s1"),
            origin: SessionOrigin::New,
            setup: RawJson::of(&json!({})).unwrap(),
        }
        .into()
    };
    let asks = json!({ "id": "option", "method": "session/set_config_option",
        "params": { "sessionId": "s1", "configId": "mode", "type": "id", "value": "plan" } });
    let mut events = vec![
        ready(),
        AcpMessage {
            from: AcpSide::Client,
            message: RawJson::of(&asks).unwrap(),
        }
        .into(),
        says(json!({ "id": "option", "result": { "configOptions": mode("plan") } })),
        reports("a subagent", "default"),
    ];
    let value = |events: &[Event]| changed_options(&log(events.to_vec()))[0].value.clone();
    assert_eq!(value(&events).as_str(), "\"plan\"");

    let settled = says(json!({ "id": "option", "result": { "configOptions": mode("plan-2") } }));
    let mut answered = events.clone();
    answered[2] = settled;
    assert_eq!(value(&answered).as_str(), "\"plan-2\"");

    events.push(reports("s1", "acceptEdits"));
    assert_eq!(value(&events).as_str(), "\"acceptEdits\"");

    events.push(says(
        json!({ "id": "open", "result": { "sessionId": "s1" } }),
    ));
    events.push(reports("s1", "default"));
    events.push(ready());
    assert_eq!(value(&events).as_str(), "\"acceptEdits\"");
}

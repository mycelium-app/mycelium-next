#![allow(clippy::unwrap_used)]

use runtime_client::app::answer::LastAnswer;
use runtime_protocol::{
    log::{AcpMessage, AcpSide},
    raw::RawJson,
};
use serde_json::{Value, json};

fn sent(from: AcpSide, method: &str, update: &Value) -> AcpMessage {
    let message = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": { "sessionId": "s", "update": update },
    });
    AcpMessage {
        from,
        message: RawJson::of(&message).unwrap(),
    }
}

fn update(update: &Value) -> AcpMessage {
    sent(AcpSide::Agent, "session/update", update)
}

fn part(message: &str, text: &str) -> Value {
    json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": message,
        "content": { "type": "text", "text": text },
    })
}

fn whole(message: &str, texts: &[&str]) -> Value {
    let blocks: Vec<Value> = texts
        .iter()
        .map(|text| json!({ "type": "text", "text": text }))
        .collect();
    json!({ "sessionUpdate": "agent_message", "messageId": message, "content": blocks })
}

fn after(updates: &[Value]) -> LastAnswer {
    let mut answer = LastAnswer::default();
    for one in updates {
        answer.hear(&update(one));
    }

    answer
}

#[test]
fn the_parts_of_the_last_message_are_the_answer() {
    assert_eq!(LastAnswer::default().text(), "");
    let answer = after(&[
        part("one", "I look at the disks."),
        part("two", "Freed "),
        part("two", "4 GB."),
    ]);
    assert_eq!(answer.text(), "Freed 4 GB.");
}

#[test]
fn a_message_that_is_sent_whole_replaces_its_parts() {
    let answer = after(&[part("one", "Fre"), whole("one", &["Freed ", "4 GB."])]);
    assert_eq!(answer.text(), "Freed 4 GB.");
}

#[test]
fn a_message_without_content_changes_nothing() {
    let empty = json!({ "sessionUpdate": "agent_message", "messageId": "one" });
    let answer = after(&[part("one", "Done."), empty]);
    assert_eq!(answer.text(), "Done.");
}

#[test]
fn a_message_goes_on_after_another_one() {
    let mut answer = after(&[
        part("one", "Freed "),
        part("two", "Wait."),
        part("one", "4 GB."),
    ]);
    assert_eq!(answer.text(), "Freed 4 GB.");

    answer.end_turn();
    assert_eq!(answer.text(), "Freed 4 GB.");
    answer.hear(&update(&part("three", "Done.")));
    assert_eq!(answer.text(), "Done.");
}

#[test]
fn only_messages_of_the_agent_to_the_person_count() {
    let mut answer = after(&[part("one", "Done.")]);
    let mut thought = part("two", "Hm.");
    thought["sessionUpdate"] = json!("agent_thought_chunk");
    answer.hear(&update(&thought));
    let other = part("two", "No.");
    answer.hear(&sent(AcpSide::Client, "session/update", &other));
    answer.hear(&sent(AcpSide::Agent, "session/other", &other));
    assert_eq!(answer.text(), "Done.");
}

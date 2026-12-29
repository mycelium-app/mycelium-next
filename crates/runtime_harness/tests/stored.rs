#![allow(clippy::unwrap_used)]

use runtime_harness::stored::StoredUpdates;
use serde_json::json;

#[test]
fn stored_chunks_share_a_message_until_a_plan_interrupts_it() {
    let mut updates = StoredUpdates::default();
    let chunk =
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}});
    let first = updates.translate(1, chunk.clone()).unwrap();
    let next = updates.translate(2, chunk.clone()).unwrap();
    assert!(first["messageId"].is_string());
    assert_eq!(first["messageId"], next["messageId"]);
    let plan = updates
        .translate(3, json!({"sessionUpdate":"plan","entries":[]}))
        .unwrap();
    assert_eq!(plan["sessionUpdate"], "plan_update");
    let last = updates.translate(4, chunk).unwrap();
    assert_ne!(first["messageId"], last["messageId"]);
    assert!(
        updates
            .translate(5, json!({"sessionUpdate":"user_message_chunk"}))
            .is_none()
    );
}

#[test]
fn a_thought_with_its_own_id_separates_the_messages_around_it() {
    let mut updates = StoredUpdates::default();
    let chunk =
        json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}});
    let before = updates.translate(1, chunk.clone()).unwrap();
    let thought = json!({
        "sessionUpdate": "agent_thought_chunk", "messageId": "t1",
        "content": { "type": "text", "text": "hm" },
    });
    let thought = updates.translate(2, thought).unwrap();
    let after = updates.translate(3, chunk).unwrap();

    assert_eq!(thought["messageId"], "t1");
    assert_ne!(before["messageId"], after["messageId"]);
}

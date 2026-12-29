#![allow(clippy::unwrap_used)]

mod support;

use runtime_harness::{conversation::Conversation, spec::Start};
use runtime_protocol::{
    id::{PromptId, SessionId},
    log::{AcpMessage, AcpSide, Event, ExitCause, SessionOrigin, TurnOutcome},
};
use serde_json::json;
use support::{Chat, spec, text};
use tempfile::tempdir;

fn is_ready(event: &Event) -> bool {
    matches!(event, Event::SessionReady(_))
}

fn is_turn_end(event: &Event) -> bool {
    matches!(event, Event::TurnEnded(_))
}

fn outcome(event: Event) -> TurnOutcome {
    match event {
        Event::TurnEnded(ended) => ended.outcome,
        other => panic!("not the end of a turn: {other:?}"),
    }
}

fn session(event: Event) -> (SessionId, SessionOrigin) {
    match event {
        Event::SessionReady(ready) => (ready.session, ready.origin),
        other => panic!("not a session: {other:?}"),
    }
}

fn said(events: &[Event]) -> String {
    let updates = events.iter().filter_map(|event| match event {
        Event::AcpMessage(AcpMessage {
            from: AcpSide::Agent,
            message,
        }) => message.read::<serde_json::Value>().ok(),
        _ => None,
    });
    updates
        .filter(|message| message["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|message| {
            let text = &message["params"]["update"]["content"]["text"];
            text.as_str().map(str::to_owned)
        })
        .collect()
}

#[tokio::test]
async fn a_prompt_is_accepted_answered_and_finished() {
    let folder = tempdir().unwrap();
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &json!({}));
    let (_, origin) = session(chat.until(is_ready).await);
    assert_eq!(origin, SessionOrigin::New);

    let id = PromptId::generate();
    chat.prompt(id, "hello").await;
    chat.until(|event| matches!(event, Event::PromptAccepted(accepted) if accepted.prompt == id))
        .await;
    let end = chat.until(is_turn_end).await;

    assert_eq!(outcome(end), TurnOutcome::Finished);
    assert_eq!(said(&chat.events), "Echo: hello");
}

#[tokio::test]
async fn every_logged_message_is_the_exact_line_and_setup_stays_out() {
    let folder = tempdir().unwrap();
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &json!({}));
    chat.until(is_ready).await;
    chat.prompt(PromptId::generate(), "hello").await;
    chat.until(is_turn_end).await;

    let lines: Vec<String> = chat
        .journal
        .iter()
        .map(|record| format!("{record:?}"))
        .collect();
    for event in &chat.events {
        if let Event::AcpMessage(logged) = event {
            let line = format!("{:?}", logged.message.as_str());
            assert!(lines.iter().any(|journalled| journalled.contains(&line)));
            assert!(!line.contains("session/new"));
            assert!(!line.contains("protocolVersion"));
        }
    }
}

#[tokio::test]
async fn stopping_ends_the_turn_as_stopped() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [[{ "hang": {} }]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    assert_eq!(chat.conversation.stop().unwrap(), None);

    chat.prompt(PromptId::generate(), "wait").await;
    chat.until(|event| matches!(event, Event::PromptAccepted(_)))
        .await;
    let stop = chat.conversation.stop().unwrap();
    chat.send(stop).await;
    assert!(chat.conversation.is_stopping());
    assert_eq!(chat.conversation.stop().unwrap(), None);

    let end = chat.until(is_turn_end).await;
    assert_eq!(outcome(end), TurnOutcome::Stopped);
    assert!(chat.conversation.can_take_prompt());
}

#[tokio::test]
async fn an_agent_that_ignores_a_stop_is_ended_with_its_process() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [[{ "hang": { "ignore_cancel": true } }]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    chat.prompt(PromptId::generate(), "wait").await;
    chat.until(|event| matches!(event, Event::PromptAccepted(_)))
        .await;
    let stop = chat.conversation.stop().unwrap();
    chat.send(stop).await;

    chat.kill().await;

    let [.., end, Event::AgentExited(exited)] = &chat.events[..] else {
        panic!("the exit comes last: {:?}", chat.events);
    };
    assert_eq!(outcome(end.clone()), TurnOutcome::Stopped);
    assert_eq!(exited.cause, ExitCause::Stopped);
}

#[tokio::test]
async fn a_usage_limit_is_told_apart_from_a_failure() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [["usage_limit"]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    chat.prompt(PromptId::generate(), "work").await;

    let end = chat.until(is_turn_end).await;

    assert_eq!(outcome(end), TurnOutcome::OutOfUsage { resets_at: None });
}

#[tokio::test]
async fn a_crash_fails_the_turn() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [[{ "say": { "text": "half" } }, { "crash": { "code": 3 } }]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    chat.prompt(PromptId::generate(), "work").await;

    let end = chat.until(is_turn_end).await;
    assert!(matches!(outcome(end), TurnOutcome::Failed { .. }));

    let Some(Event::AgentExited(exited)) = chat.events.last() else {
        panic!("the exit comes last: {:?}", chat.events);
    };
    assert_eq!(exited.cause, ExitCause::Crashed);
    assert_eq!(chat.conversation.ended(), Some(ExitCause::Crashed));
}

#[tokio::test]
async fn permission_is_given_without_a_person() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [[{ "ask": { "title": "Run the tests" } }]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    chat.prompt(PromptId::generate(), "work").await;

    let end = chat.until(is_turn_end).await;

    assert_eq!(outcome(end), TurnOutcome::Finished);
    assert!(said(&chat.events).contains("allow"));
}

#[tokio::test]
async fn another_process_resumes_the_session() {
    let folder = tempdir().unwrap();
    let mut first = Chat::start(spec(folder.path(), Start::New), folder.path(), &json!({}));
    let (id, _) = session(first.until(is_ready).await);
    first.prompt(PromptId::generate(), "one").await;
    first.until(is_turn_end).await;
    first.kill().await;

    let resume = spec(folder.path(), Start::Resume(id.clone()));
    let mut second = Chat::start(resume, folder.path(), &json!({}));
    let resumed = session(second.until(is_ready).await);

    assert_eq!(resumed, (id, SessionOrigin::Resumed));
    second.prompt(PromptId::generate(), "two").await;
    second.until(is_turn_end).await;
    assert_eq!(said(&second.events), "Echo: two");
}

#[tokio::test]
async fn a_forgotten_session_is_reported_as_lost() {
    let folder = tempdir().unwrap();
    let resume = spec(folder.path(), Start::Resume(SessionId::new("gone")));
    let script = json!({ "forgets_sessions": true });
    let mut chat = Chat::start(resume, folder.path(), &script);

    chat.until(|_| true).await;
    assert!(chat.conversation.has_failed());
    chat.kill().await;

    assert_eq!(chat.conversation.ended(), Some(ExitCause::SessionLost));
    assert!(!chat.events.iter().any(is_ready));
}

#[tokio::test]
async fn a_summary_goes_in_front_of_the_first_prompt_only() {
    let folder = tempdir().unwrap();
    let start = Start::Summarised {
        text: "Before: ".to_owned(),
        images: Vec::new(),
    };
    let mut chat = Chat::start(spec(folder.path(), start), folder.path(), &json!({}));
    let (_, origin) = session(chat.until(is_ready).await);
    assert_eq!(origin, SessionOrigin::Summarised);

    chat.prompt(PromptId::generate(), "one").await;
    chat.until(is_turn_end).await;
    let first = said(&chat.events);
    chat.prompt(PromptId::generate(), "two").await;
    chat.until(is_turn_end).await;
    let both = said(&chat.events);

    assert!(first.contains("Before: ") && first.contains("one"));
    assert_eq!(both.strip_prefix(&first), Some("Echo: two"));
}

#[tokio::test]
async fn carrying_on_from_any_record_gives_the_same_events_and_sends_nothing_twice() {
    let folder = tempdir().unwrap();
    let script = json!({ "turns": [[{ "say": { "text": "a b" } }, { "ask": { "title": "Go" } }]] });
    let mut chat = Chat::start(spec(folder.path(), Start::New), folder.path(), &script);
    chat.until(is_ready).await;
    let id = PromptId::generate();
    chat.prompt(id, "work").await;
    chat.until(is_turn_end).await;

    for split in 0..=chat.journal.len() {
        let (before, after) = chat.journal.split_at(split);
        let mut events = Vec::new();
        let mut conversation = Conversation::default();
        for record in before {
            events.extend(conversation.observe(&chat.spec, record.clone()));
        }

        let stored = serde_json::to_string(&conversation).unwrap();
        let mut restored: Conversation = serde_json::from_str(&stored).unwrap();
        for record in after {
            events.extend(restored.observe(&chat.spec, record.clone()));
        }

        assert_eq!(events, chat.events);
        assert_eq!(restored, chat.conversation);
        assert_eq!(restored.next_message(&chat.spec).unwrap(), None);
        assert_eq!(
            restored.prompt(&chat.spec, id, &text("work")).unwrap(),
            None
        );
    }
}

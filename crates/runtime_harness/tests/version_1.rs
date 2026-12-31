//! An agent that only speaks ACP version 1, played by a shell script.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::fs;

use agent_client_protocol::v2::schema::{
    CreateElicitationRequest, ElicitationMode, EnvVariable, McpServer, McpServerStdio,
};
use common::{Log, close, is_accepted, is_ready, is_turn_end, keeper, program, text};
use runtime_harness::{
    agent::{Agent, Agents},
    harness::Harness,
    spec::{Spec, Start},
};
use runtime_protocol::{
    id::{ChatId, ModelId, PromptId, SessionId, Timestamp},
    log::{AcpSide, Event, TurnOutcome},
    raw::RawJson,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const SCRIPT: &str = r#"while read -r line; do
  printf '%s\n' "$line" >> received
  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  name=${id%%:*}
  [ -f "$name" ] || continue
  if [ "$name" = prompt ]; then cat updates; fi
  printf '{"jsonrpc":"2.0","id":"%s",%s\n' "$id" "$(cat "$name")"
done"#;

/// Answers each request by its method. `updates` are sent before the prompt's
/// answer, which is `ending` without its ID.
async fn start(updates: &[Value], ending: &Value) -> (TempDir, Agent) {
    let (root, spec) = prepare(updates, ending);
    let agents = Agents::new(keeper(), root.path());
    let agent = agents.start(ChatId::generate(), spec, None).await.unwrap();
    (root, agent)
}

fn prepare(updates: &[Value], ending: &Value) -> (TempDir, Spec) {
    let root = tempfile::tempdir().unwrap();
    let options = |model: &str| {
        json!([{
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": model,
            "options": [{ "value": "small", "name": "S" }, { "value": "large", "name": "L" }],
        }])
    };
    let updates = updates.iter().map(|update| {
        let params = json!({ "sessionId": "s1", "update": update });
        json!({ "jsonrpc": "2.0", "method": "session/update", "params": params }).to_string()
    });
    let mut files = vec![
        (
            "initialize",
            json!({ "result": { "protocolVersion": 1, "agentCapabilities": {
                "promptCapabilities": { "image": true },
            } } }),
        ),
        (
            "open",
            json!({ "result": { "sessionId": "s1", "configOptions": options("small") } }),
        ),
        (
            "setting",
            json!({ "result": { "configOptions": options("large") } }),
        ),
        ("prompt", ending.clone()),
    ];
    for (name, answer) in &mut files {
        let answer = answer.to_string();
        let answer = answer.trim_start_matches('{');
        fs::write(root.path().join(name), answer).unwrap();
    }

    let updates: String = updates.map(|line| line + "\n").collect();
    fs::write(root.path().join("updates"), updates).unwrap();
    let spec = Spec {
        harness: Harness::OpenCode,
        program: Some(program("opencode", SCRIPT).to_owned()),
        wrapper: Vec::new(),
        port: None,
        login: None,
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        model: Some(ModelId::new("large")),
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        provider: None,
        web_search: true,
        folder: root.path().to_str().unwrap().to_owned(),
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    };
    (root, spec)
}

async fn run_a_turn(updates: &[Value], ending: &Value) -> (Log, Vec<Value>, Vec<Value>) {
    let (root, mut agent) = start(updates, ending).await;
    let mut log = Log::default();
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("hello"));
    log.until(&mut agent, is_turn_end).await;
    close(agent, &mut log).await;

    let said = log.events.iter().filter_map(|event| match event {
        Event::AcpMessage(it) if it.from == AcpSide::Agent => {
            let message: Value = it.message.read().unwrap();
            message.pointer("/params/update").cloned()
        }
        _ => None,
    });
    let said = said.collect();
    let received = fs::read_to_string(root.path().join("received")).unwrap();
    let received = received
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (log, said, received)
}

fn chunk(kind: &str, words: &str) -> Value {
    json!({ "sessionUpdate": kind, "content": { "type": "text", "text": words } })
}

#[tokio::test]
async fn an_agent_that_takes_images_is_given_them() {
    let ending = json!({ "result": { "stopReason": "end_turn" } });
    let (root, mut agent) = start(&[], &ending).await;
    let mut log = Log::default();
    let image = json!([{ "type": "image", "data": "aGVyb24=", "mimeType": "image/png" }]);
    agent.prompt(PromptId::generate(), &RawJson::of(&image).unwrap());
    log.until(&mut agent, is_turn_end).await;
    close(agent, &mut log).await;
    let received = fs::read_to_string(root.path().join("received")).unwrap();
    assert!(received.contains("aGVyb24="));
}

#[tokio::test]
async fn it_is_spoken_to_in_version_1_and_logged_in_version_2() {
    let updates = [
        chunk("agent_thought_chunk", "Hm"),
        chunk("agent_message_chunk", "Hel"),
        chunk("agent_message_chunk", "lo"),
        json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit", "content": [
            { "type": "diff", "path": "/work/a.txt", "oldText": "one\n", "newText": "two\n" },
        ]}),
        chunk("agent_message_chunk", "Done"),
        json!({ "sessionUpdate": "plan", "entries": [
            { "content": "Test", "priority": "high", "status": "pending" },
        ]}),
    ];
    let ending = json!({ "result": { "stopReason": "end_turn" } });

    let (log, said, received) = run_a_turn(&updates, &ending).await;

    assert_eq!(log.last_outcome(), &TurnOutcome::Finished);
    let methods: Vec<_> = received.iter().map(|message| &message["method"]).collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "session/new",
            "session/set_config_option",
            "session/prompt"
        ]
    );
    assert_eq!(received[0]["params"]["protocolVersion"], 1);
    assert!(received[0]["params"]["clientInfo"].is_object());
    assert_eq!(received[1]["params"]["mcpServers"], json!([]));
    assert_eq!(received[2]["params"]["value"], "large");
    assert!(received[3]["params"]["idempotencyKey"].is_null());

    let kinds: Vec<_> = said.iter().map(|update| &update["sessionUpdate"]).collect();
    assert_eq!(
        kinds,
        [
            "user_message",
            "state_update",
            "agent_thought_chunk",
            "agent_message_chunk",
            "agent_message_chunk",
            "tool_call_update",
            "agent_message_chunk",
            "plan_update",
            "state_update",
        ]
    );
    let message = |place: usize| said[place]["messageId"].as_str().unwrap();
    assert_eq!(message(3), message(4), "one message in two chunks");
    assert_ne!(message(2), message(3), "a thought is not the message");
    assert_ne!(message(4), message(6), "a tool call ends the message");

    let diff = &said[5]["content"][0];
    assert_eq!(
        diff["changes"][0],
        json!({ "operation": "modify", "path": "/work/a.txt" })
    );
    assert_eq!(
        diff["patch"]["text"],
        "diff --git /work/a.txt /work/a.txt\n--- /work/a.txt\n+++ /work/a.txt\n\
         @@ -1 +1 @@\n-one\n+two\n"
    );
}

/// Vibe keeps the tools of a server on disk for as long as the names of its variables are the
/// same. It ignores their values.
#[tokio::test]
async fn each_start_of_vibe_gives_its_servers_another_variable() {
    let ending = json!({ "result": { "stopReason": "end_turn" } });
    let (root, mut spec) = prepare(&[], &ending);
    let server = McpServerStdio::new("tools", "/bin/tools");
    let server = server.env(vec![EnvVariable::new("ATLAS", "1")]);
    spec.mcp_servers = vec![McpServer::Stdio(server)];
    let agents = Agents::new(keeper(), root.path());
    let mut starts = Vec::new();
    for (harness, start) in [
        (Harness::Vibe, Start::New),
        (Harness::Vibe, Start::New),
        (Harness::Vibe, Start::Resume(SessionId::new("s1"))),
        (Harness::OpenCode, Start::New),
    ] {
        spec.harness = harness;
        spec.start = start;
        let mut agent = agents
            .start(ChatId::generate(), spec.clone(), None)
            .await
            .unwrap();
        let mut log = Log::default();
        log.until(&mut agent, is_ready).await;
        close(agent, &mut log).await;

        let received = fs::read_to_string(root.path().join("received")).unwrap();
        let messages = received.lines().map(serde_json::from_str::<Value>);
        let opening = messages.map(Result::unwrap).rfind(|it| it["id"] == "open");
        let variables = opening.unwrap()["params"]["mcpServers"][0]["env"].clone();
        assert_eq!(variables[0]["name"], "ATLAS");
        starts.push(variables[1].clone());
    }

    assert!(starts[..3].iter().all(|it| {
        it["name"]
            .as_str()
            .unwrap()
            .starts_with("MYCELIUM_RUNTIME_START_")
    }));
    assert_ne!(starts[0]["name"], starts[1]["name"]);
    assert_ne!(starts[1]["name"], starts[2]["name"]);
    assert_eq!(starts[3], Value::Null, "only Vibe needs it");
}

/// Vibe 3.2.9 leaves out that the schema of its form is an object.
#[tokio::test]
async fn every_question_of_vibe_can_be_read_in_version_2() {
    let options = json!([
        { "const": "Heron", "title": "Heron" },
        { "const": "Wren", "title": "Wren (Recommended)" },
    ]);
    let one = json!({
        "title": "Bird", "description": "Which bird?", "oneOf": options, "type": "string",
    });
    let many = json!({
        "title": "Birds", "description": "Which birds?", "items": { "anyOf": options }, "type": "array",
    });
    for questions in [
        json!({ "q0": one }),
        json!({ "q0": many }),
        json!({ "q0": one, "q1": many, "q2": one }),
    ] {
        let names: Vec<&String> = questions.as_object().unwrap().keys().collect();
        let line = json!({ "jsonrpc": "2.0", "id": 0, "method": "elicitation/create", "params": {
            "message": "User input required", "sessionId": "s1", "toolCallId": "t1",
            "requestedSchema": { "properties": questions, "required": names }, "mode": "form",
        } });
        let ending = json!({ "result": { "stopReason": "end_turn" } });
        let (root, mut agent) = start(&[], &ending).await;
        fs::write(root.path().join("updates"), format!("{line}\n")).unwrap();
        let mut log = Log::default();
        log.until(&mut agent, is_ready).await;
        agent.prompt(PromptId::generate(), &text("hello"));
        log.until(&mut agent, is_turn_end).await;
        close(agent, &mut log).await;

        let mut asked = log.events.iter().filter_map(|event| match event {
            Event::AcpMessage(it) if it.from == AcpSide::Agent => {
                let message: Value = it.message.read().unwrap();
                (message["method"] == "elicitation/create").then(|| message["params"].clone())
            }
            _ => None,
        });
        let asked: CreateElicitationRequest =
            serde_json::from_value(asked.next().unwrap()).unwrap();
        let ElicitationMode::Form(form) = asked.mode else {
            panic!("not a form");
        };
        assert_eq!(json!(form.requested_schema.properties), questions);
    }
}

#[tokio::test]
async fn a_turn_says_what_the_answer_to_its_prompt_says_it_used() {
    let usage = json!({ "inputTokens": 100, "outputTokens": 20, "totalTokens": 120 });
    let ending = json!({ "result": { "stopReason": "end_turn", "usage": usage } });
    let (log, _, _) = run_a_turn(&[], &ending).await;

    let tokens = log.events.iter().find_map(|event| match event {
        Event::TurnEnded(ended) => Some(ended.tokens),
        _ => None,
    });
    assert_eq!(tokens, Some(Some(120)));
}

#[tokio::test]
async fn a_limit_in_words_counts_as_out_of_usage() {
    let error = json!({ "code": -32603, "message": "Usage limit reached for this week" });
    let (log, _, _) = run_a_turn(&[], &json!({ "error": error })).await;

    let resets_at: Option<Timestamp> = None;
    assert_eq!(log.last_outcome(), &TurnOutcome::OutOfUsage { resets_at });
}

#[tokio::test]
async fn free_usage_that_is_used_up_counts_as_out_of_usage() {
    let error = json!({ "code": -32603, "message": "Free usage exceeded, subscribe to Go" });
    let (log, _, _) = run_a_turn(&[], &json!({ "error": error })).await;

    let resets_at: Option<Timestamp> = None;
    assert_eq!(log.last_outcome(), &TurnOutcome::OutOfUsage { resets_at });
}

#[tokio::test]
async fn another_error_fails_the_turn() {
    let error = json!({ "code": -32603, "message": "The network is down" });
    let (log, _, _) = run_a_turn(&[], &json!({ "error": error })).await;

    let message = "The network is down".to_owned();
    assert_eq!(log.last_outcome(), &TurnOutcome::Failed { message });
}

#[tokio::test]
async fn a_second_prompt_waits_for_the_end_of_the_first_turn() {
    let ending = json!({ "result": { "stopReason": "end_turn" } });
    let (_root, mut agent) = start(&[], &ending).await;
    let mut log = Log::default();
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("one"));
    agent.prompt(PromptId::generate(), &text("two"));
    while log.count(is_turn_end) < 2 {
        log.read(&mut agent).await;
    }

    let steps = log
        .events
        .iter()
        .filter(|it| is_accepted(it) || is_turn_end(it));
    let steps: Vec<_> = steps.map(Event::kind).collect();
    assert_eq!(
        steps,
        [
            "prompt_accepted",
            "turn_ended",
            "prompt_accepted",
            "turn_ended"
        ]
    );
    close(agent, &mut log).await;
}

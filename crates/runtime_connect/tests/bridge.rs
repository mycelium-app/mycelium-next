//! What an app sees, for both versions of ACP.
#![allow(clippy::unwrap_used)]

mod support;

use runtime_protocol::{
    command::Command,
    id::{ChatId, HarnessId, MachineId, Position, PromptId, SessionId},
    log::{
        AgentExited, AgentStarting, ChatMoved, ChatPaused, ExitCause, LimitsChanged, PromptQueued,
        PromptWithdrawn, SessionOrigin, SessionReady, TurnOutcome, TurnStarted, WithdrawnBy,
    },
    raw::RawJson,
};
use serde_json::{Value, json};
use support::{App, Runtime, chunk};

const PERMISSION: &str = r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"sessionId":"harness-1","title":"Run the tests?","description":"Takes a minute","subject":{"type":"command","command":"cargo test","cwd":"/work"},"options":[{"optionId":"yes","name":"Allow","kind":"allow_once"},{"optionId":"no","name":"Reject","kind":"reject_once"}]}}"#;

fn start_agent(runtime: &Runtime, chat: ChatId) {
    let starting = AgentStarting {
        machine: None,
        account: None,
        moved: None,
        harness: HarnessId::new("claude"),
        model: None,
        folder: "/work".to_owned(),
        sandboxed: false,
    };
    runtime.log(chat, starting);
}

fn end_agent(runtime: &Runtime, chat: ChatId, cause: ExitCause, detail: &str) {
    let detail = detail.to_owned();
    runtime.log(chat, AgentExited { cause, detail });
}

fn fail_to_start(runtime: &Runtime, chat: ChatId) {
    start_agent(runtime, chat);
    end_agent(
        runtime,
        chat,
        ExitCause::NotInstalled,
        "claude is not installed",
    );
}

fn chosen(option: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

#[tokio::test]
async fn says_how_to_start_runtime_when_it_is_not_running() {
    let runtime = Runtime::stopped();
    let mut app = App::start(runtime.folder());

    let id = app
        .request("initialize", json!({ "protocolVersion": 1 }))
        .await;

    let message = app.answer(id).await["error"]["message"].take();
    let message = message.as_str().unwrap();
    assert!(message.contains("is not running"), "{message}");
    assert!(message.contains("Start it with"), "{message}");
}

#[tokio::test]
async fn an_unsupported_version_is_refused_with_the_supported_ones() {
    let runtime = Runtime::start();
    let mut app = App::start(runtime.folder());

    let id = app
        .request("initialize", json!({ "protocolVersion": 0 }))
        .await;

    let error = app.answer(id).await["error"].take();
    assert_eq!(error["code"], -32022);
    assert_eq!(error["data"]["supported"], json!([1, 2]));
}

#[tokio::test]
async fn a_new_session_is_a_new_chat_in_the_apps_folder() {
    let mut runtime = Runtime::start();
    for version in [1, 2] {
        let mut app = App::open(&runtime, version).await;

        let result = app.ask("session/new", json!({ "cwd": "/work" })).await;

        let Command::StartChat(start) = runtime.command().await else {
            panic!("expected a new chat");
        };
        assert_eq!(result["sessionId"], start.chat.to_string());
        assert_eq!(
            serde_json::to_value(start.folder).unwrap(),
            json!({ "chosen": "/work" })
        );
    }
}

#[tokio::test]
async fn a_message_reaches_the_app_byte_for_byte_except_for_the_session() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    let update = r#"{"sessionUpdate":"tool_call_update", "toolCallId":"a","rawInput":{"z": 1.10, "a":12345678901234567890123,"t":"\u00e9"}}"#;
    runtime.agent_says(
        chat,
        &format!(r#"{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionId":"harness-1","update":{update}}}}}"#),
    );

    let line = app.line().await;
    assert!(line.contains(update), "{line}");
    assert!(line.contains(&format!(r#""sessionId":"{chat}""#)), "{line}");
}

#[tokio::test]
async fn a_prompt_is_answered_with_its_message_id_once_the_agent_has_it() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    let id = app.prompt(chat, "hello").await;
    let (prompt, content) = runtime.prompt().await;
    runtime.log(
        chat,
        PromptQueued {
            prompt,
            content: content.clone(),
        },
    );
    runtime.says(chat, "m0", "still busy");
    runtime.accept(chat, prompt, "m1");

    assert_eq!(
        content.read::<Value>().unwrap(),
        json!([{ "type": "text", "text": "hello" }])
    );
    assert_eq!(app.update().await["messageId"], "m0");
    assert_eq!(app.answer(id).await["result"]["messageId"], "m1");
}

#[tokio::test]
async fn a_repeated_prompt_with_the_same_key_is_not_sent_twice() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let params = json!({
        "sessionId": chat,
        "prompt": [{ "type": "text", "text": "hello" }],
        "idempotencyKey": "key-1",
    });
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    app.request("session/prompt", params.clone()).await;
    let (prompt, _) = runtime.prompt().await;
    app.quit().await;

    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let waiting = app.request("session/prompt", params.clone()).await;
    let (repeated, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "m1");
    let answer = app.answer(waiting).await;
    let later = app.ask("session/prompt", params).await;

    assert_eq!(repeated, prompt);
    assert_eq!(answer["result"]["messageId"], "m1");
    assert_eq!(later["messageId"], "m1");
    runtime.no_more_commands();
}

#[tokio::test]
async fn history_is_replayed_then_marked_complete_then_continues_live() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    runtime.update(chat, &chunk("user_message_chunk", "u1", "hi"));
    runtime.update(
        chat,
        &json!({ "sessionUpdate": "state_update", "state": "running" }),
    );
    runtime.says(chat, "m1", "one");
    let mut app = App::open(&runtime, 2).await;

    let id = app
        .request(
            "session/resume",
            json!({ "sessionId": chat, "cwd": "/work", "replayFrom": { "type": "start" } }),
        )
        .await;

    assert_eq!(app.update().await["content"]["text"], "hi");
    assert_eq!(app.update().await["content"]["text"], "one");
    assert_eq!(app.update().await["sessionUpdate"], "replay_complete");
    assert_eq!(app.update().await["state"], "running");
    assert!(app.answer(id).await["error"].is_null());
    runtime.says(chat, "m1", "two");
    assert_eq!(app.update().await["content"]["text"], "two");
}

#[tokio::test]
async fn resuming_without_replay_shows_only_what_comes_next() {
    let runtime = Runtime::start();
    for version in [1, 2] {
        let chat = runtime.new_chat();
        runtime.says(chat, "m1", "old");
        let mut app = App::open(&runtime, version).await;

        app.resume(chat).await;
        runtime.says(chat, "m1", "new");

        assert_eq!(app.update().await["content"]["text"], "new");
    }
}

#[tokio::test]
async fn a_chat_that_does_not_exist_cannot_be_opened() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    runtime.delete(chat);
    let mut app = App::open(&runtime, 1).await;

    let id = app
        .request("session/load", json!({ "sessionId": chat, "cwd": "/work" }))
        .await;

    assert_eq!(app.answer(id).await["error"]["code"], -32002);
}

#[tokio::test]
async fn version_1_loads_history_with_the_users_messages() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let prompt = runtime.queue(chat, "hello");
    runtime.update(chat, &chunk("user_message_chunk", "u1", "hello"));
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "hi");
    runtime.end_turn(chat, TurnOutcome::Finished);
    let mut app = App::open(&runtime, 1).await;

    let id = app
        .request("session/load", json!({ "sessionId": chat, "cwd": "/work" }))
        .await;

    let user = app.update().await;
    assert_eq!(user["sessionUpdate"], "user_message_chunk");
    assert_eq!(user["content"]["text"], "hello");
    assert_eq!(app.update().await["content"]["text"], "hi");
    assert!(app.answer(id).await["error"].is_null());
}

#[tokio::test]
async fn version_1_prompt_is_answered_when_its_turn_ends() {
    let mut runtime = Runtime::start();
    let endings = [
        (TurnOutcome::Finished, "end_turn"),
        (TurnOutcome::Stopped, "cancelled"),
        (
            TurnOutcome::CutShort {
                reason: "refusal".to_owned(),
            },
            "refusal",
        ),
    ];
    let mut app = App::open(&runtime, 1).await;
    for (outcome, reason) in endings {
        let chat = runtime.new_chat();
        app.resume(chat).await;
        let id = app.prompt(chat, "hello").await;
        let (prompt, content) = runtime.prompt().await;

        runtime.end_turn(chat, TurnOutcome::Finished);
        runtime.log(chat, PromptQueued { prompt, content });
        runtime.accept(chat, prompt, "u1");
        runtime.says(chat, "m1", "hi");
        runtime.end_turn(chat, outcome);

        assert_eq!(app.update().await["sessionUpdate"], "agent_message_chunk");
        assert_eq!(app.answer(id).await["result"]["stopReason"], reason);
    }
}

#[tokio::test]
async fn version_1_prompt_fails_when_its_turn_fails() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;

    let id = app.prompt(chat, "hello").await;
    let (prompt, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "u1");
    let resets_at = Some(runtime_protocol::id::Timestamp(1_766_880_000_000));
    runtime.end_turn(chat, TurnOutcome::OutOfUsage { resets_at });

    let error = app.answer(id).await["error"].take();
    assert_eq!(error["code"], -32003);
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("2025-12-28T00:00:00Z"), "{message}");
}

#[tokio::test]
async fn an_agent_that_dies_in_a_turn_leaves_a_version_2_session_idle() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.update(
        chat,
        &json!({ "sessionUpdate": "state_update", "state": "running" }),
    );
    let message = "The agent crashed.".to_owned();
    runtime.end_turn(chat, TurnOutcome::Failed { message });

    assert_eq!(app.update().await["state"], "running");
    let idle = app.update().await;
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["stopReason"], "error");
    assert_eq!(idle["error"]["message"], "The agent crashed.");
}

#[tokio::test]
async fn each_prompt_fails_when_the_agent_cannot_start() {
    let mut runtime = Runtime::start();
    for version in [1, 2] {
        let chat = runtime.new_chat();
        let mut app = App::open(&runtime, version).await;
        app.resume(chat).await;
        for text in ["hello", "try again"] {
            let id = app.prompt(chat, text).await;
            let (prompt, content) = runtime.prompt().await;
            runtime.log(chat, PromptQueued { prompt, content });
            fail_to_start(&runtime, chat);

            let error = app.answer(id).await["error"].take();
            assert_eq!(error["message"], "claude is not installed");
            assert_eq!(
                runtime.command().await,
                Command::WithdrawPrompt { chat, prompt }
            );
            runtime.log(
                chat,
                PromptWithdrawn {
                    prompt,
                    by: WithdrawnBy::Person,
                },
            );
        }
    }
}

#[tokio::test]
async fn a_turn_started_in_one_app_is_shown_in_the_others() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut zed = App::open(&runtime, 1).await;
    let mut other = App::open(&runtime, 2).await;
    zed.resume(chat).await;
    other.resume(chat).await;

    let id = other.prompt(chat, "from elsewhere").await;
    let (prompt, content) = runtime.prompt().await;
    runtime.log(chat, PromptQueued { prompt, content });
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "hi");

    assert_eq!(zed.update().await["content"]["text"], "from elsewhere");
    assert_eq!(zed.update().await["content"]["text"], "hi");
    assert_eq!(other.answer(id).await["result"]["messageId"], "u1");
    assert_eq!(other.update().await["content"]["text"], "hi");
}

#[tokio::test]
async fn a_permission_request_reaches_the_app_and_its_answer_goes_back() {
    let mut runtime = Runtime::start();
    for version in [1, 2] {
        let chat = runtime.new_chat();
        let mut app = App::open(&runtime, version).await;
        app.resume(chat).await;

        let asked = runtime.asks(chat, PERMISSION);
        let request = app.message().await;
        app.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": chosen("yes") }))
            .await;

        let params = &request["params"];
        assert_eq!(params["sessionId"], chat.to_string());
        let title = if version == 1 {
            &params["toolCall"]["title"]
        } else {
            &params["title"]
        };
        assert_eq!(title, "Run the tests?");
        assert!(params.to_string().contains("cargo test"));
        let result = RawJson::of(&chosen("yes")).unwrap();
        assert_eq!(
            runtime.command().await,
            Command::AnswerAgent {
                chat,
                request: asked,
                result
            }
        );
    }
}

#[tokio::test]
async fn an_agents_own_permission_request_is_not_shown() {
    let runtime = Runtime::start();
    for version in [1, 2] {
        let chat = runtime.new_chat();
        let mut app = App::open(&runtime, version).await;
        app.resume(chat).await;

        runtime.agent_says(chat, PERMISSION);
        runtime.says(chat, "m1", "next");

        assert_eq!(app.update().await["content"]["text"], "next");
    }
}

#[tokio::test]
async fn a_request_of_runtime_that_it_takes_back_is_closed() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    runtime.asks(chat, PERMISSION);
    let request = app.message().await;
    let cancel = r#"{"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":7}}"#;

    runtime.asks(chat, cancel);

    let cancelled = app.message().await;
    assert_eq!(cancelled["method"], "$/cancel_request");
    assert_eq!(cancelled["params"]["requestId"], request["id"]);
}

#[tokio::test]
async fn a_request_answered_elsewhere_is_taken_back() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.asks(chat, PERMISSION);
    let request = app.message().await;
    let answer = json!({ "jsonrpc": "2.0", "id": 7, "result": chosen("no") });
    runtime.client_says(chat, &answer.to_string());

    let cancelled = app.message().await;
    assert_eq!(cancelled["method"], "$/cancel_request");
    assert_eq!(cancelled["params"]["requestId"], request["id"]);
}

#[tokio::test]
async fn only_an_unanswered_request_is_shown_when_a_chat_is_opened() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    runtime.asks(chat, PERMISSION);
    let answer = json!({ "jsonrpc": "2.0", "id": 7, "result": chosen("no") });
    runtime.client_says(chat, &answer.to_string());
    let open = PERMISSION
        .replace("Run the tests?", "Push?")
        .replace(r#""id":7"#, r#""id":8"#);
    runtime.asks(chat, &open);
    let mut app = App::open(&runtime, 2).await;

    app.resume(chat).await;

    assert_eq!(app.message().await["params"]["title"], "Push?");
}

#[tokio::test]
async fn cancelling_stops_the_turn_and_takes_back_a_waiting_prompt() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let running = runtime.queue(chat, "work");
    runtime.accept(chat, running, "u1");
    runtime.says(chat, "m1", "working");
    app.update().await;
    let id = app.prompt(chat, "wait").await;
    let (prompt, _) = runtime.prompt().await;

    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;

    assert_eq!(
        runtime.command().await,
        Command::WithdrawPrompt { chat, prompt }
    );
    assert_eq!(
        runtime.command().await,
        Command::StopTurn {
            chat,
            prompt: running
        }
    );
    runtime.log(
        chat,
        PromptWithdrawn {
            prompt,
            by: WithdrawnBy::Person,
        },
    );
    assert_eq!(app.answer(id).await["error"]["code"], -32800);
}

#[tokio::test]
async fn cancelling_a_version_1_prompt_that_waits_leaves_the_turn_of_another_app() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "wait").await;
    let (prompt, _) = runtime.prompt().await;

    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;
    assert_eq!(
        runtime.command().await,
        Command::WithdrawPrompt { chat, prompt }
    );
    runtime.log(
        chat,
        PromptWithdrawn {
            prompt,
            by: WithdrawnBy::Person,
        },
    );

    assert_eq!(app.answer(id).await["result"]["stopReason"], "cancelled");
    runtime.no_more_commands();
}

#[tokio::test]
async fn cancelling_stops_a_turn_that_the_agent_started_by_itself() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let started = runtime.log(chat, TurnStarted {});
    runtime.says(chat, "m1", "The build is done.");
    app.update().await;

    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;

    assert_eq!(
        runtime.command().await,
        Command::StopOwnTurn { chat, started }
    );
}

#[tokio::test]
async fn a_prompt_accepted_while_it_was_being_cancelled_is_stopped() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    app.prompt(chat, "wait").await;
    let (prompt, _) = runtime.prompt().await;

    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;
    assert_eq!(
        runtime.command().await,
        Command::WithdrawPrompt { chat, prompt }
    );
    runtime.accept(chat, prompt, "u1");

    assert_eq!(runtime.command().await, Command::StopTurn { chat, prompt });
}

#[tokio::test]
async fn closing_a_session_or_the_app_leaves_the_turn_running() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "carry on").await;
    let (prompt, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "working");
    app.update().await;

    let close = app
        .request("session/close", json!({ "sessionId": chat }))
        .await;
    assert_eq!(app.answer(id).await["result"]["stopReason"], "cancelled");
    assert!(app.answer(close).await["error"].is_null());
    app.quit().await;

    runtime.no_more_commands();
}

#[tokio::test]
async fn a_prompt_sent_just_before_the_app_closes_still_arrives() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;

    app.prompt(chat, "last words").await;
    app.quit().await;

    runtime.prompt().await;
}

#[tokio::test]
async fn a_restart_of_the_server_loses_and_repeats_nothing() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    runtime.says(chat, "m1", "before");
    assert_eq!(app.update().await["content"]["text"], "before");

    runtime.stop().await;
    runtime.says(chat, "m1", "while away");
    let id = app.prompt(chat, "sent while away").await;
    runtime.restart();
    let (prompt, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "after");

    assert_eq!(app.update().await["content"]["text"], "while away");
    assert_eq!(app.answer(id).await["result"]["messageId"], "u1");
    assert_eq!(app.update().await["content"]["text"], "after");
}

#[tokio::test]
async fn deleting_a_chat_fails_the_prompts_that_wait() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "hello").await;
    runtime.prompt().await;

    runtime.delete(chat);

    assert_eq!(app.answer(id).await["error"]["code"], -32002);
}

#[tokio::test]
async fn chats_are_listed_with_their_folder_and_last_activity() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;

    let all = app.ask("session/list", json!({ "cwd": "/work" })).await;
    let elsewhere = app.ask("session/list", json!({ "cwd": "/other" })).await;

    let expected = json!([{
        "sessionId": chat,
        "cwd": "/work",
        "title": "A title",
        "updatedAt": "2025-12-28T00:00:00Z",
    }]);
    assert_eq!(all["sessions"], expected);
    assert_eq!(elsewhere["sessions"], json!([]));
}

#[tokio::test]
async fn subagents_keep_their_own_session() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let session = SessionId::new("harness-1");
    runtime.log(
        chat,
        SessionReady {
            session,
            origin: SessionOrigin::New,
            setup: RawJson::of(&json!({})).unwrap(),
        },
    );
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.update(
        chat,
        &json!({ "sessionUpdate": "subagent_update", "sessionId": "child-1" }),
    );
    let message = json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": "child-1",
            "update": { "sessionUpdate": "session_message", "messageId": "s1", "senderSessionId": "harness-1" },
        },
    });
    runtime.agent_says(chat, &message.to_string());

    let announced = app.message().await["params"].take();
    assert_eq!(announced["sessionId"], chat.to_string());
    assert_eq!(announced["update"]["sessionId"], "child-1");
    let sent = app.message().await["params"].take();
    assert_eq!(sent["sessionId"], "child-1");
    assert_eq!(sent["update"]["senderSessionId"], chat.to_string());
}

#[tokio::test]
async fn version_1_shows_a_tool_call_with_its_diff_and_terminal() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;

    let terminal = json!({ "type": "terminal", "terminalId": "t1" });
    let patch = json!({ "format": "git_patch", "text": "-old\n+new" });
    let change = json!({ "operation": "modify", "path": "/work/a.rs" });
    let diff = json!({ "type": "diff", "changes": [change], "patch": patch });
    for update in [
        json!({ "sessionUpdate": "terminal_update", "terminalId": "t1", "command": "ls" }),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c1", "name": "shell", "status": "paused", "content": [terminal] }),
        json!({ "sessionUpdate": "terminal_output_chunk", "terminalId": "t1", "data": "YS5ycwo=" }),
        json!({ "sessionUpdate": "terminal_update", "terminalId": "t1", "exitStatus": { "exitCode": 0 } }),
        json!({ "sessionUpdate": "tool_call_content_chunk", "toolCallId": "c1", "content": diff }),
        json!({ "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "cancelled", "title": null }),
    ] {
        runtime.update(chat, &update);
    }

    let started = app.update().await;
    assert_eq!(started["sessionUpdate"], "tool_call");
    assert_eq!(started["title"], "shell");
    assert_eq!(started["status"], "in_progress");
    let finished = app.update().await;
    assert_eq!(
        finished["content"][0]["content"]["text"],
        "```\n$ ls\na.rs\n```"
    );
    let changed = app.update().await;
    assert_eq!(changed["content"][0], finished["content"][0]);
    assert_eq!(
        changed["content"][1]["content"]["text"],
        "```diff\n-old\n+new\n```"
    );
    let ended = app.update().await;
    assert_eq!(ended["status"], "failed");
    assert!(ended.get("content").is_none(), "{ended}");
}

#[tokio::test]
async fn version_1_gets_only_complete_and_known_updates() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;

    let entries = json!([{ "content": "Look", "priority": "high", "status": "pending" }]);
    let plan = json!({ "type": "items", "planId": "p1", "entries": entries });
    let commands = json!([{ "type": "command", "name": "help", "description": "Help", "input": { "type": "text", "hint": "topic" } }]);
    for update in [
        json!({ "sessionUpdate": "state_update", "state": "running" }),
        json!({ "sessionUpdate": "usage_update", "used": 5 }),
        json!({ "sessionUpdate": "usage_update", "size": 100, "cost": null }),
        json!({ "sessionUpdate": "agent_message", "messageId": "m1", "content": [{ "type": "text", "text": "whole" }] }),
        json!({ "sessionUpdate": "agent_message", "messageId": "m1", "content": [{ "type": "text", "text": "whole" }] }),
        json!({ "sessionUpdate": "notice", "severity": "info", "title": "Not supported by this app" }),
        json!({ "sessionUpdate": "plan_update", "plan": plan }),
        json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands }),
        json!({ "sessionUpdate": "session_info_update", "title": "A title" }),
    ] {
        runtime.update(chat, &update);
    }

    let usage = app.update().await;
    assert_eq!((&usage["used"], &usage["size"]), (&json!(5), &json!(100)));
    assert_eq!(
        app.update().await,
        chunk("agent_message_chunk", "m1", "whole")
    );
    assert_eq!(app.update().await["sessionUpdate"], "plan_update");
    assert_eq!(app.update().await["availableCommands"][0]["name"], "help");
    assert_eq!(app.update().await["title"], "A title");
}

#[tokio::test]
async fn questions_go_only_to_an_app_that_can_answer_them() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    let schema = json!({ "type": "object", "properties": {} });
    let params = json!({ "sessionId": "harness-1", "mode": "form", "message": "Which?", "requestedSchema": schema });
    let question =
        json!({ "jsonrpc": "2.0", "id": "q", "method": "elicitation/create", "params": params });
    let asked = runtime.agent_says(chat, &question.to_string());
    let request = app.message().await;
    let result = json!({ "action": "decline" });
    app.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": result }))
        .await;

    assert_eq!(request["params"]["message"], "Which?");
    let result = RawJson::of(&result).unwrap();
    assert_eq!(
        runtime.command().await,
        Command::AnswerAgent {
            chat,
            request: asked,
            result
        }
    );
}

#[tokio::test]
async fn entries_that_replace_lost_ones_are_shown_and_lost_requests_taken_back() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    runtime.says(chat, "m1", "kept");
    app.update().await;
    let id = app.prompt(chat, "hello").await;
    let (prompt, _) = runtime.prompt().await;
    runtime.asks(chat, PERMISSION);
    let request = app.message().await;

    runtime.rewind(chat, Position(2));

    let cancelled = app.message().await;
    assert_eq!(cancelled["params"]["requestId"], request["id"]);
    assert_eq!(app.update().await["state"], "idle");
    assert_eq!(runtime.prompt().await.0, prompt);
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "replaced");
    assert_eq!(app.answer(id).await["result"]["messageId"], "u1");
    assert_eq!(app.update().await["content"]["text"], "replaced");
}

#[tokio::test]
async fn an_agents_options_and_commands_reach_the_app_and_can_be_changed() {
    let mut runtime = Runtime::start();
    for (version, id_name) in [(1, "id"), (2, "configId")] {
        let chat = runtime.new_chat();
        let mut app = App::open(&runtime, version).await;
        app.resume(chat).await;

        let choices =
            json!([{ "value": "small", "name": "Small" }, { "value": "big", "name": "Big" }]);
        let setup = json!({
            "sessionId": "harness-1",
            "configOptions": [{ "configId": "model", "name": "Model", "type": "select", "currentValue": "small", "options": choices }],
            "availableCommands": [{ "type": "command", "name": "help", "description": "Help" }],
        });
        let ready = SessionReady {
            session: SessionId::new("harness-1"),
            origin: SessionOrigin::New,
            setup: RawJson::of(&setup).unwrap(),
        };
        runtime.log(chat, ready);
        let options = app.update().await;
        let commands = app.update().await;
        let change =
            json!({ "sessionId": chat, "configId": "model", "type": "id", "value": "big" });
        let changed = app.ask("session/set_config_option", change).await;

        assert_eq!(options["configOptions"][0][id_name], "model");
        assert_eq!(options["configOptions"][0]["currentValue"], "small");
        assert_eq!(commands["availableCommands"][0]["name"], "help");
        assert_eq!(changed["configOptions"][0][id_name], "model");
        assert_eq!(changed["configOptions"][0]["currentValue"], "big");
        let value = RawJson::of(&"big").unwrap();
        let option = "model".to_owned();
        assert_eq!(
            runtime.command().await,
            Command::SetOption {
                chat,
                option,
                value
            }
        );
    }
}

#[tokio::test]
async fn opening_a_chat_gives_the_options_its_agent_has_now() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let option = json!({ "configId": "model", "name": "Model", "type": "select", "currentValue": "big", "options": [] });
    runtime.update(
        chat,
        &json!({ "sessionUpdate": "config_option_update", "configOptions": [option] }),
    );
    for (version, id_name) in [(1, "id"), (2, "configId")] {
        let mut app = App::open(&runtime, version).await;
        let id = app
            .request(
                "session/resume",
                json!({ "sessionId": chat, "cwd": "/work" }),
            )
            .await;
        if version == 2 {
            app.update().await;
        }

        let options = app.answer(id).await["result"]["configOptions"].take();
        assert_eq!(options[0][id_name], "model");
        assert_eq!(options[0]["currentValue"], "big");
    }
}

#[tokio::test]
async fn an_answer_names_the_request_that_replaced_a_lost_one_at_the_same_place() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let lost = runtime.asks(chat, PERMISSION);
    let first = app.message().await;

    runtime.rewind(chat, Position::FIRST);
    let replacement = runtime.asks(chat, PERMISSION);
    assert_eq!(app.message().await["method"], "$/cancel_request");
    assert_eq!(app.update().await["sessionUpdate"], "state_update");
    let second = app.message().await;
    for (request, option) in [(first, "no"), (second, "yes")] {
        app.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": chosen(option) }))
            .await;
    }

    assert_eq!(lost.position, replacement.position);
    let result = RawJson::of(&chosen("yes")).unwrap();
    assert_eq!(
        runtime.command().await,
        Command::AnswerAgent {
            chat,
            request: replacement,
            result
        }
    );
}

#[tokio::test]
async fn a_replay_finishes_when_its_entries_are_replaced_by_fewer() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    for text in ["one", "two", "three"] {
        runtime.says(chat, "m1", text);
    }
    runtime.cut_next_history(2);
    let mut app = App::open(&runtime, 2).await;
    let id = app
        .request(
            "session/resume",
            json!({ "sessionId": chat, "cwd": "/work", "replayFrom": { "type": "start" } }),
        )
        .await;
    assert_eq!(app.update().await["content"]["text"], "one");

    runtime.rewind(chat, Position(2));
    runtime.says(chat, "m1", "new");

    assert_eq!(app.update().await["content"]["text"], "new");
    assert_eq!(app.update().await["sessionUpdate"], "replay_complete");
    assert_eq!(app.update().await["sessionUpdate"], "state_update");
    assert!(app.answer(id).await["error"].is_null());
}

#[tokio::test]
async fn opening_a_chat_again_at_once_outlives_the_failure_of_the_first_try() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    runtime.says(chat, "m1", "old");
    runtime.refuse_next(|command| matches!(command, Command::Follow { .. }));
    let mut app = App::open(&runtime, 1).await;
    let params = json!({ "sessionId": chat, "cwd": "/work" });
    let open =
        |id| json!({ "jsonrpc": "2.0", "id": id, "method": "session/load", "params": params });

    app.send_line(&format!("{}\n{}", open("first"), open("second")))
        .await;

    let first = app.message().await;
    assert_eq!(first["id"], "first");
    assert!(first["error"].is_object());
    assert_eq!(app.update().await["content"]["text"], "old");
    assert_eq!(app.message().await["id"], "second");
    runtime.says(chat, "m1", "new");
    assert_eq!(app.update().await["content"]["text"], "new");
}

#[tokio::test]
async fn only_lost_prompts_are_sent_again_and_in_their_order() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let mut prompts: Vec<PromptId> = Vec::new();
    for text in ["kept", "a", "b", "c", "d"] {
        app.prompt(chat, text).await;
        let (prompt, content) = runtime.prompt().await;
        runtime.log(chat, PromptQueued { prompt, content });
        prompts.push(prompt);
    }

    runtime.rewind(chat, Position(2));

    for lost in &prompts[1..] {
        assert_eq!(runtime.prompt().await.0, *lost);
    }
    app.ask("session/list", json!({})).await;
    runtime.no_more_commands();
}

#[tokio::test]
async fn cancelling_right_after_a_rewind_still_stops_the_turn() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let prompt = runtime.queue(chat, "work");
    runtime.accept(chat, prompt, "u1");
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.rewind(chat, Position(3));
    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;

    assert_eq!(runtime.command().await, Command::StopTurn { chat, prompt });
}

#[tokio::test]
async fn version_1_shows_a_whole_message_that_replaces_a_lost_one() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let whole = |text: &str| {
        let content = json!([{ "type": "text", "text": text }]);
        json!({ "sessionUpdate": "agent_message", "messageId": "m1", "content": content })
    };
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    runtime.update(chat, &whole("lost"));
    assert_eq!(app.update().await["content"]["text"], "lost");

    runtime.rewind(chat, Position::FIRST);
    runtime.update(chat, &whole("new"));

    assert_eq!(app.update().await["content"]["text"], "new");
}

#[tokio::test]
async fn a_prompt_for_a_chat_that_failed_before_survives_a_restart_of_the_server() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    fail_to_start(&runtime, chat);
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.stop().await;
    let id = app.prompt(chat, "try again").await;
    runtime.restart();
    let (prompt, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "u1");

    assert_eq!(app.answer(id).await["result"]["messageId"], "u1");
}

#[tokio::test]
async fn a_request_id_that_no_number_type_holds_comes_back_as_it_was() {
    let runtime = Runtime::start();
    let mut app = App::start(runtime.folder());

    app.send_line(r#"{"jsonrpc":"2.0","id":1e400,"method":"session/list"}"#)
        .await;

    let line = app.raw_line().await;
    assert!(line.contains(r#""id":1e400"#), "{line}");
    assert!(line.contains(r#""error""#), "{line}");
}

#[tokio::test]
async fn an_idempotency_key_that_acp_does_not_allow_is_refused() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    for key in [json!(5), json!(""), json!("k".repeat(256))] {
        let prompt = json!([{ "type": "text", "text": "hello" }]);
        let params = json!({ "sessionId": chat, "prompt": prompt, "idempotencyKey": key });
        let id = app.request("session/prompt", params).await;
        assert_eq!(app.answer(id).await["error"]["code"], -32602);
    }

    runtime.no_more_commands();
}

#[tokio::test]
async fn open_requests_are_shown_in_the_order_they_were_made() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    for (id, title) in [("9", "First?"), ("10", "Second?")] {
        let request = PERMISSION
            .replace("Run the tests?", title)
            .replace(r#""id":7"#, &format!(r#""id":{id}"#));
        runtime.asks(chat, &request);
    }
    let mut app = App::open(&runtime, 2).await;

    app.resume(chat).await;

    assert_eq!(app.message().await["params"]["title"], "First?");
    assert_eq!(app.message().await["params"]["title"], "Second?");
}

#[tokio::test]
async fn a_version_2_prompt_that_was_accepted_and_then_lost_is_sent_again() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "hello").await;
    let (prompt, content) = runtime.prompt().await;
    runtime.log(chat, PromptQueued { prompt, content });
    runtime.accept(chat, prompt, "u1");
    app.answer(id).await;

    runtime.rewind(chat, Position::FIRST);

    assert_eq!(app.update().await["state"], "idle");
    let (repeated, content) = runtime.prompt().await;
    assert_eq!(repeated, prompt);

    runtime.log(chat, PromptQueued { prompt, content });
    fail_to_start(&runtime, chat);
    let failed = app.update().await;
    assert_eq!(failed["stopReason"], "error");
    assert_eq!(failed["error"]["message"], "claude is not installed");
}

#[tokio::test]
async fn an_agent_that_crashes_before_it_continues_a_turn_does_not_fail_the_prompt() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "hello").await;
    let (prompt, content) = runtime.prompt().await;
    runtime.log(chat, PromptQueued { prompt, content });
    runtime.accept(chat, prompt, "u1");
    end_agent(
        &runtime,
        chat,
        ExitCause::Interrupted,
        "The machine stopped",
    );

    start_agent(&runtime, chat);
    let ready = SessionReady {
        session: SessionId::new("harness-1"),
        origin: SessionOrigin::Resumed,
        setup: RawJson::of(&json!({})).unwrap(),
    };
    runtime.log(chat, ready);
    end_agent(&runtime, chat, ExitCause::Crashed, "The agent crashed");
    runtime.accept(chat, prompt, "u1");
    runtime.end_turn(chat, TurnOutcome::Finished);

    let mut message = app.message().await;
    while message["id"] != id {
        message = app.message().await;
    }
    assert_eq!(message["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn a_prompt_that_was_taken_back_can_be_sent_again_with_the_same_key() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let params = json!({
        "sessionId": chat,
        "prompt": [{ "type": "text", "text": "hello" }],
        "idempotencyKey": "key-1",
    });
    let first = app.request("session/prompt", params.clone()).await;
    let (withdrawn, content) = runtime.prompt().await;
    let prompt = withdrawn;
    runtime.log(chat, PromptQueued { prompt, content });
    runtime.log(
        chat,
        PromptWithdrawn {
            prompt,
            by: WithdrawnBy::Person,
        },
    );
    assert_eq!(app.answer(first).await["error"]["code"], -32800);

    let second = app.request("session/prompt", params).await;
    let (prompt, _) = runtime.prompt().await;
    runtime.accept(chat, prompt, "u1");

    assert_ne!(prompt, withdrawn);
    assert_eq!(app.answer(second).await["result"]["messageId"], "u1");
}

#[tokio::test]
async fn the_program_ends_when_the_server_comes_back_as_another_version() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "hello").await;
    runtime.prompt().await;

    runtime.stop().await;
    runtime.become_newer_version();
    runtime.restart();

    let message = app.answer(id).await["error"]["message"].take();
    assert!(
        message.as_str().unwrap().contains("different versions"),
        "{message}"
    );
    assert!(!app.ended().await.success());
}

#[tokio::test]
async fn a_request_is_shown_again_when_its_answer_did_not_reach_the_agent() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let asked = runtime.asks(chat, PERMISSION);
    runtime.refuse_next(|command| matches!(command, Command::AnswerAgent { .. }));

    for _ in 0..2 {
        let request = app.message().await;
        assert_eq!(request["params"]["title"], "Run the tests?");
        app.send(json!({ "jsonrpc": "2.0", "id": request["id"], "result": chosen("yes") }))
            .await;
    }

    let result = RawJson::of(&chosen("yes")).unwrap();
    assert_eq!(
        runtime.command().await,
        Command::AnswerAgent {
            chat,
            request: asked,
            result
        }
    );
}

#[tokio::test]
async fn a_prompt_reported_as_failed_is_taken_back() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    runtime.refuse_next(|command| matches!(command, Command::SendPrompt { .. }));

    let id = app.prompt(chat, "hello").await;

    assert_eq!(app.answer(id).await["error"]["message"], "Not now.");
    let command = runtime.command().await;
    assert!(matches!(command, Command::WithdrawPrompt { .. }));
}

#[tokio::test]
async fn while_a_chat_is_read_again_a_cancel_names_the_turn_the_app_saw() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let prompt = runtime.queue(chat, "work");
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "lost");
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.cut_next_history(1);
    runtime.rewind(chat, Position(3));
    app.notify("session/cancel", json!({ "sessionId": chat }))
        .await;

    assert_eq!(runtime.command().await, Command::StopTurn { chat, prompt });
}

#[tokio::test]
async fn a_prompt_sent_while_a_chat_is_read_again_survives_the_end_of_the_app() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    runtime.says(chat, "m1", "kept");
    runtime.says(chat, "m1", "lost");
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    runtime.cut_next_history(1);
    runtime.rewind(chat, Position(2));
    app.prompt(chat, "last words").await;
    app.quit().await;

    runtime.prompt().await;
}

#[tokio::test]
async fn a_prompt_is_taken_back_when_its_chat_cannot_be_opened_again() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    let waiting = app.prompt(chat, "hello").await;
    let (prompt, _) = runtime.prompt().await;

    runtime.refuse_next(|command| matches!(command, Command::Follow { .. }));
    let params = json!({ "sessionId": chat, "cwd": "/work" });
    let opening = app.request("session/resume", params).await;

    assert!(app.answer(opening).await["error"].is_object());
    assert!(app.answer(waiting).await["error"].is_object());
    assert_eq!(
        runtime.command().await,
        Command::WithdrawPrompt { chat, prompt }
    );
}

fn pause(runtime: &Runtime, chat: ChatId, detail: &str) {
    let detail = detail.to_owned();
    runtime.log(
        chat,
        ChatPaused {
            until: None,
            detail,
            clone_failed: false,
        },
    );
}

#[tokio::test]
async fn a_pause_is_explained_once_and_leaves_the_prompt_open() {
    let mut runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 1).await;
    app.resume(chat).await;
    let id = app.prompt(chat, "hello").await;
    let (prompt, content) = runtime.prompt().await;
    runtime.log(chat, PromptQueued { prompt, content });

    pause(&runtime, chat, "No account has usage left.");
    pause(&runtime, chat, "No account has usage left.");
    let explained = app.update().await;
    start_agent(&runtime, chat);
    runtime.accept(chat, prompt, "u1");
    runtime.says(chat, "m1", "hi");
    let next = app.update().await;
    runtime.end_turn(chat, TurnOutcome::Finished);

    assert_eq!(explained["sessionUpdate"], "agent_message_chunk");
    assert_eq!(explained["content"]["text"], "No account has usage left.");
    assert_eq!(next["content"]["text"], "hi");
    assert_eq!(app.answer(id).await["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn each_new_pause_is_explained() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    for _ in 0..2 {
        pause(&runtime, chat, "atlas is offline.");
        let notice = app.update().await;
        assert_eq!(notice["sessionUpdate"], "notice");
        assert_eq!(notice["description"], "atlas is offline.");
        start_agent(&runtime, chat);
    }
}

#[tokio::test]
async fn an_app_that_opens_a_chat_hears_only_of_a_pause_that_still_lasts() {
    let runtime = Runtime::start();
    for (is_over, expected) in [(false, "notice"), (true, "agent_message_chunk")] {
        let chat = runtime.new_chat();
        pause(&runtime, chat, "atlas is offline.");
        if is_over {
            start_agent(&runtime, chat);
        }
        let mut app = App::open(&runtime, 2).await;

        app.resume(chat).await;
        runtime.says(chat, "m1", "hi");

        assert_eq!(app.update().await["sessionUpdate"], expected);
    }
}

#[tokio::test]
async fn a_pause_is_not_explained_again_when_later_entries_are_replaced() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;
    pause(&runtime, chat, "atlas is offline.");
    assert_eq!(app.update().await["sessionUpdate"], "notice");

    runtime.rewind(chat, Position(2));
    assert_eq!(app.update().await["sessionUpdate"], "state_update");
    runtime.says(chat, "m1", "hi");

    assert_eq!(app.update().await["content"]["text"], "hi");
}

#[tokio::test]
async fn a_prompt_the_agent_refused_ends_with_an_error() {
    let mut runtime = Runtime::start();
    for version in [1, 2] {
        let chat = runtime.new_chat();
        let mut app = App::open(&runtime, version).await;
        app.resume(chat).await;
        let id = app.prompt(chat, "hello").await;
        let (prompt, content) = runtime.prompt().await;
        runtime.log(chat, PromptQueued { prompt, content });

        let by = WithdrawnBy::Agent;
        runtime.log(chat, PromptWithdrawn { prompt, by });

        let error = app.answer(id).await["error"].take();
        assert_eq!(error["code"], -32603);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("agent refused"), "{message}");
    }
}

#[tokio::test]
async fn a_move_and_new_limits_show_nothing() {
    let runtime = Runtime::start();
    let chat = runtime.new_chat();
    let mut app = App::open(&runtime, 2).await;
    app.resume(chat).await;

    let moved = ChatMoved {
        machine: MachineId::new("orion"),
        folder: "/work".to_owned(),
        missing_files: Vec::new(),
    };
    runtime.log(chat, moved);
    let limits = Default::default();
    runtime.log(chat, LimitsChanged { limits });
    runtime.says(chat, "m1", "hi");

    assert_eq!(app.update().await["content"]["text"], "hi");
}

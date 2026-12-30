#![allow(clippy::unwrap_used)]

mod common;

use std::collections::HashSet;

use common::{
    Runtime,
    app::{app_server, app_tool},
};
use runtime_protocol::{
    app::Kind,
    id::{AppId, McpServerId, Tag},
    mcp::{FromMcp, Outcome, PersonAnswer, ServerState, ServerStatus, ToMcp},
    settings::Rule,
};
use serde_json::json;

/// The app Swarm with one tool, and a chat that may use it as `rule` says.
async fn runtime_with(tool: &str, rule: Rule) -> (Runtime, tempfile::TempDir) {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
    runtime.app.tools = vec![app_tool(tool, "own")];
    runtime.rules.insert(tool.to_owned(), rule);
    runtime
        .send(ToMcp::Servers(vec![app_server("swarm", "Swarm")]))
        .await;
    runtime.open_chat().await;
    app_status(&mut runtime, |state| *state == ServerState::Ready).await;
    (runtime, folder)
}

async fn app_status(runtime: &mut Runtime, pick: impl Fn(&ServerState) -> bool) -> ServerStatus {
    let id = McpServerId::of_app(&AppId::new("swarm"));
    runtime
        .wait_for(|message| match message {
            FromMcp::ServerChanged(status) if status.server == id && pick(&status.state) => {
                Some(status.clone())
            }
            _ => None,
        })
        .await
}

#[tokio::test]
async fn an_app_offers_its_tools_with_what_they_do() {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
    runtime.app.tools = vec![app_tool("start_agent", "start")];
    runtime.rules.insert("start_agent".to_owned(), Rule::Allow);
    runtime
        .send(ToMcp::Servers(vec![app_server("swarm", "Swarm")]))
        .await;
    runtime.open_chat().await;

    let status = app_status(&mut runtime, |state| *state == ServerState::Ready).await;

    let app = status.app.unwrap();
    assert_eq!((app.app.as_str(), app.name.as_str()), ("swarm", "Swarm"));
    assert_eq!(status.tools[0].kind, Some(Kind::Start));
    assert_eq!(runtime.list_tools().await, ["swarm_start_agent"]);
    let (text, is_error) = runtime.call("swarm_start_agent").await;
    assert_eq!((text.as_str(), is_error), ("start_agent ran", false));
}

#[tokio::test]
async fn a_tool_is_offered_only_to_the_chats_that_it_is_for() {
    for (tags, is_offered) in [
        (Some(vec!["workspaces", "pinned"]), true),
        (Some(vec!["pinned"]), false),
        (Some(vec![]), false),
        (None, true),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
        let mut tool = app_tool("show", "own");
        tool["_meta"]["mycelium/only_for"] = json!(["workspaces"]);
        runtime.app.tools = vec![tool];
        runtime.rules.insert("show".to_owned(), Rule::Allow);
        runtime.chat.tags = tags
            .clone()
            .map(|tags| tags.into_iter().map(Tag::new).collect());
        runtime
            .send(ToMcp::Servers(vec![app_server("swarm", "Swarm")]))
            .await;
        runtime.open_chat().await;
        app_status(&mut runtime, |state| *state == ServerState::Ready).await;

        let listed = runtime.list_tools().await;
        let call = runtime.begin_call("swarm_show").await;
        let response = runtime.response(call).await;

        if is_offered {
            assert_eq!(listed, ["swarm_show"], "{tags:?}");
            assert_eq!(response["result"]["content"][0]["text"], "show ran");
        } else {
            assert!(listed.is_empty(), "{tags:?}");
            assert_eq!(
                response["error"]["message"],
                "There is no tool named swarm_show"
            );
            assert!(runtime.app.calls.is_empty(), "{tags:?}");
            assert!(runtime.checked.is_empty(), "{tags:?}");
        }
    }
}

#[tokio::test]
async fn a_tool_whose_chats_cannot_be_read_is_offered_to_none() {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
    let mut unreadable = app_tool("show", "own");
    unreadable["_meta"]["mycelium/only_for"] = json!("workspaces");
    runtime.app.tools = vec![unreadable, app_tool("read", "read")];
    for tool in ["show", "read"] {
        runtime.rules.insert(tool.to_owned(), Rule::Allow);
    }

    runtime
        .send(ToMcp::Servers(vec![app_server("swarm", "Swarm")]))
        .await;
    runtime.open_chat().await;
    app_status(&mut runtime, |state| *state == ServerState::Ready).await;

    assert_eq!(runtime.list_tools().await, ["swarm_read"]);
}

#[tokio::test]
async fn tools_whose_names_would_clash_each_reach_their_own_app() {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
    runtime.app.tools = vec![app_tool("c", "read"), app_tool("b_c", "read")];
    for tool in ["c", "b_c"] {
        runtime.rules.insert(tool.to_owned(), Rule::Allow);
    }

    let servers = vec![app_server("a_b", "First"), app_server("a", "Second")];
    runtime.send(ToMcp::Servers(servers)).await;
    runtime.open_chat().await;

    let names = runtime.list_tools().await;
    let short = names.iter().find(|name| *name == "a_b_c").unwrap();
    let coded = names
        .iter()
        .find(|name| name.starts_with("a_b_c_"))
        .unwrap();
    assert_eq!(names.iter().collect::<HashSet<_>>().len(), 4);
    runtime.call(short).await;
    runtime.call(coded).await;

    assert_eq!(runtime.app.called, [AppId::new("a"), AppId::new("a_b")]);
    let tools: Vec<_> = runtime.app.calls.iter().map(|call| &call["name"]).collect();
    assert_eq!(tools, ["b_c", "c"]);
}

#[tokio::test]
async fn an_app_can_have_a_person_asked_before_one_call() {
    let (mut runtime, _folder) = runtime_with("asks", Rule::Allow).await;

    let call = runtime.begin_call("swarm_asks").await;
    let (question, asked) = runtime.asked_person().await;
    assert_eq!(asked.server_name, "Swarm");
    assert_eq!(runtime.app.approvals, [false]);
    runtime.answer_person(question, PersonAnswer::Allowed).await;

    assert_eq!(
        runtime.finish_call(call).await,
        ("asks ran".to_owned(), false)
    );
    assert_eq!(runtime.app.approvals, [false, true]);
    let [first, second] = [0, 1].map(|at| runtime.app.calls[at].clone());
    assert_eq!(first["arguments"], second["arguments"]);
    assert_ne!(
        first["_meta"]["mycelium/call"],
        second["_meta"]["mycelium/call"]
    );
    let recorded = runtime.all_calls().await;
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].asked);
    assert_eq!(recorded[0].outcome, Outcome::Succeeded);
}

#[tokio::test]
async fn a_person_who_rejects_what_an_app_asks_ends_the_call() {
    let (mut runtime, _folder) = runtime_with("asks", Rule::Allow).await;

    let call = runtime.begin_call("swarm_asks").await;
    let (question, _) = runtime.asked_person().await;
    runtime
        .answer_person(question, PersonAnswer::Rejected)
        .await;

    let (text, is_error) = runtime.finish_call(call).await;
    assert!(is_error && text.contains("rejected"), "{text}");
    assert_eq!(runtime.app.approvals, [false]);
    assert_eq!(runtime.all_calls().await[0].outcome, Outcome::Rejected);
}

#[tokio::test]
async fn a_tool_denied_while_the_person_decides_does_not_run_again() {
    let (mut runtime, _folder) = runtime_with("asks", Rule::Allow).await;

    let call = runtime.begin_call("swarm_asks").await;
    let (question, _) = runtime.asked_person().await;
    runtime.rules.insert("asks".to_owned(), Rule::Deny);
    runtime.answer_person(question, PersonAnswer::Allowed).await;

    let (text, _) = runtime.finish_call(call).await;
    assert!(text.contains("may not use"), "{text}");
    assert_eq!(runtime.app.approvals, [false]);
}

#[tokio::test]
async fn the_rule_and_the_app_each_ask_once_for_a_call() {
    let (mut runtime, _folder) = runtime_with("asks", Rule::Ask).await;
    let call = runtime.begin_call("swarm_asks").await;
    for app_asks in [false, true] {
        let (question, asked) = runtime.asked_person().await;
        assert_eq!(asked.app_asks, app_asks);
        runtime.answer_person(question, PersonAnswer::Allowed).await;
    }

    assert_eq!(runtime.finish_call(call).await.0, "asks ran");
    assert_eq!(runtime.app.approvals, [false, true]);

    let (mut runtime, _folder) = runtime_with("insists", Rule::Allow).await;
    let call = runtime.begin_call("swarm_insists").await;
    let (question, asked) = runtime.asked_person().await;
    assert!(asked.app_asks);
    runtime.answer_person(question, PersonAnswer::Allowed).await;
    assert_eq!(
        runtime.finish_call(call).await,
        ("ask first".to_owned(), true)
    );
    assert_eq!(runtime.app.approvals, [false, true]);
}

#[tokio::test]
async fn the_person_gets_the_note_and_the_agent_does_not() {
    let (mut runtime, _folder) = runtime_with("notes", Rule::Allow).await;

    let call = runtime.begin_call("swarm_notes").await;
    let response = runtime.response(call).await;

    assert_eq!(response["result"]["content"][0]["text"], "notes ran");
    assert!(response["result"].get("_meta").is_none(), "{response}");
    let connection = runtime.chat.connection;
    let note = runtime
        .wait_for(|message| match message {
            FromMcp::Noted {
                connection: to,
                app,
                text,
            } if *to == connection && app.as_str() == "swarm" => Some(text.clone()),
            _ => None,
        })
        .await;
    assert!(note.starts_with("Used 2 memories!"), "{note}");
    assert_eq!(note.chars().count(), 200);
}

#[tokio::test]
async fn a_result_with_unreadable_details_still_reaches_the_agent() {
    let (mut runtime, _folder) = runtime_with("odd", Rule::Allow).await;

    let answered = runtime.call("swarm_odd").await;

    assert_eq!(answered, ("odd ran".to_owned(), false));
    assert_eq!(runtime.all_calls().await[0].outcome, Outcome::Succeeded);
}

#[tokio::test]
async fn an_app_that_stopped_is_reached_again() {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), Vec::new()).await;
    runtime.app.tools = vec![app_tool("read", "read")];
    runtime.app.is_away = Some("Swarm does not run here".to_owned());
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime
        .send(ToMcp::Servers(vec![app_server("swarm", "Swarm")]))
        .await;
    runtime.open_chat().await;
    let is_away = |state: &ServerState| {
        *state == ServerState::Unreachable("Swarm does not run here".to_owned())
    };
    app_status(&mut runtime, is_away).await;
    runtime.app.is_away = None;
    app_status(&mut runtime, |state| *state == ServerState::Ready).await;
    runtime.call_until_it_works("swarm_read").await;

    for (channel, _) in std::mem::take(&mut runtime.app.open) {
        let reason = Some("Swarm stopped".to_owned());
        runtime.send(ToMcp::AppClosed { channel, reason }).await;
    }

    runtime.call_until_it_works("swarm_read").await;
}

#[tokio::test]
async fn an_app_that_is_removed_has_all_its_channels_closed() {
    let (mut runtime, _folder) = runtime_with("read", Rule::Allow).await;
    runtime.call("swarm_read").await;
    assert_eq!(runtime.app.open.len(), 2);

    runtime.send(ToMcp::Servers(Vec::new())).await;

    for _ in 0..2 {
        runtime
            .wait_for(|message| matches!(message, FromMcp::CloseApp { .. }).then_some(()))
            .await;
    }

    assert!(runtime.app.open.is_empty());
    assert!(runtime.list_tools().await.is_empty());
}

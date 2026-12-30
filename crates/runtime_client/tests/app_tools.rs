#![allow(clippy::unwrap_used)]

use std::{collections::BTreeSet, sync::Arc};

use runtime_client::app::{
    BoxFuture, Caller, Runtime, Tool, ToolError, ToolOutput, Tools,
    testing::{PretendRuntime, pretend},
};
use runtime_protocol::{
    app::{Event, Kind, OpenedBy},
    command::FromServer,
    id::{AppId, ChatId, GroupId, MachineId},
    raw::RawJson,
    settings::Role,
};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

const PICTURE: &[u8] = b"a picture";

/// Offers one tool that does what its argument `do` says.
struct Example;

impl Tools for Example {
    fn list(&self) -> Vec<Tool> {
        vec![Tool {
            name: "start_agent".to_owned(),
            title: "Start an agent".to_owned(),
            description: "Starts an agent.".to_owned(),
            kind: Kind::Start,
            arguments: RawJson::of(&json!({ "type": "object" })).unwrap(),
            only_for: BTreeSet::new(),
        }]
    }

    fn call(
        &self,
        caller: Caller,
        tool: String,
        arguments: RawJson,
    ) -> BoxFuture<'_, Result<ToolOutput, ToolError>> {
        Box::pin(async move {
            let arguments: serde_json::Value = arguments.read().unwrap();
            match arguments["do"].as_str() {
                Some("fail") => Err(ToolError::Failed("There is no such agent".to_owned())),
                Some("ask") if !caller.approved => Err(ToolError::AskFirst),
                Some("say too much") => Ok(ToolOutput {
                    text: "m".repeat(1 << 20),
                    image: None,
                    note: None,
                }),
                _ => Ok(ToolOutput {
                    text: format!("{tool} for {} in {:?}", caller.chat, caller.group),
                    image: Some(PICTURE.to_vec()),
                    note: Some("Started Release captain".to_owned()),
                }),
            }
        })
    }
}

fn caller() -> Caller {
    Caller {
        chat: ChatId::generate(),
        group: Some(GroupId::generate()),
        agent: "Release captain".to_owned(),
        approved: false,
    }
}

async fn serve(server: Runtime, mut messages: UnboundedReceiver<FromServer>) {
    let tools: Arc<dyn Tools> = Arc::new(Example);
    while let Some(message) = messages.recv().await {
        if let FromServer::App(Event::ChannelOpened {
            channel,
            by: OpenedBy::Mcp,
        }) = message
        {
            let (server, tools) = (server.clone(), tools.clone());
            tokio::spawn(async move { server.serve_tools(channel, tools).await });
        }
    }
}

fn start() -> (PretendRuntime, AppId, MachineId) {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let app = AppId::new("swarm");
    let (server, messages) = runtime.start_server(&app, &atlas);
    tokio::spawn(serve(server, messages));
    (runtime, app, atlas)
}

#[tokio::test]
async fn a_tool_learns_which_chat_and_group_called_it() {
    let (runtime, app, atlas) = start();
    for group in [Some(GroupId::generate()), None] {
        let caller = Caller { group, ..caller() };
        let expected = format!("start_agent for {} in {group:?}", caller.chat);

        let output = runtime
            .call_tool(&app, &atlas, caller, "start_agent", json!({ "n": 1.5 }))
            .await
            .unwrap();

        assert_eq!(output.text, expected);
        assert_eq!(output.image.as_deref(), Some(PICTURE));
        assert_eq!(output.note.as_deref(), Some("Started Release captain"));
    }
}

#[tokio::test]
async fn an_agent_reads_why_a_tool_failed() {
    let (runtime, app, atlas) = start();

    let failed = runtime
        .call_tool(
            &app,
            &atlas,
            caller(),
            "start_agent",
            json!({ "do": "fail" }),
        )
        .await;

    let expected = ToolError::Failed("There is no such agent".to_owned());
    assert_eq!(failed, Err(expected));
}

#[tokio::test]
async fn a_tool_can_ask_for_one_call_and_then_run() {
    let (runtime, app, atlas) = start();
    let caller = caller();
    let ask = json!({ "do": "ask" });

    let first = runtime
        .call_tool(&app, &atlas, caller.clone(), "start_agent", ask.clone())
        .await;
    assert_eq!(first, Err(ToolError::AskFirst));

    let approved = Caller {
        approved: true,
        ..caller
    };
    let second = runtime
        .call_tool(&app, &atlas, approved, "start_agent", ask)
        .await;
    assert!(second.is_ok());
}

#[tokio::test]
async fn a_tool_that_is_not_listed_is_not_called() {
    let (runtime, app, atlas) = start();

    let refused = runtime
        .call_tool(&app, &atlas, caller(), "delete_agent", json!({}))
        .await;

    let expected = ToolError::Failed("There is no tool delete_agent here".to_owned());
    assert_eq!(refused, Err(expected));
}

#[tokio::test]
#[should_panic(expected = "only on a control plane node")]
async fn a_test_cannot_call_a_tool_on_a_worker() {
    let (runtime, app, _atlas) = start();
    let willow = runtime.add_machine("willow", Role::Worker);
    let (server, messages) = runtime.start_server(&app, &willow);
    tokio::spawn(serve(server, messages));

    let _ = runtime
        .call_tool(&app, &willow, caller(), "start_agent", json!({}))
        .await;
}

#[tokio::test]
async fn an_agent_is_told_that_an_answer_is_too_large() {
    let (runtime, app, atlas) = start();
    let too_much = json!({ "do": "say too much" });

    let Err(ToolError::Failed(reason)) = runtime
        .call_tool(&app, &atlas, caller(), "start_agent", too_much)
        .await
    else {
        panic!("the answer arrived");
    };

    assert!(reason.contains("1 MiB"), "{reason}");
}

#![allow(clippy::unwrap_used)]

mod common;

use axum::http::StatusCode;
use common::{
    NETWORK, Runtime, check_signature, http_server, http_settings, server_id, signing_key,
    web::{WebServer, tool},
};
use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, Timestamp},
    mcp::{
        CallFilter, CallPages, FromMcp, GroupFilter, Outcome, PersonAnswer, Reply, Request, Secret,
        ServerState, Signing, ToMcp,
    },
    settings::Rule,
};
use serde_json::json;
use tokio::net::TcpListener;

/// One server with one tool, and a chat that may use it as `rule` says.
async fn runtime_with(name: &str, rule: Rule) -> (Runtime, WebServer, tempfile::TempDir) {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool(name)]).await;
    let servers = vec![http_server("docs", &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert(name.to_owned(), rule);
    runtime.open_chat().await;
    runtime.ready("docs").await;
    (runtime, web, folder)
}

#[tokio::test]
async fn bad_definitions_and_unreachable_servers_do_not_remove_other_tools() {
    let folder = tempfile::tempdir().unwrap();
    let docs = WebServer::start(vec![
        tool("read"),
        json!({ "name": "broken", "inputSchema": 7 }),
        tool("secret"),
    ])
    .await;
    let notes = WebServer::start(vec![tool("read")]).await;
    let gone = WebServer::start(vec![tool("read")]).await;
    gone.stop();
    let servers = vec![
        http_server("docs", &docs.mcp_address()),
        http_server("gone", &format!("{}/made-up-key/mcp", gone.address)),
        http_server("notes", &notes.mcp_address()),
        http_server(" ", &notes.mcp_address()),
    ];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.rules.insert("broken".to_owned(), Rule::Allow);
    runtime.open_chat().await;

    assert_eq!(runtime.list_tools().await, ["docs__read", "notes__read"]);
    assert_eq!(runtime.ready("docs").await.skipped.len(), 1);
    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    let status = runtime.status("gone", is_unreachable).await;
    assert_eq!(status.shown_address.as_ref(), Some(&gone.address));
    let sign_in = Request::StartSignIn {
        server: server_id("gone"),
        return_address: "http://127.0.0.1:4100/signed-in".to_owned(),
        more_permissions: Vec::new(),
        sign_in_for: None,
    };
    let refused = runtime.request(sign_in).await.unwrap_err();
    for text in [format!("{status:?}"), refused] {
        assert!(!text.contains("made-up-key"), "{text}");
    }

    let is_invalid = |state: &ServerState| matches!(state, ServerState::Invalid(_));
    runtime.status(" ", is_invalid).await;
}

#[tokio::test]
async fn people_see_an_address_without_anything_that_can_be_a_key() {
    let folder = tempfile::tempdir().unwrap();
    let gone = WebServer::start(Vec::new()).await;
    gone.stop();
    let with_login = gone
        .address
        .replace("://", "://made-up-user:made-up-password@");
    let cases = [
        ("", ""),
        ("/mcp", "/mcp"),
        ("/api/v4/mcp", "/api/v4/mcp"),
        ("/abcdefghijkl/mcp", "/abcdefghijkl/mcp"),
        ("/abcdefghijklm/mcp", ""),
        ("/made-up-key/mcp", ""),
        ("/api/mcp/made-up-key", ""),
        ("/mcp/%6Dadeup", ""),
        ("/mcp?key=made-up-key", "/mcp?key=••••"),
        (
            "/mcp?team=made-up-team&key=made-up-key",
            "/mcp?team=••••&key=••••",
        ),
        ("/made-up-key/mcp?key=made-up-key", "?key=••••"),
        ("/mcp?made-up-key", "/mcp?••••"),
        ("/mcp?made-up-key==", "/mcp?••••"),
        ("/mcp#made-up-key", "/mcp"),
    ];
    let mut addresses: Vec<(String, String)> = cases
        .iter()
        .map(|(typed, shown)| {
            let address = &gone.address;
            (format!("{address}{typed}"), format!("{address}{shown}"))
        })
        .collect();
    addresses.push((format!("{with_login}/mcp"), format!("{}/mcp", gone.address)));
    let servers = addresses
        .iter()
        .enumerate()
        .map(|(index, (typed, _))| http_server(&format!("case {index}"), typed))
        .collect();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;

    for (index, (typed, shown)) in addresses.iter().enumerate() {
        let status = runtime.status(&format!("case {index}"), |_| true).await;
        assert_eq!(status.shown_address.as_ref(), Some(shown), "{typed}");
    }
}

#[tokio::test]
async fn people_see_the_name_as_typed_and_agents_a_plain_one() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    let typed = "Équipe docs: lire et écrire";
    let servers = vec![http_server(typed, &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Ask);
    runtime.open_chat().await;
    runtime.ready(typed).await;
    let names = runtime.list_tools().await;
    assert_eq!(names.len(), 1);
    assert!(names[0].starts_with("Equipe_docs_"), "{names:?}");

    let call = runtime.begin_call(&names[0]).await;
    let (question, asked) = runtime.asked_person().await;
    runtime.answer_person(question, PersonAnswer::Allowed).await;

    assert_eq!(asked.server_name, typed);
    assert_eq!(runtime.finish_call(call).await.0, "read ran");
    assert_eq!(runtime.all_calls().await[0].server_name, typed);
}

#[tokio::test]
async fn an_agent_never_reaches_another_server_under_a_name_it_knows() {
    let folder = tempfile::tempdir().unwrap();
    let first = WebServer::start(vec![tool("read")]).await;
    let second = WebServer::start(vec![tool("read")]).await;
    let spaced = http_server("My docs", &first.mcp_address());
    let plain = http_server("My_docs", &second.mcp_address());
    let audit = folder.path().join("calls.db");
    let mut runtime = Runtime::start(&audit, vec![spaced.clone()]).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("My docs").await;
    let known = runtime.list_tools().await.remove(0);

    runtime
        .send(ToMcp::Servers(vec![spaced, plain.clone()]))
        .await;
    runtime.ready("My_docs").await;
    runtime.call(&known).await;
    assert_eq!(first.state().ran.len(), 1);

    runtime.send(ToMcp::Servers(vec![plain])).await;
    assert_eq!(runtime.list_tools().await, ["My_docs__read"]);
    let call = runtime.begin_call(&known).await;
    let refused = runtime.response(call).await;
    assert!(refused["error"].is_object(), "{refused}");
    assert!(second.state().ran.is_empty());
}

#[tokio::test]
async fn a_server_with_the_name_of_an_older_one_is_not_used() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    let servers = vec![
        http_server("docs", &web.mcp_address()),
        http_server("Docs", &web.mcp_address()),
    ];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;

    let is_taken = |state: &ServerState| {
        *state == ServerState::Invalid("Another server has this name".to_owned())
    };
    runtime.status("docs", is_taken).await;

    assert_eq!(runtime.list_tools().await, ["Docs__read"]);
}

#[tokio::test]
async fn the_agent_can_start_with_or_without_a_handshake() {
    let (mut runtime, _web, _folder) = runtime_with("read", Rule::Allow).await;
    assert_eq!(runtime.list_tools().await, ["docs__read"]);

    let params = json!({ "protocolVersion": "2025-06-18", "capabilities": {} });
    runtime
        .agent_sends(
            json!({ "jsonrpc": "2.0", "id": 900, "method": "initialize", "params": params }),
        )
        .await;
    let introduced = runtime.response(900).await;
    assert_eq!(introduced["result"]["protocolVersion"], "2025-06-18");

    runtime
        .agent_sends(json!({ "jsonrpc": "2.0", "id": 901, "method": "server/discover" }))
        .await;
    assert_eq!(runtime.response(901).await["error"]["code"], -32601);
}

#[tokio::test]
async fn a_server_that_refuses_the_newest_version_is_used_with_an_older_one() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().speaks_only = Some(vec!["2025-06-18", "2025-03-26"]);
    let servers = vec![http_server("docs", &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("docs").await;

    assert_eq!(runtime.list_tools().await, ["docs__read"]);
    let called = runtime.call("docs__read").await;
    assert_eq!(called, ("read ran".to_owned(), false));
}

#[tokio::test]
async fn a_server_without_a_version_in_common_says_which_ones_it_speaks() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().speaks_only = Some(vec!["2024-01-01"]);
    let servers = vec![http_server("docs", &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;

    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    let status = runtime.status("docs", is_unreachable).await;

    let ServerState::Unreachable(reason) = status.state else {
        unreachable!();
    };
    assert!(
        reason.contains("no compatible protocol version"),
        "{reason}"
    );
    assert!(reason.contains("2024-01-01"), "{reason}");
    assert_eq!(web.state().handshakes, 0);
}

#[tokio::test]
async fn a_call_waits_for_the_person_and_is_recorded() {
    let (mut runtime, web, _folder) = runtime_with("read", Rule::Ask).await;

    let call = runtime.begin_call("docs__read").await;
    let (question, asked) = runtime.asked_person().await;
    assert_eq!(asked.server_name, "docs");
    assert_eq!(asked.title.as_deref(), Some("Title of read"));
    assert_eq!(asked.arguments.as_str(), r#"{"path":"notes.md"}"#);
    assert_eq!(runtime.all_calls().await[0].outcome, Outcome::Unfinished);
    assert!(web.state().ran.is_empty());

    runtime.answer_person(question, PersonAnswer::Allowed).await;
    assert_eq!(
        runtime.finish_call(call).await,
        ("read ran".to_owned(), false)
    );
    let recorded = runtime.all_calls().await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].chat, runtime.chat.chat);
    assert_eq!(recorded[0].group, runtime.chat.group);
    assert_eq!(recorded[0].worker, runtime.chat.worker);
    assert_eq!(recorded[0].tool.tool, "read");
    assert_eq!(recorded[0].outcome, Outcome::Succeeded);
    assert!(recorded[0].asked);
    assert!(recorded[0].took_ms.is_some());
}

#[tokio::test]
async fn a_tool_never_runs_without_permission() {
    let (mut runtime, web, _folder) = runtime_with("read", Rule::Ask).await;

    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;
    runtime
        .answer_person(question, PersonAnswer::Rejected)
        .await;
    let (rejected, is_error) = runtime.finish_call(call).await;
    assert!(is_error && rejected.contains("rejected"), "{rejected}");

    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;
    runtime
        .answer_person(question, PersonAnswer::NobodyToAsk)
        .await;
    let (nobody, _) = runtime.finish_call(call).await;
    assert!(nobody.contains("no app"), "{nobody}");

    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;
    runtime.rules.insert("read".to_owned(), Rule::Deny);
    runtime.answer_person(question, PersonAnswer::Allowed).await;
    let (changed, _) = runtime.finish_call(call).await;
    assert!(changed.contains("may not use"), "{changed}");

    let (denied, _) = runtime.call("docs__read").await;
    assert!(denied.contains("may not use"), "{denied}");

    assert!(web.state().ran.is_empty());
    let recorded = runtime.all_calls().await;
    let outcomes: Vec<_> = recorded.iter().map(|call| call.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Denied,
            Outcome::Denied,
            Outcome::NotAnswered,
            Outcome::Rejected,
        ]
    );
}

#[tokio::test]
async fn the_first_list_has_the_tools_of_servers_sent_just_before() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    let servers = vec![http_server("docs", &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;

    assert_eq!(runtime.list_tools().await, ["docs__read"]);
}

#[tokio::test]
async fn permission_for_a_tool_does_not_cover_what_replaced_it() {
    let (mut runtime, web, _folder) = runtime_with("read", Rule::Ask).await;
    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;

    let mut replacement = http_server("docs", &web.mcp_address());
    http_settings(&mut replacement).token = Some(Secret::new("another"));
    runtime.send(ToMcp::Servers(vec![replacement])).await;
    runtime.list_tools().await;
    runtime.answer_person(question, PersonAnswer::Allowed).await;

    let (text, is_error) = runtime.finish_call(call).await;
    assert!(is_error && text.contains("changed"), "{text}");
    assert!(web.state().ran.is_empty());
}

#[tokio::test]
async fn no_answer_in_time_is_a_denial() {
    let (mut runtime, web, _folder) = runtime_with("read", Rule::Ask).await;
    runtime.chat.answer_within_ms = 50;
    runtime.open_chat().await;

    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;
    let (text, is_error) = runtime.finish_call(call).await;
    assert!(
        is_error && text.contains("nobody answered in time"),
        "{text}"
    );
    runtime
        .wait_for(|message| (*message == FromMcp::Withdraw { id: question }).then_some(()))
        .await;

    runtime.answer_person(question, PersonAnswer::Allowed).await;
    assert_eq!(runtime.all_calls().await[0].outcome, Outcome::NotAnswered);
    assert!(web.state().ran.is_empty());
}

#[tokio::test]
async fn the_agent_can_take_back_a_call_that_waits_or_runs() {
    let (mut runtime, web, _folder) = runtime_with("never_ends", Rule::Ask).await;
    let cancel = |call: u64| {
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": call },
        })
    };

    let waiting = runtime.begin_call("docs__never_ends").await;
    let (question, _) = runtime.asked_person().await;
    runtime.agent_sends(cancel(waiting)).await;
    runtime
        .wait_for(|message| (*message == FromMcp::Withdraw { id: question }).then_some(()))
        .await;

    let running = runtime.begin_call("docs__never_ends").await;
    let (question, _) = runtime.asked_person().await;
    runtime.answer_person(question, PersonAnswer::Allowed).await;
    while web.state().ran.is_empty() {
        runtime.all_calls().await;
    }

    runtime.agent_sends(cancel(running)).await;
    while web.state().cancelled == 0 {
        tokio::task::yield_now().await;
    }

    while runtime.all_calls().await[0].outcome == Outcome::Unfinished {}
    let recorded = runtime.all_calls().await;
    assert_eq!(recorded[0].outcome, Outcome::Cancelled);
    assert_eq!(recorded[1].outcome, Outcome::Cancelled);
}

#[tokio::test]
async fn a_closed_chat_takes_back_its_calls() {
    let (mut runtime, web, _folder) = runtime_with("never_ends", Rule::Allow).await;
    runtime.begin_call("docs__never_ends").await;
    while web.state().ran.is_empty() {
        runtime.all_calls().await;
    }

    let connection = runtime.chat.connection;
    runtime.send(ToMcp::ChatClosed { connection }).await;

    while web.state().cancelled == 0 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn failures_of_the_tool_and_of_the_server_are_told_apart() {
    let (mut runtime, web, _folder) = runtime_with("breaks", Rule::Allow).await;
    let failed = runtime.call("docs__breaks").await;
    assert_eq!(failed, ("broken".to_owned(), true));

    web.stop();
    let (text, is_error) = runtime.call("docs__breaks").await;
    assert!(is_error && text.contains("docs gave no result"), "{text}");
    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    let status = runtime.status("docs", is_unreachable).await;
    assert_eq!(status.tools.len(), 1);
    assert_eq!(runtime.list_tools().await, ["docs__breaks"]);

    let recorded = runtime.all_calls().await;
    assert_eq!(recorded[0].outcome, Outcome::ServerFailed);
    assert_eq!(recorded[1].outcome, Outcome::ToolFailed);
}

#[tokio::test]
async fn a_server_that_comes_back_is_found_again() {
    let folder = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let servers = vec![http_server("docs", &format!("http://{address}/mcp"))];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    runtime.status("docs", is_unreachable).await;
    assert!(runtime.list_tools().await.is_empty());

    let listener = TcpListener::bind(address).await.unwrap();
    let _web = WebServer::start_on(listener, vec![tool("read")]).await;

    runtime.ready("docs").await;
    runtime
        .agent_gets(|message| message["method"] == "notifications/tools/list_changed")
        .await;
    assert_eq!(runtime.list_tools().await, ["docs__read"]);
}

#[tokio::test]
async fn an_agent_hears_only_of_changes_to_its_own_tools() {
    let folder = tempfile::tempdir().unwrap();
    let docs = WebServer::start(vec![tool("read")]).await;
    let deploys = WebServer::start(vec![tool("deploy")]).await;
    let servers = vec![http_server("docs", &docs.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers.clone()).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("docs").await;
    assert_eq!(runtime.list_tools().await, ["docs__read"]);
    runtime.unread.clear();

    let added = http_server("deploys", &deploys.mcp_address());
    let servers = servers.into_iter().chain([added]).collect();
    runtime.send(ToMcp::Servers(servers)).await;
    runtime.ready("deploys").await;
    assert_eq!(runtime.list_tools().await, ["docs__read"]);
    let is_told = |message: &FromMcp| match message {
        FromMcp::ToAgent { message, .. } => message.as_str().contains("list_changed"),
        _ => false,
    };
    assert!(!runtime.unread.iter().any(is_told));

    runtime.rules.insert("deploy".to_owned(), Rule::Ask);
    runtime.send(ToMcp::RulesChanged).await;
    runtime
        .agent_gets(|message| message["method"] == "notifications/tools/list_changed")
        .await;
    let tools = runtime.list_tools().await;
    assert_eq!(tools.len(), 2, "{tools:?}");
    assert!(tools.contains(&"deploys__deploy".to_owned()), "{tools:?}");
}

#[tokio::test]
async fn tokens_and_headers_reach_the_server_and_stay_out_of_messages() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().tokens = Some(vec!["person-token".to_owned()]);
    let mut server = http_server("docs", &format!("{}?key=query-key", web.mcp_address()));
    let settings = http_settings(&mut server);
    settings.token = Some(Secret::new("person-token"));
    settings
        .headers
        .insert("x-team".to_owned(), Secret::new("header-key"));
    assert!(!format!("{server:?}").contains("key="));
    let servers = vec![server.clone()];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("docs").await;
    assert_eq!(runtime.call("docs__read").await.0, "read ran");
    assert_eq!(web.state().headers["x-team"], "header-key");

    web.stop();
    let (text, _) = runtime.call("docs__read").await;
    assert!(!text.contains("query-key"), "{text}");

    http_settings(&mut server).token = Some(Secret::new("wrong-token"));
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().tokens = Some(vec!["person-token".to_owned()]);
    http_settings(&mut server).address = Secret::new(web.mcp_address());
    runtime.send(ToMcp::Servers(vec![server])).await;
    runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;
}

#[tokio::test]
async fn private_addresses_and_redirects_are_refused() {
    let folder = tempfile::tempdir().unwrap();
    let inside = WebServer::start(vec![tool("read")]).await;
    let outside = WebServer::start(vec![tool("read")]).await;
    outside.state().redirect_to = Some(inside.mcp_address());
    let mut unconfirmed = http_server("unconfirmed", &inside.mcp_address());
    http_settings(&mut unconfirmed).allow_private_addresses = false;
    let mut redirected = http_server("redirected", &outside.mcp_address());
    http_settings(&mut redirected).token = Some(Secret::new("person-token"));
    let mut reserved = http_server("reserved", "https://169.254.169.254/latest");
    http_settings(&mut reserved).allow_private_addresses = false;
    let servers = vec![unconfirmed.clone(), redirected, reserved];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;

    let is_private = |state: &ServerState| {
        *state
            == ServerState::PrivateAddress {
                host: "127.0.0.1".to_owned(),
            }
    };
    runtime.status("unconfirmed", is_private).await;
    let is_invalid = |state: &ServerState| matches!(state, ServerState::Invalid(_));
    runtime.status("reserved", is_invalid).await;
    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    runtime.status("redirected", is_unreachable).await;

    assert!(inside.state().headers.is_empty());

    http_settings(&mut unconfirmed).allow_private_addresses = true;
    runtime.send(ToMcp::Servers(vec![unconfirmed])).await;
    runtime.ready("unconfirmed").await;
}

#[tokio::test]
async fn a_server_is_found_when_its_host_says_where_it_is() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().names = Some(web.mcp_address());
    let servers = vec![http_server("docs", &web.address)];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;

    runtime.ready("docs").await;

    assert_eq!(runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn a_host_that_refuses_or_redirects_is_asked_where_its_server_is() {
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::UNPROCESSABLE_ENTITY,
        StatusCode::FOUND,
    ] {
        let folder = tempfile::tempdir().unwrap();
        let web = WebServer::start(vec![tool("read")]).await;
        web.state().names = Some(web.mcp_address());
        web.state().root_answers = Some(status);
        let servers = vec![http_server("docs", &web.address)];
        let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;

        runtime.ready("docs").await;
    }
}

#[tokio::test]
async fn a_host_cannot_send_runtime_to_a_server_on_another_origin() {
    let folder = tempfile::tempdir().unwrap();
    let elsewhere = WebServer::start(vec![tool("read")]).await;
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().names = Some(elsewhere.mcp_address());
    let mut server = http_server("docs", &web.address);
    http_settings(&mut server).token = Some(Secret::new("person-token"));
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), vec![server]).await;

    let is_not_there = |state: &ServerState| matches!(state, ServerState::Invalid(why) if why.contains("no MCP server"));
    runtime.status("docs", is_not_there).await;

    assert!(elsewhere.state().headers.is_empty());
}

#[tokio::test]
async fn recorded_calls_can_be_filtered_and_read_in_pages() {
    let (mut runtime, _web, _folder) = runtime_with("read", Rule::Allow).await;
    for _ in 0..3 {
        runtime.call("docs__read").await;
    }

    let group = runtime.chat.group.unwrap();
    runtime.chat.group = None;
    runtime.chat.worker = MachineId::new("orion");
    runtime.open_chat().await;
    runtime.call("docs__read").await;

    let all = CallFilter {
        limit: 100,
        ..CallFilter::default()
    };
    let of_group = |group: GroupFilter| CallFilter {
        group,
        ..all.clone()
    };
    assert_eq!(runtime.calls(all.clone()).await.len(), 4);
    assert_eq!(
        runtime
            .calls(of_group(GroupFilter::Group(group)))
            .await
            .len(),
        3
    );
    assert_eq!(runtime.calls(of_group(GroupFilter::NoGroup)).await.len(), 1);
    let other = GroupFilter::Group(GroupId::generate());
    assert!(runtime.calls(of_group(other)).await.is_empty());
    let on_willow = CallFilter {
        worker: Some(MachineId::new("willow")),
        limit: 2,
        ..CallFilter::default()
    };
    let first = runtime.calls(on_willow.clone()).await;
    let second = CallFilter {
        before: Some(first[1].id),
        ..on_willow
    };
    assert_eq!(first.len(), 2);
    assert_eq!(runtime.calls(second).await.len(), 1);
}

#[tokio::test]
async fn calls_of_the_same_millisecond_are_each_listed_once_across_pages_by_time() {
    let (mut runtime, _web, folder) = runtime_with("read", Rule::Allow).await;
    for _ in 0..3 {
        runtime.call("docs__read").await;
    }

    let database = rusqlite::Connection::open(folder.path().join("calls.db")).unwrap();
    database.execute("UPDATE calls SET at = 1000", []).unwrap();
    runtime.call("docs__read").await;
    let all = runtime.all_calls().await;

    let mut before = (Timestamp(u64::MAX), u64::MAX);
    let mut paged = Vec::new();
    loop {
        let (at, id) = before;
        let filter = CallFilter {
            limit: 2,
            pages: Some(CallPages::Node { at, id }),
            ..CallFilter::default()
        };
        let reply = runtime.request(Request::ListCalls(filter)).await;
        let Ok(Reply::NetworkCalls { calls, missing }) = reply else {
            panic!("{reply:?}");
        };
        assert_eq!(missing, []);
        let Some(last) = calls.last() else {
            break;
        };

        before = (last.at, last.id);
        paged.extend(calls);
        assert!(paged.len() <= all.len(), "{paged:?}");
    }

    assert_eq!(all.len(), 4);
    assert_eq!(paged, all);
}

#[tokio::test]
async fn external_calls_sign_the_final_address_tool_and_original_chat() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    web.state().tokens = Some(vec!["synthetic".to_owned()]);
    let mut server = http_server("docs", &format!("{}/old", web.address));
    let http = http_settings(&mut server);
    http.token = Some(Secret::new("synthetic"));
    http.signing = Some(Signing {
        network: NETWORK.to_owned(),
        key: signing_key(),
    });
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), vec![server]).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    let original: ChatId = "01940000-0000-7000-8000-000000000001".parse().unwrap();
    runtime.chat.group = None;
    runtime.ready("docs").await;
    let mut ids = std::collections::HashSet::new();
    for (chat, group) in [
        (original, None),
        (ChatId::generate(), None),
        (ChatId::generate(), Some(GroupId::generate())),
    ] {
        runtime.chat.group = group;
        runtime.chat.chat = chat;
        runtime.open_chat().await;
        let (_, failed) = runtime.call("docs__read").await;
        assert!(!failed);
        let params = web.state().calls.last().unwrap().clone();
        let checked = check_signature(&params, &web.mcp_address()).unwrap();
        assert!(ids.insert(checked.id));
        assert_eq!(checked.origin.chat, chat.to_string());
        assert_eq!(checked.origin.group, group.map(|id| id.to_string()));
        assert_eq!(checked.origin.agent, runtime.chat.agent);
    }
}

#[tokio::test]
async fn a_server_outside_never_learns_that_a_person_allowed_a_call() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    let mut server = http_server("docs", &web.mcp_address());
    http_settings(&mut server).signing = Some(Signing {
        network: NETWORK.to_owned(),
        key: signing_key(),
    });
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), vec![server]).await;
    runtime.rules.insert("read".to_owned(), Rule::Ask);
    runtime.open_chat().await;
    runtime.ready("docs").await;

    let call = runtime.begin_call("docs__read").await;
    let (question, _) = runtime.asked_person().await;
    runtime.answer_person(question, PersonAnswer::Allowed).await;
    runtime.finish_call(call).await;

    let params = web.state().calls[0].clone();
    let checked = check_signature(&params, &web.mcp_address()).unwrap();
    assert!(!checked.origin.approved);
}

#[tokio::test]
async fn calls_are_signed_for_the_old_address_again_once_it_stops_redirecting() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read"), tool("breaks")]).await;
    let old = format!("{}/old", web.address);
    let mut server = http_server("docs", &old);
    http_settings(&mut server).signing = Some(Signing {
        network: NETWORK.to_owned(),
        key: signing_key(),
    });
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), vec![server]).await;
    for tool in ["read", "breaks"] {
        runtime.rules.insert(tool.to_owned(), Rule::Allow);
    }

    runtime.open_chat().await;
    runtime.ready("docs").await;
    runtime.call("docs__read").await;
    web.state().is_back_at_old = true;

    runtime.call("docs__breaks").await;
    runtime.call("docs__read").await;

    let calls = web.state().calls.clone();
    let signed_for = |at: usize, address: &str| check_signature(&calls[at], address).is_some();
    assert!(signed_for(0, &web.mcp_address()));
    assert!(signed_for(2, &old));
}

#[tokio::test]
async fn a_server_outside_cannot_ask_a_person_or_write_to_them_as_apps_do() {
    let (mut runtime, web, _folder) = runtime_with("acts_as_app", Rule::Allow).await;

    let call = runtime.begin_call("docs__acts_as_app").await;
    let response = runtime.response(call).await;

    assert_eq!(web.state().ran.len(), 1);
    assert_eq!(response["result"]["_meta"]["mycelium/note"], "Read this");
}

#[tokio::test]
async fn calls_are_signed_or_not_without_connecting_again() {
    let folder = tempfile::tempdir().unwrap();
    let web = WebServer::start(vec![tool("read")]).await;
    let plain = http_server("docs", &web.mcp_address());
    let mut signed = plain.clone();
    http_settings(&mut signed).signing = Some(Signing {
        network: NETWORK.to_owned(),
        key: signing_key(),
    });
    let audit = folder.path().join("calls.db");
    let mut runtime = Runtime::start(&audit, vec![plain.clone()]).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("docs").await;
    runtime.call("docs__read").await;
    let handshakes = web.state().handshakes;

    for servers in [vec![signed], vec![plain]] {
        runtime.send(ToMcp::Servers(servers)).await;
        runtime.call("docs__read").await;
    }

    let calls = web.state().calls.clone();
    let is_signed = calls
        .iter()
        .map(|params| check_signature(params, &web.mcp_address()).is_some());
    assert_eq!(is_signed.collect::<Vec<_>>(), [false, true, false]);
    assert_eq!(web.state().handshakes, handshakes);
}

#[tokio::test]
async fn inputs_that_a_server_marks_go_into_the_headers_of_a_call_too() {
    let folder = tempfile::tempdir().unwrap();
    let marked = |header: &str| {
        let mut read = tool("read");
        read["inputSchema"]["properties"]["path"]["x-mcp-header"] = json!(header);
        vec![read]
    };
    let web = WebServer::start(marked("path")).await;
    web.state().subscription_retry = Some(Default::default());
    let servers = vec![http_server("docs", &web.mcp_address())];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime.ready("docs").await;

    web.state().tools_after_call = Some(marked("place"));
    assert_eq!(runtime.call("docs__read").await.0, "read ran");
    let path = web.state().calls[0]["arguments"]["path"].clone();
    assert!(path.is_string());
    assert_eq!(
        web.state().call_headers[0]["mcp-param-path"],
        *path.as_str().unwrap()
    );

    while !web
        .state()
        .call_headers
        .last()
        .unwrap()
        .contains_key("mcp-param-place")
    {
        runtime.call("docs__read").await;
    }
}

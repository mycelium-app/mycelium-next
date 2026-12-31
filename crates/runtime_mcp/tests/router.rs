#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use axum::http::StatusCode;
use common::{
    Runtime, http_settings,
    router::{
        MACHINES, NETWORK, account, account_tool, accounts, finish_sign_in, for_routers, ids,
        mention, named, next_message, router, router_server, router_with_network, runtime_with,
        sign_in, signing_router, start, start_sign_in, token_of, watch_sockets, with_account,
        with_network,
    },
    server_id,
    sign_in::value,
    web::{LiveSocket, WebServer, tool},
};
use futures::{SinkExt, StreamExt};
use runtime_protocol::{
    id::{GroupId, Timestamp},
    mcp::{
        AccountState, FromMcp, McpServer, NamedGroup, Outcome, PersonAnswer, Reply, Request,
        Secret, ServerState, ServerStatus, SignInFor, ToMcp,
    },
    settings::Rule,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use tokio_websockets::Message;

fn allow(runtime: &mut Runtime, tools: &[&str]) {
    let rules = tools.iter().map(|tool| ((*tool).to_owned(), Rule::Allow));
    runtime.rules.extend(rules);
}

fn set_rule(runtime: &mut Runtime, account: &str, tool: &str, rule: Rule) {
    let of_account = format!("{}/{tool}", server_id(account));
    runtime.rules.insert(of_account, rule);
}

async fn try_again(runtime: &mut Runtime, server: &str) {
    let server = server_id(server);
    let request = Request::TryAgain { server };
    runtime.request(request).await.unwrap();
}

fn with_accounts(mut server: McpServer, accounts: &[&str]) -> McpServer {
    let known = accounts.iter().map(|account| server_id(account));
    http_settings(&mut server).accounts = known.collect();
    server
}

fn names_of(accounts: &[ServerStatus]) -> Vec<&str> {
    let names = accounts.iter().filter_map(|status| status.account.as_ref());
    names.map(|account| account.name.as_str()).collect()
}

fn tools_of(status: &ServerStatus) -> Vec<&str> {
    status.tools.iter().map(|tool| tool.tool.as_str()).collect()
}

fn tools_changed(message: &Value) -> bool {
    message["method"] == "notifications/tools/list_changed"
}

#[tokio::test]
async fn each_account_is_an_entry_of_its_own_with_its_own_rules_and_records() {
    let web = router(vec![
        account_tool("chat", "send"),
        account_tool("mail", "send"),
        tool("search"),
    ])
    .await;
    let servers = vec![router_server("hub", &web)];
    let (mut runtime, _folder) = runtime_with(servers, &[]).await;
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    allow(&mut runtime, &["search"]);

    let status = runtime.ready("hub").await;
    assert_eq!(tools_of(&status), ["search"]);
    let shown = status.router.unwrap();
    assert_eq!(shown.page, format!("{}/", web.address));
    assert!(shown.offers_mentions);
    assert!(!shown.mentions_need_sign_in);
    assert!(shown.last_answered_at.is_some());
    assert_eq!(shown.reached_through, Vec::<String>::new());

    let listed = accounts(&mut runtime, "hub", |_| true).await;
    assert_eq!(ids(&listed), [server_id("chat"), server_id("mail")]);
    assert_eq!(listed[0].state, ServerState::Ready);
    assert_eq!(listed[0].shown_address, None);
    assert_eq!(tools_of(&listed[0]), ["send"]);
    let chat = listed[0].account.as_ref().unwrap();
    assert_eq!(chat.router, server_id("hub"));
    assert_eq!(chat.service, "Garden Chat");
    assert_eq!(chat.state, AccountState::Connected);

    let names = runtime.list_tools().await;
    assert_eq!(names.len(), 2, "{names:?}");
    let send = named(&names, "chat", "send").to_owned();
    assert!(names.contains(&"hub__search".to_owned()), "{names:?}");

    let (text, failed) = runtime.call(&send).await;
    assert_eq!((text.as_str(), failed), ("chat__send ran", false));
    assert_eq!(web.state().ran, ["chat__send"]);
    assert_eq!(web.state().calls[0]["name"], "chat__send");
    let recorded = runtime.all_calls().await;
    assert_eq!(recorded[0].tool.server, server_id("chat"));
    assert_eq!(recorded[0].tool.tool, "send");
    assert_eq!(recorded[0].server_name, "chat");
}

#[tokio::test]
async fn a_router_is_one_also_without_accounts_and_a_server_whose_tools_name_them() {
    let empty = router(vec![tool("search")]).await;
    let undeclared = WebServer::start(vec![account_tool("chat", "send")]).await;
    let plain = WebServer::start(vec![tool("read")]).await;
    let servers = vec![
        router_server("empty", &empty),
        router_server("undeclared", &undeclared),
        router_server("plain", &plain),
    ];
    let (mut runtime, _folder) = runtime_with(servers, &[]).await;

    let status = runtime.ready("empty").await;
    assert!(status.router.unwrap().offers_mentions);
    assert!(accounts(&mut runtime, "empty", |_| true).await.is_empty());

    let status = runtime.ready("undeclared").await;
    let shown = status.router.unwrap();
    assert_eq!(shown.page, format!("{}/", undeclared.address));
    assert!(!shown.offers_mentions);
    let listed = accounts(&mut runtime, "undeclared", |_| true).await;
    assert_eq!(ids(&listed), [server_id("chat")]);

    assert_eq!(runtime.ready("plain").await.router, None);
    runtime.list_tools().await;
    let told_for_plain = runtime.unread.iter().any(|message| {
        matches!(message, FromMcp::AccountsChanged { router, .. } if *router == server_id("plain"))
    });
    assert!(!told_for_plain);
}

#[tokio::test]
async fn an_account_can_be_added_and_removed_while_the_router_runs() {
    let web = router(vec![account_tool("chat", "send")]).await;
    let servers = vec![router_server("hub", &web)];
    let (mut runtime, _folder) = runtime_with(servers, &["hub"]).await;
    allow(&mut runtime, &["send"]);
    accounts(&mut runtime, "hub", |listed| listed.len() == 1).await;
    assert_eq!(runtime.list_tools().await.len(), 1);

    web.state().tools = vec![account_tool("chat", "send"), account_tool("mail", "send")];
    try_again(&mut runtime, "hub").await;
    runtime.agent_gets(tools_changed).await;
    accounts(&mut runtime, "hub", |listed| listed.len() == 2).await;
    assert_eq!(runtime.list_tools().await.len(), 2);

    web.state().tools = Vec::new();
    try_again(&mut runtime, "hub").await;
    runtime.agent_gets(tools_changed).await;
    accounts(&mut runtime, "hub", <[ServerStatus]>::is_empty).await;
    assert_eq!(runtime.list_tools().await, Vec::<String>::new());
}

#[tokio::test]
async fn accounts_stay_while_the_router_is_signed_out_or_does_not_answer() {
    for is_signed_out in [true, false] {
        let web = router(vec![account_tool("chat", "send")]).await;
        let servers = vec![router_server("hub", &web)];
        let (mut runtime, _folder) = runtime_with(servers, &["hub"]).await;
        accounts(&mut runtime, "hub", |listed| listed.len() == 1).await;

        if is_signed_out {
            web.state().tokens = Some(Vec::new());
        } else {
            web.state().proxy_answers = Some(StatusCode::BAD_GATEWAY);
        }
        try_again(&mut runtime, "hub").await;

        let is_down = |state: &ServerState| match state {
            ServerState::NeedsLogin => is_signed_out,
            ServerState::Unreachable(_) => !is_signed_out,
            _ => false,
        };
        let listed = accounts(&mut runtime, "hub", |listed| {
            listed
                .first()
                .is_some_and(|account| is_down(&account.state))
        })
        .await;
        assert_eq!(tools_of(&listed[0]), ["send"]);
    }
}

#[tokio::test]
async fn an_account_with_the_id_of_another_server_or_routers_account_is_left_out_whole() {
    for is_server in [true, false] {
        let other = router(vec![tool("search")]).await;
        if !is_server {
            other.state().proxy_answers = Some(StatusCode::BAD_GATEWAY);
        }
        let web = router(vec![
            account_tool("chat", "send"),
            account_tool("mail", "send"),
        ])
        .await;
        let other = match is_server {
            true => router_server("chat", &other),
            false => with_accounts(router_server("aaa", &other), &["chat"]),
        };
        let hub = router_server("hub", &web);
        let servers = vec![other, hub.clone()];
        let (mut runtime, _folder) = runtime_with(servers, &[]).await;
        allow(&mut runtime, &["send"]);

        let status = runtime
            .status_where("hub", |status| !status.skipped.is_empty())
            .await;
        assert_eq!(
            status.skipped,
            ["chat: its ID belongs to another server, so its tools are left out"]
        );
        let listed = accounts(&mut runtime, "hub", |_| true).await;
        assert_eq!(ids(&listed), [server_id("mail")]);
        let names = runtime.list_tools().await;
        assert!(
            names.iter().all(|name| !name.starts_with("chat_")),
            "{names:?}"
        );

        runtime.send(ToMcp::Servers(vec![hub])).await;
        let listed = accounts(&mut runtime, "hub", |listed| listed.len() == 2).await;
        assert_eq!(ids(&listed), [server_id("chat"), server_id("mail")]);
        named(&runtime.list_tools().await, "chat", "send");
    }
}

#[tokio::test]
async fn another_set_of_accounts_in_the_list_of_servers_keeps_the_connection() {
    let web = router(vec![account_tool("chat", "send")]).await;
    let hub = router_server("hub", &web);
    let (mut runtime, _folder) = runtime_with(vec![hub.clone()], &["hub"]).await;
    allow(&mut runtime, &["send"]);
    let handshakes = web.state().handshakes;

    let servers = vec![with_accounts(hub, &["chat"])];
    runtime.send(ToMcp::Servers(servers)).await;

    assert_eq!(runtime.list_tools().await.len(), 1);
    assert_eq!(web.state().handshakes, handshakes);
}

fn mover() -> Value {
    let mut definition = with_account("chat__move", account("chat", "chat", "move"));
    definition["_meta"]["mycelium/accounts"] = json!(["destination"]);
    definition
}

/// A router with a tool that moves something from one account to another.
async fn moving() -> (Runtime, WebServer, tempfile::TempDir, String) {
    let web = router(vec![mover(), account_tool("mail", "send")]).await;
    let servers = vec![router_server("hub", &web)];
    let (mut runtime, folder) = runtime_with(servers, &["hub"]).await;
    set_rule(&mut runtime, "chat", "move", Rule::Allow);
    set_rule(&mut runtime, "mail", "move", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "move").to_owned();
    (runtime, web, folder, name)
}

#[tokio::test]
async fn the_strictest_rule_of_both_accounts_decides() {
    let (mut runtime, web, _folder, name) = moving().await;
    let rules = [Rule::Allow, Rule::Ask, Rule::Deny];
    let destination = json!({ "destination": server_id("mail").to_string() });

    for own in rules {
        for other in rules {
            set_rule(&mut runtime, "chat", "move", own);
            set_rule(&mut runtime, "mail", "move", other);
            let ran = web.state().ran.len();
            let id = runtime.begin_call_with(&name, destination.clone()).await;
            if own.max(other) == Rule::Ask {
                let (question, call) = runtime.asked_person().await;
                assert_eq!(call.tool.server, server_id("chat"));
                assert_eq!(call.server_name, "chat (hub)");
                assert_eq!(call.other_accounts, ["mail"]);
                assert!(!call.app_asks);
                runtime.answer_person(question, PersonAnswer::Allowed).await;
            }

            let (_, failed) = runtime.finish_call(id).await;
            let is_denied = own.max(other) == Rule::Deny;
            assert_eq!(failed, is_denied, "{own:?} {other:?}");
            assert_eq!(web.state().ran.len(), ran + usize::from(!is_denied));
        }
    }
}

#[tokio::test]
async fn a_rule_that_changed_while_a_person_decided_counts_for_every_account() {
    let (mut runtime, web, _folder, name) = moving().await;
    set_rule(&mut runtime, "chat", "move", Rule::Ask);
    let destination = json!({ "destination": server_id("mail").to_string() });

    let id = runtime.begin_call_with(&name, destination).await;
    let (question, _) = runtime.asked_person().await;
    set_rule(&mut runtime, "mail", "move", Rule::Deny);
    runtime.answer_person(question, PersonAnswer::Allowed).await;

    assert!(runtime.finish_call(id).await.1);
    assert!(web.state().ran.is_empty());
}

#[tokio::test]
async fn an_input_that_names_no_account_of_the_router_is_refused_before_anything() {
    let other = router(vec![account_tool("diary", "send")]).await;
    let web = router(vec![mover(), account_tool("mail", "send")]).await;
    let servers = vec![router_server("hub", &web), router_server("two", &other)];
    let (mut runtime, _folder) = runtime_with(servers, &["hub", "two"]).await;
    set_rule(&mut runtime, "chat", "move", Rule::Ask);
    set_rule(&mut runtime, "mail", "move", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "move").to_owned();
    let mail = server_id("mail").to_string();
    let refused = [
        json!(server_id("unknown").to_string()),
        json!(server_id("diary").to_string()),
        json!(mail.replace('-', "")),
        json!(7),
    ];

    for value in refused {
        let arguments = json!({ "destination": value });
        let id = runtime.begin_call_with(&name, arguments).await;
        let (text, failed) = runtime.finish_call(id).await;
        assert!(failed && text.contains("destination"), "{text}");
    }

    assert!(web.state().ran.is_empty());
    let recorded = runtime.all_calls().await;
    assert!(
        recorded
            .iter()
            .all(|call| call.outcome == Outcome::Denied && !call.asked),
        "{recorded:?}"
    );
    let was_asked = runtime
        .unread
        .iter()
        .any(|message| matches!(message, FromMcp::Ask { .. }));
    assert!(!was_asked);
}

#[tokio::test]
async fn a_tool_whose_account_cannot_be_read_is_left_out_alone() {
    let changed = |member: &str, value: Value| {
        let mut named = account("odd", "odd", member);
        named[member] = value;
        with_account(&format!("odd__{member}"), named)
    };
    let mut bad_others = account_tool("odd", "others");
    bad_others["_meta"]["mycelium/accounts"] = json!("destination");
    let bad = vec![
        changed("id", json!("not-a-uuid")),
        changed("name", json!("  ")),
        changed("name", json!("x".repeat(101))),
        changed("service", json!("two\nlines")),
        changed("tool", json!("")),
        changed("tool", Value::Null),
        changed("state", json!(1)),
        bad_others,
        with_account("again", account("chat", "chat", "send")),
    ];
    let count = bad.len();
    let mut tools = vec![account_tool("chat", "send")];
    tools.extend(bad);
    let web = router(tools).await;
    let servers = vec![router_server("hub", &web)];
    let (mut runtime, _folder) = runtime_with(servers, &[]).await;

    let status = runtime.ready("hub").await;
    assert_eq!(status.skipped.len(), count, "{:?}", status.skipped);
    assert_eq!(tools_of(&status), Vec::<&str>::new());
    let listed = accounts(&mut runtime, "hub", |_| true).await;
    assert_eq!(names_of(&listed), ["chat"]);
    assert_eq!(tools_of(&listed[0]), ["send"]);
}

#[tokio::test]
async fn an_unusable_icon_state_or_end_of_a_login_never_costs_the_account() {
    let with = |id: &str, member: &str, value: Value| {
        let mut named = account(id, id, "send");
        named[member] = value;
        with_account(&format!("{id}__send"), named)
    };
    let drawn = json!({ "paths": ["M4 5h16v11H9l-5 4z", "m1,1 L2.5-3+4e1"] });
    let web = router(vec![
        with("drawn", "icon", drawn),
        with("many", "icon", json!({ "paths": vec!["M1 1"; 17] })),
        with(
            "long",
            "icon",
            json!({ "paths": [format!("M{}", "1".repeat(2000))] }),
        ),
        with("odd", "icon", json!({ "paths": ["M1 1", "M1 1 url(x)"] })),
        with("unmoved", "icon", json!({ "paths": ["L1 1"] })),
        with("ends", "expires_at", json!(1_799_064_000_000_u64)),
        with("worded", "expires_at", json!("soon")),
        with("negative", "expires_at", json!(-1)),
        with("stale", "state", json!("something_new")),
    ])
    .await;
    let servers = vec![router_server("hub", &web)];
    let (mut runtime, _folder) = runtime_with(servers, &[]).await;

    let listed = accounts(&mut runtime, "hub", |_| true).await;

    let found = |name: &str| {
        let accounts = listed.iter().filter_map(|status| status.account.as_ref());
        let mut named = accounts.filter(|account| account.name == name);
        named.next().unwrap().clone()
    };
    assert_eq!(listed.len(), 9);
    assert_eq!(found("drawn").icon.len(), 2);
    for name in ["many", "long", "odd", "unmoved"] {
        assert_eq!(found(name).icon, Vec::<String>::new(), "{name}");
    }

    assert_eq!(found("ends").expires_at, Some(Timestamp(1_799_064_000_000)));
    assert_eq!(found("worded").expires_at, None);
    assert_eq!(found("negative").expires_at, None);
    assert_eq!(found("stale").state, AccountState::NeedsLogin);
}

#[tokio::test]
async fn a_router_that_cannot_say_that_its_list_changed_has_it_read_again() {
    let web = router(vec![account_tool("chat", "send")]).await;
    let folder = tempfile::tempdir().unwrap();
    let audit = folder.path().join("calls.db");
    let servers = vec![router_server("hub", &web)];
    let arguments = ["--reread-router-after-ms", "20"];
    let mut runtime = Runtime::start_program(&audit, servers, &[], &arguments).await;
    accounts(&mut runtime, "hub", |listed| listed.len() == 1).await;

    web.state().tools = vec![account_tool("chat", "send"), account_tool("mail", "send")];

    accounts(&mut runtime, "hub", |listed| listed.len() == 2).await;
}

#[tokio::test]
async fn a_router_that_refuses_a_subscription_is_asked_again_on_the_same_connection() {
    let web = router(vec![account_tool("chat", "send")]).await;
    let retried = std::sync::Arc::new(tokio::sync::Notify::new());
    web.state().subscription_retry = Some(retried.clone());
    let folder = tempfile::tempdir().unwrap();
    let audit = folder.path().join("calls.db");
    let servers = vec![router_server("hub", &web)];
    let arguments = ["--reread-router-after-ms", "20"];
    let mut runtime = Runtime::start_program(&audit, servers, &[], &arguments).await;
    accounts(&mut runtime, "hub", |listed| listed.len() == 1).await;
    tokio::time::timeout(std::time::Duration::from_secs(5), retried.notified())
        .await
        .unwrap();
    assert_eq!(web.state().handshakes, 1);
}

/// Runtime with one router of one account, signed in for all groups, with the sockets
/// that its mentions come from.
async fn signed_in_router(
    mentions: bool,
) -> (
    Runtime,
    WebServer,
    mpsc::UnboundedReceiver<LiveSocket>,
    tempfile::TempDir,
) {
    let web = signing_router(vec![account_tool("chat", "send")]).await;
    let sockets = watch_sockets(&web);
    let folder = tempfile::tempdir().unwrap();
    let server = router_with_network("hub", &web);
    let mut runtime = start(&folder, &server).await;
    let told = for_routers("hub", mentions, &[]);
    runtime.send(ToMcp::ForRouters(told)).await;
    sign_in(&mut runtime, "hub", &web).await;
    runtime.ready("hub").await;

    (runtime, web, sockets, folder)
}

/// Waits until Runtime passed on the mention with this ID.
async fn mentioned(runtime: &mut Runtime, id: &str) {
    let id = id.to_owned();
    runtime
        .wait_for(|message| match message {
            FromMcp::Mentioned { mention, .. } if mention.id == id => Some(()),
            _ => None,
        })
        .await;
}

/// The login of the ledger, as another node would have saved it with this token.
fn login_with_token(runtime: &Runtime, token: &str) -> Secret {
    let saved = runtime.ledger.login.as_ref().unwrap();
    let mut login: Value = serde_json::from_str(saved.expose()).unwrap();
    login["credentials"]["token_response"]["access_token"] = json!(token);

    Secret::new(login.to_string())
}

/// How often the server was asked for another access token.
fn refreshes(web: &WebServer) -> usize {
    let grant = ("grant_type".to_owned(), "refresh_token".to_owned());
    let requests = web.state().token_requests.clone();

    requests.iter().filter(|form| form.contains(&grant)).count()
}

#[tokio::test]
async fn a_routers_sign_in_names_the_network_and_its_machines_and_another_servers_does_not() {
    let hub = signing_router(vec![account_tool("chat", "send")]).await;
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = start(&folder, &router_with_network("hub", &hub)).await;
    let told = for_routers("hub", true, &[]);
    runtime.send(ToMcp::ForRouters(told)).await;

    let opened = start_sign_in(&mut runtime, "hub", Some(SignInFor::Network)).await;

    assert_eq!(value(&opened, "network"), NETWORK);
    let machines: Vec<String> = serde_json::from_str(&value(&opened, "machines")).unwrap();
    assert_eq!(machines, MACHINES);
    assert!(value(&opened, "public_key").is_empty(), "{opened}");

    let docs = WebServer::start(vec![tool("read")]).await;
    {
        let mut state = docs.state();
        state.offers = vec!["mycelium/person"];
        state.person = Some(json!({ "api": "com.example.notes" }));
        state.tokens = Some(Vec::new());
    }
    let folder = tempfile::tempdir().unwrap();
    let server = with_network(&router_server("docs", &docs));
    let mut runtime = start(&folder, &server).await;

    let opened = start_sign_in(&mut runtime, "docs", Some(SignInFor::Network)).await;

    assert_eq!(value(&opened, "network"), NETWORK);
    assert!(!value(&opened, "public_key").is_empty());
    assert!(value(&opened, "machines").is_empty(), "{opened}");
}

#[tokio::test]
async fn one_token_opens_the_router_and_its_mentions() {
    let (runtime, web, mut sockets, _folder) = signed_in_router(true).await;

    let (authorization, mut socket) = sockets.recv().await.unwrap();

    assert_eq!(authorization, format!("Bearer {}", token_of(&runtime)));
    assert!(web.state().sent_to_mcp.contains(&authorization));
    let state = next_message(&mut socket).await;
    assert_eq!(state["runtime"]["network"], NETWORK);
    assert_eq!(state["runtime"]["machines"], json!(MACHINES));
    assert_eq!(state["runtime"]["mentions"], true);
}

#[tokio::test]
async fn the_state_comes_first_and_again_after_each_change_even_with_mentions_off() {
    let (mut runtime, _web, mut sockets, _folder) = signed_in_router(false).await;
    let (_, mut socket) = sockets.recv().await.unwrap();

    let first = next_message(&mut socket).await;
    assert_eq!(first["runtime"]["mentions"], false);
    assert_eq!(first["runtime"]["groups"], json!([]));

    let work = NamedGroup {
        id: GroupId::generate(),
        name: "Work".to_owned(),
    };
    let told = for_routers("hub", true, std::slice::from_ref(&work));
    runtime.send(ToMcp::ForRouters(told)).await;

    let next = next_message(&mut socket).await;
    assert_eq!(next["runtime"]["mentions"], true);
    assert_eq!(
        next["runtime"]["groups"],
        json!([{ "id": work.id, "name": "Work" }])
    );
}

#[tokio::test]
async fn a_mention_is_passed_on_each_time_it_arrives_and_accepted_once_the_ledger_holds_it() {
    let (mut runtime, _web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    let group = runtime.chat.group.unwrap();
    let sent = mention("m-1", group).to_string();

    socket.send(Message::text(sent.clone())).await.unwrap();
    socket.send(Message::text(sent)).await.unwrap();
    mentioned(&mut runtime, "m-1").await;
    mentioned(&mut runtime, "m-1").await;
    let early = timeout(Duration::from_millis(300), socket.next()).await;
    assert!(early.is_err(), "it accepted a mention that nobody stored");

    let stored = ToMcp::MentionStored {
        router: server_id("hub"),
        mention: "m-1".to_owned(),
    };
    runtime.send(stored).await;

    let accepted = next_message(&mut socket).await;
    assert_eq!(accepted, json!({ "accepted": "m-1" }));
}

#[tokio::test]
async fn a_mention_is_sent_again_on_the_next_connection() {
    let (mut runtime, _web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    let group = runtime.chat.group.unwrap();
    socket
        .send(Message::text(mention("m-2", group).to_string()))
        .await
        .unwrap();
    mentioned(&mut runtime, "m-2").await;
    drop(socket);

    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    socket
        .send(Message::text(mention("m-2", group).to_string()))
        .await
        .unwrap();
    mentioned(&mut runtime, "m-2").await;
}

#[tokio::test]
async fn a_socket_that_ends_the_token_waits_for_a_new_sign_in_also_of_another_node() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;

    let code = 4401u16.try_into().unwrap();
    socket.send(Message::close(Some(code), "")).await.unwrap();

    runtime
        .status("hub", |state| *state == ServerState::NeedsLogin)
        .await;
    let later = timeout(Duration::from_millis(500), sockets.recv()).await;
    assert!(later.is_err(), "it tried the token again");

    web.state().tokens = Some(vec!["access-9".to_owned()]);
    let login = login_with_token(&runtime, "access-9");
    runtime.ledger.login = Some(login);
    runtime.publish().await;

    let (authorization, _socket) = sockets.recv().await.unwrap();
    assert_eq!(authorization, "Bearer access-9");
    runtime.ready("hub").await;
}

#[tokio::test]
async fn a_token_that_the_router_refuses_while_it_connects_is_refreshed_once() {
    let (mut runtime, web, _sockets, _folder) = signed_in_router(true).await;
    {
        let mut state = web.state();
        state.tokens = Some(Vec::new());
        state.proxy_answers = Some(StatusCode::BAD_GATEWAY);
    }
    try_again(&mut runtime, "hub").await;
    runtime
        .status("hub", |state| matches!(state, ServerState::Unreachable(_)))
        .await;
    web.state().proxy_answers = None;

    runtime.saved_with("access-2").await;
    let status = runtime.ready("hub").await;

    assert_eq!(status.signed_in_for, Some(SignInFor::Network));
    assert_eq!(token_of(&runtime), "access-2");
    assert_eq!(refreshes(&web), 1);
    assert_eq!(web.state().issued, 2);
}

#[tokio::test]
async fn a_call_that_is_refused_once_runs_once_and_a_new_token_is_saved() {
    let (mut runtime, web, _sockets, _folder) = signed_in_router(true).await;
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "send").to_owned();
    web.state().tokens = Some(Vec::new());
    let before = runtime.written.len();

    let (text, failed) = runtime.call(&name).await;

    assert_eq!((text.as_str(), failed), ("chat__send ran", false));
    assert_eq!(web.state().ran, ["chat__send"]);
    assert_eq!(token_of(&runtime), "access-2");
    let told = runtime.told_since(before, "hub");
    assert!(
        told.iter()
            .all(|status| status.state != ServerState::NeedsLogin),
        "it needed a sign-in"
    );
}

#[tokio::test]
async fn calls_that_are_refused_at_once_share_one_refresh() {
    let (mut runtime, web, _sockets, _folder) = signed_in_router(true).await;
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "send").to_owned();
    web.state().tokens = Some(Vec::new());

    let first = runtime.begin_call(&name).await;
    let second = runtime.begin_call(&name).await;
    let first = runtime.finish_call(first).await;
    let second = runtime.finish_call(second).await;

    assert_eq!(first, ("chat__send ran".to_owned(), false));
    assert_eq!(second, first);
    assert_eq!(refreshes(&web), 1);
}

#[tokio::test]
async fn a_call_uses_another_token_of_the_ledger_without_a_refresh() {
    let (mut runtime, web, _sockets, _folder) = signed_in_router(true).await;
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "send").to_owned();
    let login = login_with_token(&runtime, "access-9");
    runtime.ledger.login = Some(login);
    web.state().tokens = Some(vec!["access-9".to_owned()]);

    let (text, failed) = runtime.call(&name).await;

    assert_eq!((text.as_str(), failed), ("chat__send ran", false));
    assert_eq!(refreshes(&web), 0);
}

#[tokio::test]
async fn a_working_sign_in_whose_token_ran_out_is_not_replaced_without_a_question() {
    let (mut runtime, web, _sockets, _folder) = signed_in_router(true).await;
    let opened = start_sign_in(&mut runtime, "hub", Some(SignInFor::Network)).await;
    web.state().tokens = Some(Vec::new());

    let finished = finish_sign_in(&mut runtime, "hub", &web, &opened).await;

    assert!(
        matches!(finished, Ok(Reply::AsksToReplace { .. })),
        "{finished:?}"
    );
    assert_eq!(token_of(&runtime), "access-1");
}

#[tokio::test]
async fn the_live_address_refreshes_the_token_once_and_no_sign_in_is_needed() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    let before = runtime.written.len();
    web.state()
        .router_live_answers
        .push_back(StatusCode::UNAUTHORIZED);
    drop(socket);

    let (authorization, _socket) = runtime.answer_until(sockets.recv()).await.unwrap();

    assert_eq!(authorization, "Bearer access-2");
    assert_eq!(token_of(&runtime), "access-2");
    assert_eq!(refreshes(&web), 1);
    let told = runtime.told_since(before, "hub");
    assert!(
        told.iter()
            .all(|status| status.state != ServerState::NeedsLogin),
        "it needed a sign-in"
    );
}

#[tokio::test]
async fn a_refresh_that_the_server_refuses_needs_a_new_sign_in() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    web.state().refresh_token = "revoked".to_owned();
    web.state()
        .router_live_answers
        .push_back(StatusCode::UNAUTHORIZED);
    runtime.forget_earlier().await;
    drop(socket);

    runtime
        .status("hub", |state| *state == ServerState::NeedsLogin)
        .await;
    let later = timeout(Duration::from_millis(500), sockets.recv()).await;
    assert!(later.is_err(), "it tried again after the sign-in ended");
}

#[tokio::test]
async fn a_refreshed_token_that_is_refused_too_needs_a_new_sign_in() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    web.state()
        .router_live_answers
        .extend([StatusCode::UNAUTHORIZED; 2]);
    runtime.forget_earlier().await;
    drop(socket);

    runtime
        .status("hub", |state| *state == ServerState::NeedsLogin)
        .await;

    assert_eq!(refreshes(&web), 1);
    let later = timeout(Duration::from_millis(500), sockets.recv()).await;
    assert!(later.is_err(), "it tried again after the sign-in ended");
}

#[tokio::test]
async fn a_token_that_another_node_just_refreshed_is_not_refreshed_when_refused() {
    let (mut runtime, web, mut sockets, folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    web.state()
        .router_live_answers
        .push_back(StatusCode::UNAUTHORIZED);
    drop(socket);
    runtime.answer_until(sockets.recv()).await.unwrap();
    let mut server = router_with_network("hub", &web);
    http_settings(&mut server).login = runtime.ledger.login.clone();
    runtime.stop().await;
    web.state()
        .router_live_answers
        .push_back(StatusCode::UNAUTHORIZED);

    let mut other_node = start(&folder, &server).await;
    let told = for_routers("hub", true, &[]);
    other_node.send(ToMcp::ForRouters(told)).await;

    other_node
        .status("hub", |state| *state == ServerState::NeedsLogin)
        .await;
    assert_eq!(refreshes(&web), 1);
}

#[tokio::test]
async fn a_refresh_that_the_server_could_not_answer_is_tried_again() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    let before = runtime.written.len();
    {
        let mut state = web.state();
        state
            .refresh_answers
            .push_back(StatusCode::INTERNAL_SERVER_ERROR);
        state
            .router_live_answers
            .push_back(StatusCode::UNAUTHORIZED);
        state
            .router_live_answers
            .push_back(StatusCode::UNAUTHORIZED);
    }
    drop(socket);

    let (authorization, _socket) = runtime.answer_until(sockets.recv()).await.unwrap();

    assert_eq!(authorization, "Bearer access-2");
    assert_eq!(token_of(&runtime), "access-2");
    let told = runtime.told_since(before, "hub");
    assert!(
        told.iter()
            .all(|status| status.state != ServerState::NeedsLogin),
        "it needed a sign-in"
    );
}

#[tokio::test]
async fn another_token_in_the_ledger_is_used_without_a_refresh() {
    let (mut runtime, web, mut sockets, _folder) = signed_in_router(true).await;
    let (_, mut socket) = sockets.recv().await.unwrap();
    next_message(&mut socket).await;
    let login = login_with_token(&runtime, "access-9");
    runtime.ledger.login = Some(login);
    {
        let mut state = web.state();
        state.tokens = Some(vec!["access-9".to_owned()]);
        state
            .router_live_answers
            .push_back(StatusCode::UNAUTHORIZED);
    }
    drop(socket);

    let (authorization, _socket) = runtime.answer_until(sockets.recv()).await.unwrap();

    assert_eq!(authorization, "Bearer access-9");
    assert_eq!(refreshes(&web), 0);
    assert_eq!(web.state().issued, 1);
}

#[tokio::test]
async fn a_router_that_answers_403_waits_for_another_token_and_its_tools_go_on_working() {
    let web = signing_router(vec![account_tool("chat", "send")]).await;
    let mut sockets = watch_sockets(&web);
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = start(&folder, &router_with_network("hub", &web)).await;
    let told = for_routers("hub", true, &[]);
    runtime.send(ToMcp::ForRouters(told)).await;
    web.state()
        .router_live_answers
        .push_back(StatusCode::FORBIDDEN);
    sign_in(&mut runtime, "hub", &web).await;
    runtime.ready("hub").await;

    let refused = runtime
        .status_where("hub", |status| {
            let router = status.router.as_ref();
            router.is_some_and(|router| router.mentions_need_sign_in)
        })
        .await;
    assert!(refused.router.unwrap().offers_mentions);
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "send").to_owned();
    let (text, failed) = runtime.call(&name).await;
    assert_eq!((text.as_str(), failed), ("chat__send ran", false));
    let later = timeout(Duration::from_millis(500), sockets.recv()).await;
    assert!(later.is_err(), "it tried again before another sign-in");

    web.state().tokens = Some(vec!["entered".to_owned()]);
    let mut server = router_with_network("hub", &web);
    http_settings(&mut server).token = Some(Secret::new("entered"));
    let before = runtime.written.len();
    runtime.send(ToMcp::Servers(vec![server])).await;
    runtime.ready("hub").await;

    let (authorization, _socket) = sockets.recv().await.unwrap();
    assert_eq!(authorization, "Bearer entered");
    let told = runtime.told_since(before, "hub");
    let is_refused = told
        .last()
        .and_then(|status| status.router.as_ref())
        .is_some_and(|router| router.mentions_need_sign_in);
    assert!(!is_refused);
}

#[tokio::test]
async fn a_sign_in_of_an_older_runtime_opens_no_live_connection_and_says_so() {
    let (runtime, web, _sockets, folder) = signed_in_router(false).await;
    let saved = runtime.ledger.login.clone().unwrap();
    runtime.stop().await;
    let mut login: Value = serde_json::from_str(saved.expose()).unwrap();
    login["sign_in_for"] = Value::Null;
    let mut server = router_with_network("hub", &web);
    http_settings(&mut server).login = Some(Secret::new(login.to_string()));
    let mut sockets = watch_sockets(&web);

    let mut runtime = start(&folder, &server).await;
    let told = for_routers("hub", false, &[]);
    runtime.send(ToMcp::ForRouters(told)).await;

    runtime
        .status_where("hub", |status| {
            let router = status.router.as_ref();
            status.state == ServerState::Ready
                && router.is_some_and(|router| router.mentions_need_sign_in)
        })
        .await;
    let opened = timeout(Duration::from_millis(500), sockets.recv()).await;
    assert!(opened.is_err(), "it opened the live connection");
}

#[tokio::test]
async fn an_account_that_needs_a_sign_in_keeps_its_tools_and_a_call_brings_it_back() {
    let mut expired = account("chat", "chat", "send");
    expired["state"] = json!("needs_login");
    let web = router(vec![with_account("chat__send", expired)]).await;
    web.state().tools_after_call = Some(vec![account_tool("chat", "send")]);
    let (mut runtime, _folder) = runtime_with(vec![router_server("hub", &web)], &["hub"]).await;
    set_rule(&mut runtime, "chat", "send", Rule::Allow);
    let has_state = |state: AccountState| {
        move |listed: &[ServerStatus]| {
            let account = listed.first().and_then(|status| status.account.as_ref());
            account.is_some_and(|account| account.state == state)
        }
    };
    accounts(&mut runtime, "hub", has_state(AccountState::NeedsLogin)).await;
    let names = runtime.list_tools().await;
    let name = named(&names, "chat", "send").to_owned();

    let (text, failed) = runtime.call(&name).await;

    assert_eq!((text.as_str(), failed), ("chat__send ran", false));
    accounts(&mut runtime, "hub", has_state(AccountState::Connected)).await;
}

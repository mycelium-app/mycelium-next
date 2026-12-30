#![allow(clippy::unwrap_used)]

mod common;

use axum::http::{HeaderMap, StatusCode, header};
use common::{
    Runtime, http_server, http_settings, server_id,
    web::{WebServer, tool},
};
use runtime_protocol::{
    mcp::{McpServer, RegisteredClient, Reply, Request, Secret, ServerState, ServerStatus, ToMcp},
    settings::Rule,
};
use serde_json::Value;
use tokio::sync::mpsc;
use url::Url;

const RETURN_ADDRESS: &str = "http://127.0.0.1:4100/signed-in";

struct Setup {
    runtime: Runtime,
    web: WebServer,
    server: McpServer,
    folder: tempfile::TempDir,
}

impl Setup {
    /// A server that nobody has signed in to.
    async fn new() -> Self {
        Self::with(|_, _| {}).await
    }

    async fn with(change: impl Fn(&WebServer, &mut McpServer)) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let web = WebServer::start(vec![tool("read")]).await;
        web.state().tokens = Some(Vec::new());
        let mut server = http_server("docs", &web.mcp_address());
        change(&web, &mut server);
        let runtime = start(&folder, &server).await;
        let mut setup = Self {
            runtime,
            web,
            server,
            folder,
        };
        setup.needs_login().await;
        setup
    }

    async fn needs_login(&mut self) {
        let is_missing = |state: &ServerState| *state == ServerState::NeedsLogin;
        self.runtime.status("docs", is_missing).await;
    }

    async fn start_sign_in(&mut self, more: &[&str]) -> Result<Url, String> {
        match self.ask_to_sign_in(more).await? {
            Reply::SignInStarted { address } => Ok(address.parse().unwrap()),
            other => panic!("{other:?}"),
        }
    }

    async fn ask_to_sign_in(&mut self, more: &[&str]) -> Result<Reply, String> {
        let request = Request::StartSignIn {
            server: server_id("docs"),
            return_address: RETURN_ADDRESS.to_owned(),
            more_permissions: more
                .iter()
                .map(|&permission| permission.to_owned())
                .collect(),
            sign_in_for: None,
        };
        self.runtime.request(request).await
    }

    /// Plays the browser: where it ends after the person agreed.
    fn agree(&self, opened: &Url) -> Url {
        self.web.state().code_challenge = value(opened, "code_challenge");
        let mut returned: Url = RETURN_ADDRESS.parse().unwrap();
        returned
            .query_pairs_mut()
            .append_pair("code", "good-code")
            .append_pair("state", &value(opened, "state"))
            .append_pair("iss", &self.web.address);
        returned
    }

    async fn finish(&mut self, returned_to: &str) -> Result<Reply, String> {
        let request = Request::FinishSignIn {
            server: server_id("docs"),
            returned_to: Secret::new(returned_to),
        };
        self.runtime.request(request).await
    }

    async fn sign_in(&mut self) {
        let opened = self.start_sign_in(&[]).await.unwrap();
        let returned = self.agree(&opened);
        assert_eq!(self.finish(returned.as_str()).await, Ok(Reply::Done));
        self.runtime.ready("docs").await;
    }
}

async fn start(folder: &tempfile::TempDir, server: &McpServer) -> Runtime {
    let servers = vec![server.clone()];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime
}

fn value(url: &Url, name: &str) -> String {
    let mut pairs = url.query_pairs();
    let found = pairs.find(|(key, _)| key == name);
    found
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

#[tokio::test]
async fn a_login_is_saved_used_and_still_works_after_a_restart() {
    let mut setup = Setup::new().await;
    let opened = setup.start_sign_in(&[]).await.unwrap();
    assert_eq!(value(&opened, "code_challenge_method"), "S256");
    assert_eq!(value(&opened, "resource"), setup.web.mcp_address());
    assert_eq!(value(&opened, "scope"), "read");
    let returned = setup.agree(&opened);
    let pasted = format!("  {returned}\n");
    assert_eq!(setup.finish(&pasted).await, Ok(Reply::Done));
    setup.runtime.ready("docs").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");

    let saved = setup.runtime.ledger.login.clone();
    assert!(saved.is_some());
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = saved;
    let mut runtime = start(&setup.folder, &setup.server).await;
    runtime.ready("docs").await;
    assert_eq!(runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn a_login_is_for_the_address_that_the_host_named_also_after_a_restart() {
    let mut setup = Setup::with(|web, server| {
        web.state().names = Some(web.mcp_address());
        http_settings(server).address = Secret::new(web.address.clone());
    })
    .await;
    setup.web.state().token_lasts = 0;
    let opened = setup.start_sign_in(&[]).await.unwrap();
    assert_eq!(value(&opened, "resource"), setup.web.mcp_address());
    let returned = setup.agree(&opened);
    assert_eq!(setup.finish(returned.as_str()).await, Ok(Reply::Done));
    setup.runtime.ready("docs").await;

    let saved = setup.runtime.ledger.login.clone();
    setup.runtime.stop().await;
    setup.web.state().token_requests.clear();
    http_settings(&mut setup.server).login = saved.clone();
    let servers = vec![setup.server.clone()];
    let mut runtime = Runtime::start(&setup.folder.path().join("calls.db"), servers).await;
    runtime.ledger.login = saved;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;

    runtime.ready("docs").await;

    assert_eq!(runtime.call("docs__read").await.0, "read ran");
    let requests = setup.web.state().token_requests.clone();
    assert!(!requests.is_empty());
    let resource = ("resource".to_owned(), setup.web.mcp_address());
    assert!(requests.iter().all(|request| request.contains(&resource)));
}

#[tokio::test]
async fn a_login_never_reaches_another_address_of_the_same_host() {
    let mut setup = Setup::with(|web, server| {
        web.state().names = Some(web.mcp_address());
        http_settings(server).address = Secret::new(web.address.clone());
    })
    .await;
    setup.sign_in().await;
    let saved = setup.runtime.ledger.login.clone();
    setup.runtime.stop().await;
    setup.web.state().proxy_answers = Some(StatusCode::NOT_FOUND);
    setup.web.state().root_answers = None;
    setup.web.state().sent_to_root.clear();
    http_settings(&mut setup.server).login = saved.clone();

    setup.runtime = start(&setup.folder, &setup.server).await;
    setup.runtime.ledger.login = saved.clone();
    setup.needs_login().await;

    let sent = setup.web.state().sent_to_root.clone();
    assert!(!sent.is_empty());
    let has_login = |headers: &HeaderMap| headers.contains_key(header::AUTHORIZATION);
    assert!(!sent.iter().any(has_login));
    assert_eq!(setup.runtime.ledger.login, saved);

    setup.web.state().proxy_answers = None;
    setup.runtime.ready("docs").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn a_sign_in_can_finish_while_the_server_is_unreachable() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    let opened = setup.start_sign_in(&[]).await.unwrap();
    let returned = setup.agree(&opened);
    setup.web.state().proxy_answers = Some(StatusCode::SERVICE_UNAVAILABLE);
    setup.runtime.call("docs__read").await;
    let is_unreachable = |state: &ServerState| matches!(state, ServerState::Unreachable(_));
    setup.runtime.status("docs", is_unreachable).await;

    assert_eq!(setup.finish(returned.as_str()).await, Ok(Reply::Done));

    setup.web.state().proxy_answers = None;
    setup.runtime.ready("docs").await;
}

#[tokio::test]
async fn a_login_is_kept_while_every_address_of_the_host_answers_with_an_error() {
    for status in [StatusCode::BAD_GATEWAY, StatusCode::NOT_FOUND] {
        let mut setup = Setup::new().await;
        setup.sign_in().await;
        setup.runtime.call_until_it_works("docs__read").await;
        let saved = setup.runtime.ledger.login.clone();
        let from = setup.runtime.written.len();
        let (told, mut paths) = mpsc::unbounded_channel();
        setup.web.state().outage = Some((status, told));
        assert!(setup.runtime.call("docs__read").await.1);
        for _ in 0..3 {
            while paths.recv().await.unwrap() != "/.well-known/oauth-protected-resource/mcp" {}
        }

        setup.web.state().outage = None;
        setup.runtime.call_until_it_works("docs__read").await;

        let told = setup.runtime.told_since(from, "docs");
        let has_login = |status: &ServerStatus| status.state != ServerState::NeedsLogin;
        assert!(told.iter().all(has_login), "{status}: {told:#?}");
        assert_eq!(setup.runtime.ledger.login, saved);
    }
}

#[tokio::test]
async fn a_login_is_not_used_once_the_server_names_another_sign_in_service() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    let saved = setup.runtime.ledger.login.clone().unwrap();
    setup.runtime.stop().await;
    let mut login: Value = serde_json::from_str(saved.expose()).unwrap();
    login["credentials"]["issuer"] = "https://auth.example.com".into();
    http_settings(&mut setup.server).login = Some(Secret::new(login.to_string()));
    let from = setup.web.state().sent_to_mcp.len();

    let mut runtime = start(&setup.folder, &setup.server).await;
    runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;

    let sent = setup.web.state().sent_to_mcp[from..].to_vec();
    assert!(sent.iter().all(String::is_empty), "{sent:?}");
}

#[tokio::test]
async fn a_login_saved_without_an_address_is_for_the_one_entered() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    let saved = setup.runtime.ledger.login.clone().unwrap();
    setup.runtime.stop().await;
    let mut login: Value = serde_json::from_str(saved.expose()).unwrap();
    assert!(login.as_object_mut().unwrap().remove("address").is_some());
    http_settings(&mut setup.server).login = Some(Secret::new(login.to_string()));

    let mut runtime = start(&setup.folder, &setup.server).await;

    runtime.ready("docs").await;
}

#[tokio::test]
async fn nobody_signs_in_where_no_mcp_server_was_found() {
    for status in [StatusCode::NOT_FOUND, StatusCode::BAD_REQUEST] {
        let folder = tempfile::tempdir().unwrap();
        let web = WebServer::start(vec![tool("read")]).await;
        web.state().root_answers = Some(status);
        let server = http_server("docs", &web.address);
        let runtime = start(&folder, &server).await;
        let mut setup = Setup {
            runtime,
            web,
            server,
            folder,
        };

        let refused = setup.start_sign_in(&[]).await.unwrap_err();
        assert!(refused.contains("cannot connect"), "{refused}");
        assert!(setup.finish(RETURN_ADDRESS).await.is_err());
        assert!(setup.web.state().token_requests.is_empty());
    }
}

#[tokio::test]
async fn a_return_that_does_not_belong_to_the_sign_in_is_refused() {
    let mut setup = Setup::new().await;
    let opened = setup.start_sign_in(&[]).await.unwrap();
    let good = setup.agree(&opened);

    let other_state = good.as_str().replace(&value(&opened, "state"), "other");
    let issuer: String =
        url::form_urlencoded::byte_serialize(setup.web.address.as_bytes()).collect();
    let other_issuer = good.as_str().replace(&issuer, "https%3A%2F%2Fexample.com");
    let no_issuer = good.as_str().replace(&format!("&iss={issuer}"), "");
    let other_place = good.as_str().replace("/signed-in?", "/signed-in-too?");
    let refused = format!("{RETURN_ADDRESS}?error=access_denied");
    for bad in [
        &other_state,
        &other_issuer,
        &no_issuer,
        &other_place,
        &refused,
        "good-code",
    ] {
        assert_ne!(bad, good.as_str());
        assert!(setup.finish(bad).await.is_err(), "{bad}");
    }

    assert!(setup.web.state().token_requests.is_empty());
    assert_eq!(setup.finish(good.as_str()).await, Ok(Reply::Done));
}

#[tokio::test]
async fn a_sign_in_ends_when_the_person_entered_another_address() {
    let mut setup = Setup::new().await;
    let opened = setup.start_sign_in(&[]).await.unwrap();
    let returned = setup.agree(&opened);
    setup.runtime.ledger.new_address = Some(Secret::new("https://two.example.com/mcp"));

    let error = setup.finish(returned.as_str()).await.unwrap_err();

    assert!(error.contains("the address was changed"), "{error}");
    assert!(setup.web.state().token_requests.is_empty());
    assert_eq!(setup.runtime.ledger.login, None);
}

#[tokio::test]
async fn an_expired_login_is_refreshed_once_and_saved_before_it_is_used() {
    let mut setup = Setup::new().await;
    setup.web.state().token_lasts = 0;
    setup.sign_in().await;
    setup.web.state().token_lasts = 3600;
    setup.web.state().tokens = Some(Vec::new());
    setup.runtime.ledger.refuses_saving = true;

    let (text, is_error) = setup.runtime.call("docs__read").await;
    assert!(is_error && text.contains("no quorum"), "{text}");
    assert!(setup.web.state().ran.is_empty());

    setup.runtime.ledger.refuses_saving = false;
    let refreshed_before = setup.web.state().issued;
    setup.runtime.call_until_it_works("docs__read").await;
    assert_eq!(setup.web.state().issued, refreshed_before);
    assert!(setup.runtime.ledger.times_locked > 0);
    assert_eq!(setup.runtime.ledger.locked_by, None);
    let saved = setup.runtime.ledger.login.clone().unwrap();
    let newest = setup.web.state().refresh_token.clone();
    assert!(saved.expose().contains(&newest));
}

#[tokio::test]
async fn calls_at_the_same_time_take_turns_to_refresh() {
    let mut setup = Setup::new().await;
    setup.web.state().token_lasts = 0;
    setup.sign_in().await;

    let mut calls = Vec::new();
    for _ in 0..3 {
        calls.push(setup.runtime.begin_call("docs__read").await);
    }

    for call in calls {
        assert_eq!(setup.runtime.finish_call(call).await.0, "read ran");
    }
}

#[tokio::test]
async fn a_login_that_no_longer_works_is_reported_and_can_be_replaced() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    setup.web.state().tokens = Some(Vec::new());
    setup.web.state().refresh_token = "revoked".to_owned();

    let (text, is_error) = setup.runtime.call("docs__read").await;
    assert!(is_error && text.contains("sign in"), "{text}");
    setup.needs_login().await;
    let (text, _) = setup.runtime.call("docs__read").await;
    assert!(text.contains("sign in"), "{text}");
    assert_eq!(setup.runtime.list_tools().await, ["docs__read"]);

    setup.sign_in().await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn calls_that_wait_for_a_connection_use_the_login_that_replaced_theirs() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    setup.web.state().holds_handshakes = true;
    let handshake_held = setup.web.state().handshake_held.clone();
    let first = setup.runtime.begin_call("docs__read").await;
    let second = setup.runtime.begin_call("docs__read").await;
    tokio::select! {
        () = handshake_held.notified() => {}
        () = setup.runtime.wait_for(|_| None) => {}
    }

    setup.web.state().holds_handshakes = false;
    setup.sign_in().await;

    assert_eq!(setup.runtime.finish_call(first).await.0, "read ran");
    assert_eq!(setup.runtime.finish_call(second).await.0, "read ran");
}

#[tokio::test]
async fn a_login_from_another_node_is_taken_over() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    let saved = setup.runtime.ledger.login.clone();
    let mut signed_out = start(&setup.folder, &setup.server).await;
    let is_missing = |state: &ServerState| *state == ServerState::NeedsLogin;
    signed_out.status("docs", is_missing).await;

    http_settings(&mut setup.server).login = saved;
    let servers = vec![setup.server.clone()];
    signed_out.send(ToMcp::Servers(servers)).await;

    signed_out.ready("docs").await;
    assert_eq!(signed_out.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn permissions_grow_only_when_the_person_agrees() {
    let mut setup = Setup::new().await;
    setup.sign_in().await;
    setup.web.state().needs_permission = Some("write".to_owned());

    let (text, is_error) = setup.runtime.call("docs__read").await;
    assert!(is_error && text.contains("write"), "{text}");
    let lacks_write = |state: &ServerState| {
        *state
            == ServerState::NeedsPermissions {
                permissions: vec!["write".to_owned()],
                tool: Some("read".to_owned()),
            }
    };
    setup.runtime.status("docs", lacks_write).await;
    assert_eq!(setup.web.state().issued, 1);

    let opened = setup.start_sign_in(&["write"]).await.unwrap();
    assert_eq!(value(&opened, "scope"), "read write");
    setup.web.state().granted = "read write".to_owned();
    let returned = setup.agree(&opened);
    setup.finish(returned.as_str()).await.unwrap();
    setup.runtime.ready("docs").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn a_client_the_person_registered_is_used_with_its_secret() {
    let mut setup = Setup::with(|_, server| {
        http_settings(server).client = Some(RegisteredClient {
            client_id: "by-hand".to_owned(),
            client_secret: Some(Secret::new("client-secret")),
        });
    })
    .await;
    setup.web.state().registers_clients = false;
    setup.web.state().client_secret = Some("client-secret".to_owned());

    let opened = setup.start_sign_in(&[]).await.unwrap();
    assert_eq!(value(&opened, "client_id"), "by-hand");
    let returned = setup.agree(&opened);
    setup.finish(returned.as_str()).await.unwrap();
    setup.runtime.ready("docs").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");

    setup.web.state().tokens = Some(Vec::new());
    setup.runtime.call_until_it_works("docs__read").await;
    let requests = setup.web.state().token_requests.clone();
    let refresh = requests.last().unwrap();
    assert!(refresh.contains(&("grant_type".to_owned(), "refresh_token".to_owned())));
    assert!(refresh.contains(&("client_secret".to_owned(), "client-secret".to_owned())));
}

#[tokio::test]
async fn a_server_without_registration_asks_the_person_to_register_runtime() {
    let mut setup = Setup::new().await;
    let needs_client = Ok(Reply::NeedsClient {
        return_address: RETURN_ADDRESS.to_owned(),
    });

    setup.web.state().registration_fails = Some(StatusCode::FORBIDDEN);
    assert_eq!(setup.ask_to_sign_in(&[]).await, needs_client);

    setup.web.state().registers_clients = false;
    assert_eq!(setup.ask_to_sign_in(&[]).await, needs_client);
}

#[tokio::test]
async fn a_registration_that_is_out_of_order_does_not_ask_for_a_client() {
    let mut setup = Setup::new().await;
    setup.web.state().registration_fails = Some(StatusCode::SERVICE_UNAVAILABLE);

    let error = setup.ask_to_sign_in(&[]).await.unwrap_err();
    assert!(error.contains("503"), "{error}");

    setup.web.state().registration_fails = None;
    setup.sign_in().await;
}

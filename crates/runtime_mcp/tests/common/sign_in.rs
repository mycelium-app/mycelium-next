//! A server that offers one sign-in for all groups, and Runtime signing in to it.

use runtime_protocol::mcp::{
    EarlierLogin, FromMcp, McpServer, NetworkKey, Question, Reply, Request, Secret, ServerState,
    SignInFor, ToMcp,
};
use runtime_protocol::settings::Rule;
use serde_json::{Value, json};
use url::Url;

use super::{
    NETWORK, Runtime, http_server, http_settings, server_id,
    web::{WebServer, tool},
};

pub const RETURN_ADDRESS: &str = "http://127.0.0.1:4100/signed-in";
pub const REMOVED_AT: &str = "Settings, Connected apps";
pub const FOR_NETWORK: Option<SignInFor> = Some(SignInFor::Network);
pub const FOR_NO_GROUP: Option<SignInFor> = Some(SignInFor::Group(None));

pub struct Setup {
    pub runtime: Runtime,
    pub web: WebServer,
    pub server: McpServer,
    pub folder: tempfile::TempDir,
}

/// A server that offers one sign-in for all groups.
pub async fn person_server() -> WebServer {
    let web = WebServer::start(vec![tool("read")]).await;
    let mut state = web.state();
    state.tokens = Some(Vec::new());
    state.offers = vec!["mycelium/instructions", "mycelium/person"];
    state.person = Some(json!({
        "api": "com.example.notes",
        "client_id": "runtime",
        "deletes_matches": true,
        "removed_at": REMOVED_AT,
    }));
    state.extensions = json!({
        "mycelium/instructions": {
            "addresses": { "groups": "/given/groups", "live": "/given/live" },
        },
        "mycelium/person": {
            "addresses": {
                "api": "/api",
                "live": "/api/live",
                "match_groups": "/settings/groups",
            },
        },
    });
    state.gives_network_token = true;
    state.ends_older_tokens = true;
    drop(state);
    web
}

pub fn server_at(web: &WebServer) -> McpServer {
    let mut server = http_server("docs", &web.mcp_address());
    http_settings(&mut server).network = Some(NetworkKey {
        network: NETWORK.to_owned(),
        public_key: "synthetic-public-key".to_owned(),
    });
    server
}

/// Runtime with a ledger that holds what `server` was given.
pub async fn start(folder: &tempfile::TempDir, server: &McpServer) -> Runtime {
    start_with(folder, server, &[]).await
}

/// [`start`] with arguments for the program.
pub async fn start_with(
    folder: &tempfile::TempDir,
    server: &McpServer,
    arguments: &[&str],
) -> Runtime {
    let mut settings = server.clone();
    let http = http_settings(&mut settings);
    let audit = folder.path().join("calls.db");
    let mut runtime = Runtime::start_program(&audit, Vec::new(), &[], arguments).await;
    runtime.ledger.login = http.login.clone();
    runtime.ledger.earlier_logins = http.earlier_logins.clone();
    runtime.ledger.publishes = Some(server.clone());
    runtime.send(ToMcp::Servers(vec![server.clone()])).await;
    runtime.rules.insert("read".to_owned(), Rule::Allow);
    runtime.open_chat().await;
    runtime
}

impl Setup {
    /// A server that nobody has signed in to.
    pub async fn new() -> Self {
        Self::with(|_, _| {}).await
    }

    pub async fn with(change: impl Fn(&WebServer, &mut McpServer)) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let web = person_server().await;
        let mut server = server_at(&web);
        change(&web, &mut server);
        let runtime = start(&folder, &server).await;
        Self {
            runtime,
            web,
            server,
            folder,
        }
    }

    /// A server with a token that a person entered by hand.
    pub async fn with_an_entered_token() -> Self {
        let mut setup = Self::with(|web, server| {
            web.state().tokens = Some(vec!["entered".to_owned()]);
            http_settings(server).token = Some(Secret::new("entered"));
        })
        .await;
        setup.runtime.ready("docs").await;
        setup
    }

    pub async fn request(&mut self, request: Request) -> Result<Reply, String> {
        self.runtime.request(request).await
    }

    pub async fn start_sign_in(&mut self, sign_in_for: Option<SignInFor>) -> Url {
        match self.request(start_request(sign_in_for)).await {
            Ok(Reply::SignInStarted { address }) => address.parse().unwrap(),
            other => panic!("{other:?}"),
        }
    }

    pub async fn sign_in(&mut self, sign_in_for: Option<SignInFor>) -> Result<Reply, String> {
        let request = self.finish_request(sign_in_for).await;
        self.request(request).await
    }

    /// Starts a sign-in, and returns the request that finishes it.
    pub async fn finish_request(&mut self, sign_in_for: Option<SignInFor>) -> Request {
        let opened = self.start_sign_in(sign_in_for).await;
        self.web.state().code_challenge = value(&opened, "code_challenge");
        let mut returned: Url = RETURN_ADDRESS.parse().unwrap();
        returned
            .query_pairs_mut()
            .append_pair("code", "good-code")
            .append_pair("state", &value(&opened, "state"))
            .append_pair("iss", &self.web.address);
        Request::FinishSignIn {
            server: server_id("docs"),
            returned_to: Secret::new(returned.as_str()),
        }
    }

    /// Signs in for all groups, and waits until what the server declares is saved.
    pub async fn signed_in(&mut self) {
        let signed_in = self.sign_in(FOR_NETWORK).await;
        assert_eq!(
            signed_in,
            Ok(Reply::SignedIn {
                kept_matches: false
            })
        );
        self.runtime.saved_with("/settings/groups").await;
    }

    pub async fn replace(&mut self, attempt: &str, replace: bool) -> Result<Reply, String> {
        let request = Request::ReplaceSignIn {
            server: server_id("docs"),
            attempt: attempt.to_owned(),
            replace,
        };
        self.request(request).await
    }

    pub async fn asked_to_replace(&mut self) -> String {
        match self.sign_in(FOR_NETWORK).await {
            Ok(Reply::AsksToReplace { attempt }) => attempt,
            other => panic!("{other:?}"),
        }
    }

    /// The state a sign-in for all groups leads to once its token for chats ended. A
    /// status from before the sign-in does not count.
    pub async fn chats_need_a_new_sign_in(&mut self) {
        self.runtime
            .status_where("docs", |status| {
                status.state == ServerState::NeedsLogin && status.signed_in_for == FOR_NETWORK
            })
            .await;
    }

    pub async fn end_sign_in(&mut self) -> Result<Reply, String> {
        let request = Request::EndSignIn {
            server: server_id("docs"),
        };
        self.request(request).await
    }

    pub fn saved(&self) -> Value {
        let login = self.runtime.ledger.login.as_ref().unwrap();
        serde_json::from_str(login.expose()).unwrap()
    }

    /// The tokens that were revoked, in order.
    pub fn revoked(&self) -> Vec<String> {
        revoked(&self.web)
    }

    pub fn assert_only_the_ledger_was_told_tokens(&self) {
        for line in &self.runtime.written {
            let message: FromMcp = serde_json::from_str(line).unwrap();
            let is_for_ledger = matches!(
                message,
                FromMcp::Ask {
                    question: Question::SaveLogin { .. } | Question::ForgetLogin { .. },
                    ..
                }
            );
            let has_token = line.contains("access-") || line.contains("network-");
            assert!(is_for_ledger || !has_token, "{line}");
        }
    }
}

pub fn start_request(sign_in_for: Option<SignInFor>) -> Request {
    Request::StartSignIn {
        server: server_id("docs"),
        return_address: RETURN_ADDRESS.to_owned(),
        more_permissions: Vec::new(),
        sign_in_for,
    }
}

pub fn value(url: &Url, name: &str) -> String {
    let mut pairs = url.query_pairs();
    let found = pairs.find(|(key, _)| key == name);
    found
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

pub fn revoked(web: &WebServer) -> Vec<String> {
    let revocations = web.state().revocations.clone();
    let tokens = revocations.into_iter().flatten();
    tokens
        .filter(|(name, _)| name == "token")
        .map(|(_, token)| token)
        .collect()
}

/// A sign-in at `other` to be ended, made from one that was saved.
pub fn entry_elsewhere(saved: &Value, other: &WebServer) -> EarlierLogin {
    let mut login = saved.clone();
    login["credentials"]["token_response"]["access_token"] = "network-elsewhere".into();
    login["address"] = other.mcp_address().into();
    login["revocation_endpoint"] = format!("{}/revoke", other.address).into();
    EarlierLogin {
        address: Secret::new(other.mcp_address()),
        login: Secret::new(login.to_string()),
    }
}

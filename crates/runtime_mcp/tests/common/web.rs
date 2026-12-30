//! A small MCP server over HTTP, with its own sign-in service.

use std::sync::{Arc, Mutex, MutexGuard};

use axum::{
    Form, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

#[derive(Clone)]
pub struct WebServer {
    pub address: String,
    state: Arc<Mutex<WebState>>,
    task: Arc<JoinHandle<()>>,
}

pub struct WebState {
    pub tools: Vec<Value>,
    /// Names of the tools that ran.
    pub ran: Vec<String>,
    /// The parameters of each call.
    pub calls: Vec<Value>,
    pub handshakes: u32,
    /// `/old` is an MCP server too, instead of redirecting to `/mcp`.
    pub is_back_at_old: bool,
    /// The headers of the newest request.
    pub headers: HeaderMap,
    /// Requests need one of these. `None` lets everyone in.
    pub tokens: Option<Vec<String>>,
    /// Calls need a login with this permission.
    pub needs_permission: Option<String>,
    pub granted: String,
    /// Where the host says its MCP server is.
    pub names: Option<String>,
    /// What the host's own address answers. `None` makes it an MCP server.
    pub root_answers: Option<StatusCode>,
    /// The headers of every request to the host's own address.
    pub sent_to_root: Vec<HeaderMap>,
    /// What a proxy answers while the MCP server behind it is down.
    pub proxy_answers: Option<StatusCode>,
    /// The extensions that it names to everyone.
    pub offers: Vec<&'static str>,
    pub registers_clients: bool,
    /// What the registration answers instead of a client.
    pub registration_fails: Option<StatusCode>,
    pub client_secret: Option<String>,
    /// How long the next access tokens last, in seconds.
    pub token_lasts: u64,
    /// Works once. The next refresh returns another.
    pub refresh_token: String,
    pub issued: u32,
    /// From the address the person opened.
    pub code_challenge: String,
    pub token_requests: Vec<Vec<(String, String)>>,
    pub redirect_to: Option<String>,
    pub cancelled: u32,
    pub holds_handshakes: bool,
    /// Told of each handshake that gets no answer.
    pub handshake_held: Arc<Notify>,
}

pub fn tool(name: &str) -> Value {
    json!({
        "name": name,
        "title": format!("Title of {name}"),
        "description": "Made for tests",
        "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } } },
    })
}

impl WebServer {
    pub async fn start(tools: Vec<Value>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        Self::start_on(listener, tools).await
    }

    pub async fn start_on(listener: TcpListener, tools: Vec<Value>) -> Self {
        let address = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(WebState {
            tools,
            ran: Vec::new(),
            calls: Vec::new(),
            handshakes: 0,
            is_back_at_old: false,
            headers: HeaderMap::new(),
            tokens: None,
            needs_permission: None,
            granted: "read".to_owned(),
            names: None,
            root_answers: Some(StatusCode::NOT_FOUND),
            sent_to_root: Vec::new(),
            proxy_answers: None,
            offers: Vec::new(),
            registers_clients: true,
            registration_fails: None,
            client_secret: None,
            token_lasts: 3600,
            refresh_token: String::new(),
            issued: 0,
            code_challenge: String::new(),
            token_requests: Vec::new(),
            redirect_to: None,
            cancelled: 0,
            holds_handshakes: false,
            handshake_held: Arc::default(),
        }));
        let shared = Shared {
            address: address.clone(),
            state: Arc::clone(&state),
        };
        let app = Router::new()
            .route("/", post(root))
            .route("/mcp", post(mcp))
            .route("/old", post(moved))
            .route("/.well-known/oauth-protected-resource/mcp", get(resource))
            .route("/.well-known/oauth-protected-resource", get(named))
            .route("/.well-known/oauth-authorization-server", get(service))
            .route("/register", post(register))
            .route("/token", post(token))
            .with_state(shared);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            address,
            state,
            task: Arc::new(task),
        }
    }

    pub fn mcp_address(&self) -> String {
        format!("{}/mcp", self.address)
    }

    pub fn state(&self) -> MutexGuard<'_, WebState> {
        self.state.lock().unwrap()
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct Shared {
    address: String,
    state: Arc<Mutex<WebState>>,
}

async fn root(State(shared): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let answer = {
        let mut state = shared.state.lock().unwrap();
        state.sent_to_root.push(headers.clone());
        state.root_answers
    };
    if let Some(status) = answer {
        return (status, [(header::LOCATION, "/welcome")]).into_response();
    }

    match respond(&shared, headers, &body) {
        Some(response) => response,
        None => std::future::pending().await,
    }
}

async fn moved(shared: State<Shared>, headers: HeaderMap, body: String) -> Response {
    let is_back = shared.state.lock().unwrap().is_back_at_old;
    if is_back {
        return mcp(shared, headers, body).await;
    }

    let location = [(header::LOCATION, "/mcp")];
    (StatusCode::PERMANENT_REDIRECT, location).into_response()
}

async fn mcp(State(shared): State<Shared>, headers: HeaderMap, body: String) -> Response {
    let proxy_answers = shared.state.lock().unwrap().proxy_answers;
    if let Some(status) = proxy_answers {
        return status.into_response();
    }

    match respond(&shared, headers, &body) {
        Some(response) => response,
        None => std::future::pending().await,
    }
}

/// `None` never answers.
fn respond(shared: &Shared, headers: HeaderMap, body: &str) -> Option<Response> {
    let message: Value = serde_json::from_str(body).unwrap();
    let mut state = shared.state.lock().unwrap();
    state.headers = headers.clone();
    if let Some(to) = &state.redirect_to {
        let location = [(header::LOCATION, to.clone())];
        return Some((StatusCode::TEMPORARY_REDIRECT, location).into_response());
    }

    if let Some(tokens) = &state.tokens {
        let sent = headers.get(header::AUTHORIZATION);
        let sent = sent
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if !tokens.iter().any(|token| sent == format!("Bearer {token}")) {
            let challenge = format!(
                "Bearer resource_metadata=\"{}/.well-known/oauth-protected-resource/mcp\", scope=\"read\"",
                shared.address
            );
            let refused = (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, challenge)],
            );
            return Some(refused.into_response());
        }
    }

    let id = message["id"].clone();
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" if state.holds_handshakes => {
            state.handshake_held.notify_one();
            return None;
        }
        "initialize" => {
            state.handshakes += 1;
            json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "test", "version": "1" },
            })
        }
        "tools/list" => json!({ "tools": state.tools }),
        "tools/call" => {
            let lacking = state.needs_permission.clone();
            if let Some(permission) = lacking.filter(|needed| !state.granted.contains(needed)) {
                let challenge =
                    format!("Bearer error=\"insufficient_scope\", scope=\"{permission}\"");
                let refused = (
                    StatusCode::FORBIDDEN,
                    [(header::WWW_AUTHENTICATE, challenge)],
                );
                return Some(refused.into_response());
            }

            let name = message["params"]["name"].as_str().unwrap().to_owned();
            state.ran.push(name.clone());
            state.calls.push(message["params"].clone());
            match name.as_str() {
                "never_ends" => return None,
                "breaks" => {
                    json!({ "content": [{ "type": "text", "text": "broken" }], "isError": true })
                }
                "acts_as_app" => json!({
                    "content": [{ "type": "text", "text": "asks" }],
                    "isError": true,
                    "_meta": { "mycelium/ask_first": true, "mycelium/note": "Read this" },
                }),
                _ => json!({ "content": [{ "type": "text", "text": format!("{name} ran") }] }),
            }
        }
        "notifications/cancelled" => {
            state.cancelled += 1;
            return Some(StatusCode::ACCEPTED.into_response());
        }
        _ if id.is_null() => return Some(StatusCode::ACCEPTED.into_response()),
        _ => {
            let error = json!({ "code": -32601, "message": "Method not found" });
            let response = Json(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
            return Some(response.into_response());
        }
    };
    let response = Json(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    Some(response.into_response())
}

async fn resource(State(shared): State<Shared>) -> Json<Value> {
    Json(json!({
        "resource": format!("{}/mcp", shared.address),
        "authorization_servers": [shared.address],
        "scopes_supported": ["read", "write"],
        "mycelium/extensions": shared.state.lock().unwrap().offers,
    }))
}

async fn named(State(shared): State<Shared>) -> Response {
    match &shared.state.lock().unwrap().names {
        Some(resource) => Json(json!({
            "resource": resource,
            "authorization_servers": [shared.address],
            "scopes_supported": ["read", "write"],
        }))
        .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn service(State(shared): State<Shared>) -> Json<Value> {
    let address = &shared.address;
    let mut metadata = json!({
        "issuer": address,
        "authorization_endpoint": format!("{address}/authorize"),
        "token_endpoint": format!("{address}/token"),
        "response_types_supported": ["code"],
        "code_challenge_methods_supported": ["S256"],
        "authorization_response_iss_parameter_supported": true,
        "token_endpoint_auth_methods_supported": ["client_secret_post", "none"],
    });
    if shared.state.lock().unwrap().registers_clients {
        metadata["registration_endpoint"] = format!("{address}/register").into();
    }

    Json(metadata)
}

async fn register(State(shared): State<Shared>, Json(request): Json<Value>) -> Response {
    let state = shared.state.lock().unwrap();
    if let Some(status) = state.registration_fails {
        return status.into_response();
    }

    let mut client = request;
    client["client_id"] = "registered".into();
    if let Some(secret) = &state.client_secret {
        client["client_secret"] = secret.as_str().into();
    }

    (StatusCode::CREATED, Json(client)).into_response()
}

async fn token(State(shared): State<Shared>, Form(form): Form<Vec<(String, String)>>) -> Response {
    let mut state = shared.state.lock().unwrap();
    let field = |name: &str| {
        let found = form.iter().find(|(key, _)| key == name);
        found.map(|(_, value)| value.clone()).unwrap_or_default()
    };
    let is_good = match field("grant_type").as_str() {
        "authorization_code" => {
            let made = URL_SAFE_NO_PAD.encode(Sha256::digest(field("code_verifier")));
            made == state.code_challenge && field("code") == "good-code"
        }
        "refresh_token" => field("refresh_token") == state.refresh_token,
        _ => false,
    };
    let is_for_this_server = field("resource") == format!("{}/mcp", shared.address);
    let has_secret = state
        .client_secret
        .as_ref()
        .is_none_or(|secret| *secret == field("client_secret"));
    state.token_requests.push(form);
    if !is_good || !is_for_this_server || !has_secret {
        let error = json!({ "error": "invalid_grant" });
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }

    state.issued += 1;
    let access_token = format!("access-{}", state.issued);
    state.refresh_token = format!("refresh-{}", state.issued);
    let tokens = state.tokens.get_or_insert_default();
    tokens.push(access_token.clone());
    Json(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": state.token_lasts,
        "refresh_token": state.refresh_token,
        "scope": state.granted,
    }))
    .into_response()
}

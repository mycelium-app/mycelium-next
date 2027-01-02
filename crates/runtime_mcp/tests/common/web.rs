//! A small MCP server over HTTP, with its own sign-in service.

use std::{
    collections::VecDeque,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
};

use axum::{
    Form, Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{any, get, post, put},
    serve::Listener,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures::StreamExt;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Notify, mpsc, oneshot},
    task::{JoinHandle, JoinSet, yield_now},
};
use tokio_websockets::{ServerBuilder, WebSocketStream};

const LIVE_REQUEST: &[u8] = b"GET /given/live ";
const API_LIVE_REQUEST: &[u8] = b"GET /api/live ";
const ROUTER_LIVE_REQUEST: &[u8] = b"GET /api/live/runtime ";
/// The size of the answer of `/api/big`.
pub const BIG: usize = 3 * 128 * 1024;

/// The `Authorization` of a socket for instructions, and the socket.
pub type LiveSocket = (String, WebSocketStream<TcpStream>);

/// A request that reached the web API.
pub struct ApiRequest {
    pub method: String,
    /// The path and query.
    pub path: String,
    pub headers: HeaderMap,
    /// What arrived of the body, and whether that is all of it.
    pub body: oneshot::Receiver<(Vec<u8>, bool)>,
}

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
    pub call_headers: Vec<HeaderMap>,
    pub handshakes: u32,
    /// `/old` is an MCP server too, instead of redirecting to `/mcp`.
    pub is_back_at_old: bool,
    /// The headers of the newest request.
    pub headers: HeaderMap,
    /// Requests need one of these. `None` lets everyone in.
    pub tokens: Option<Vec<String>>,
    /// What the next call makes of the tools. Its answer says that the list changed.
    pub tools_after_call: Option<Vec<Value>>,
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
    /// What every address answers while the whole host is down, and who is told the
    /// path of each request then.
    pub outage: Option<(StatusCode, mpsc::UnboundedSender<String>)>,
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
    /// Told to answer one that got none.
    pub handshake_released: Arc<Notify>,
    /// The extensions in its capabilities.
    pub extensions: Value,
    pub subscription_retry: Option<Arc<Notify>>,
    subscriptions: usize,
    /// It refuses every other version, and says which ones it speaks.
    pub speaks_only: Option<Vec<&'static str>>,
    /// What its description says about `mycelium/person`.
    pub person: Option<Value>,
    /// A code is exchanged for a token for agents too, which alone opens the MCP
    /// address.
    pub gives_network_token: bool,
    /// A sign-in ends the tokens of the one before, as for the same person.
    pub ends_older_tokens: bool,
    /// What a code is answered with instead of tokens.
    pub token_answer: Option<Value>,
    /// What the next refreshes are answered with, one for each, before a token.
    pub refresh_answers: VecDeque<StatusCode>,
    pub revokes_with: StatusCode,
    /// Whether the sign-in service names a place to revoke tokens.
    pub has_revocation: bool,
    /// The handshake and tool calls fail with an error that repeats the token.
    pub echoes_token: bool,
    pub revocations: Vec<Vec<(String, String)>>,
    /// The `Authorization` of each request to the MCP address.
    pub sent_to_mcp: Vec<String>,
    /// How many of the next handshakes get their connection closed.
    pub drops_handshakes: u32,
    pub sockets: Option<mpsc::UnboundedSender<LiveSocket>>,
    /// Told of each request to the web API.
    pub api_requests: Option<mpsc::UnboundedSender<ApiRequest>>,
    /// The web API and its socket answer 401.
    pub refuses_person: bool,
    /// The sockets of the web API.
    pub api_sockets: Option<mpsc::UnboundedSender<LiveSocket>>,
    /// The sockets where a router sends its mentions.
    pub router_sockets: Option<mpsc::UnboundedSender<LiveSocket>>,
    /// What the address of those sockets answers, one for each opening, until this is
    /// empty. `None` opens the socket.
    pub router_live_answers: VecDeque<StatusCode>,
    /// What the web API answers in place of opening a socket.
    pub socket_answers: Option<StatusCode>,
    /// Told the `Authorization` of each list of groups.
    pub groups_told: Option<mpsc::UnboundedSender<String>>,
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
            call_headers: Vec::new(),
            handshakes: 0,
            is_back_at_old: false,
            headers: HeaderMap::new(),
            tokens: None,
            tools_after_call: None,
            needs_permission: None,
            granted: "read".to_owned(),
            names: None,
            root_answers: Some(StatusCode::NOT_FOUND),
            sent_to_root: Vec::new(),
            proxy_answers: None,
            outage: None,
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
            handshake_released: Arc::default(),
            extensions: json!({}),
            subscription_retry: None,
            subscriptions: 0,
            speaks_only: None,
            person: None,
            gives_network_token: false,
            ends_older_tokens: false,
            token_answer: None,
            refresh_answers: VecDeque::new(),
            revokes_with: StatusCode::OK,
            has_revocation: true,
            echoes_token: false,
            revocations: Vec::new(),
            sent_to_mcp: Vec::new(),
            drops_handshakes: 0,
            sockets: None,
            groups_told: None,
            api_requests: None,
            refuses_person: false,
            api_sockets: None,
            router_sockets: None,
            router_live_answers: VecDeque::new(),
            socket_answers: None,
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
            .route("/revoke", post(revoke))
            .route("/given/groups", put(groups))
            .route("/api/", any(api))
            .route("/api/{*path}", any(api))
            .layer(middleware::from_fn_with_state(shared.clone(), while_up))
            .with_state(shared);
        let listener = WithSockets {
            listener,
            state: Arc::clone(&state),
            undecided: JoinSet::new(),
        };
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

    /// Stops, and returns once the port is closed.
    pub async fn close(&self) {
        self.stop();
        while !self.task.is_finished() {
            yield_now().await;
        }
    }
}

/// Takes the connections for sockets itself, and passes on all others.
struct WithSockets {
    listener: TcpListener,
    state: Arc<Mutex<WebState>>,
    /// Connections that have not yet said what they are for.
    undecided: JoinSet<(TcpStream, SocketAddr, bool)>,
}

impl Listener for WithSockets {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        loop {
            tokio::select! {
                accepted = self.listener.accept() => {
                    let (stream, from) = accepted.unwrap();
                    self.undecided.spawn(async move {
                        let is_for_a_socket = is_for_a_socket(&stream).await;
                        (stream, from, is_for_a_socket)
                    });
                }
                Some(decided) = self.undecided.join_next() => {
                    let (stream, from, is_for_a_socket) = decided.unwrap();
                    if !is_for_a_socket {
                        return (stream, from);
                    }

                    tokio::spawn(open_socket(stream, Arc::clone(&self.state)));
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

async fn while_up(State(shared): State<Shared>, request: Request, next: Next) -> Response {
    let outage = shared.state.lock().unwrap().outage.clone();
    match outage {
        Some((status, told)) => {
            let _ = told.send(request.uri().path().to_owned());
            status.into_response()
        }
        None => next.run(request).await,
    }
}

async fn is_for_a_socket(stream: &TcpStream) -> bool {
    let requests = [LIVE_REQUEST, API_LIVE_REQUEST, ROUTER_LIVE_REQUEST];
    let mut start = [0; ROUTER_LIVE_REQUEST.len()];
    loop {
        let Ok(read) = stream.peek(&mut start).await else {
            return false;
        };
        let start = &start[..read];
        if requests.iter().any(|request| start.starts_with(request)) {
            return true;
        }

        if read == 0 || !requests.iter().any(|request| request.starts_with(start)) {
            return false;
        }

        yield_now().await;
    }
}

async fn open_socket(stream: TcpStream, state: Arc<Mutex<WebState>>) {
    let mut head = [0; 4096];
    let read = stream.peek(&mut head).await.unwrap();
    let head = String::from_utf8_lossy(&head[..read]).into_owned();
    let sent = head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.to_owned())
    });
    let sent = sent.unwrap_or_default();
    let outage = state.lock().unwrap().outage.clone();
    if let Some((status, _)) = outage {
        return refuse(stream, status).await;
    }

    if head.as_bytes().starts_with(API_LIVE_REQUEST) {
        let (refused, sockets) = {
            let state = state.lock().unwrap();
            let refused = state
                .refuses_person
                .then_some(StatusCode::UNAUTHORIZED)
                .or(state.socket_answers);
            (refused, state.api_sockets.clone())
        };
        match refused {
            Some(status) => refuse(stream, status).await,
            None => accept(stream, sent, sockets).await,
        }

        return;
    }

    if head.as_bytes().starts_with(ROUTER_LIVE_REQUEST) {
        let (refused, sockets) = {
            let mut state = state.lock().unwrap();
            let refused = state.router_live_answers.pop_front();
            (refused, state.router_sockets.clone())
        };
        match refused {
            Some(status) => refuse(stream, status).await,
            None => accept(stream, sent, sockets).await,
        }

        return;
    }

    let (is_allowed, sockets) = {
        let state = state.lock().unwrap();
        (state.allows(&sent), state.sockets.clone())
    };
    if is_allowed {
        accept(stream, sent, sockets).await;
    } else {
        refuse(stream, StatusCode::UNAUTHORIZED).await;
    }
}

async fn refuse(mut stream: TcpStream, status: StatusCode) {
    let _ = stream.read(&mut [0; 4096]).await;
    let refused = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(refused.as_bytes()).await;
}

async fn accept(
    stream: TcpStream,
    sent: String,
    sockets: Option<mpsc::UnboundedSender<LiveSocket>>,
) {
    if let Ok((_, socket)) = ServerBuilder::new().accept(stream).await
        && let Some(sockets) = sockets
    {
        let _ = sockets.send((sent, socket));
    }
}

impl WebState {
    fn allows(&self, authorization: &str) -> bool {
        let is_sent = |token: &String| authorization == format!("Bearer {token}");
        self.tokens
            .as_ref()
            .is_none_or(|tokens| tokens.iter().any(is_sent))
    }
}

fn authorization(headers: &HeaderMap) -> String {
    let sent = headers.get(header::AUTHORIZATION);
    let sent = sent.and_then(|value| value.to_str().ok());
    sent.unwrap_or_default().to_owned()
}

async fn groups(State(shared): State<Shared>, headers: HeaderMap) -> StatusCode {
    let state = shared.state.lock().unwrap();
    let sent = authorization(&headers);
    if !state.allows(&sent) {
        return StatusCode::UNAUTHORIZED;
    }

    if let Some(told) = &state.groups_told {
        let _ = told.send(sent);
    }

    StatusCode::NO_CONTENT
}

async fn revoke(
    State(shared): State<Shared>,
    Form(form): Form<Vec<(String, String)>>,
) -> StatusCode {
    let mut state = shared.state.lock().unwrap();
    let token = form.iter().find(|(name, _)| name == "token");
    let token = token.map(|(_, value)| value.clone()).unwrap_or_default();
    state.revocations.push(form);
    if state.revokes_with == StatusCode::OK
        && let Some(tokens) = &mut state.tokens
    {
        let for_agents = token.replace("access-", "network-");
        tokens.retain(|kept| *kept != token && *kept != for_agents);
    }

    state.revokes_with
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

    let released = Arc::clone(&shared.state.lock().unwrap().handshake_released);
    loop {
        if let Some(response) = respond(&shared, headers.clone(), &body) {
            return response;
        }

        released.notified().await;
    }
}

/// `None` never answers.
fn respond(shared: &Shared, headers: HeaderMap, body: &str) -> Option<Response> {
    let message: Value = serde_json::from_str(body).unwrap();
    let mut state = shared.state.lock().unwrap();
    state.headers = headers.clone();
    state.sent_to_mcp.push(authorization(&headers));
    if state.drops_handshakes > 0 && message["method"] == "initialize" {
        state.drops_handshakes -= 1;
        drop(state);
        panic!("this connection is closed on purpose");
    }

    if let Some(to) = &state.redirect_to {
        let location = [(header::LOCATION, to.clone())];
        return Some((StatusCode::TEMPORARY_REDIRECT, location).into_response());
    }

    if !state.allows(&authorization(&headers)) {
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

    let id = message["id"].clone();
    let is_echoed = matches!(
        message["method"].as_str(),
        Some("initialize" | "tools/call")
    );
    if state.echoes_token && is_echoed {
        let text = format!("refused {}", authorization(&headers));
        let error = json!({ "code": -32000, "message": text });
        let response = Json(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        return Some(response.into_response());
    }

    if let Some(versions) = &state.speaks_only {
        let requested = match message["method"].as_str() {
            Some("server/discover") => json!("2026-07-28"),
            Some("initialize") => message["params"]["protocolVersion"].clone(),
            _ => Value::Null,
        };
        let is_spoken = versions.iter().any(|version| requested == *version);
        if !requested.is_null() && !is_spoken {
            let error = json!({
                "code": -32022, "message": "Unsupported protocol version",
                "data": { "supported": versions, "requested": requested },
            });
            let refused = Json(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
            return Some((StatusCode::BAD_REQUEST, refused).into_response());
        }
    }

    let result = match message["method"].as_str().unwrap_or_default() {
        "server/discover" if state.subscription_retry.is_some() => {
            state.handshakes += 1;
            json!({
                "resultType": "complete", "supportedVersions": ["2026-07-28"],
                "capabilities": { "tools": { "listChanged": true }, "extensions": state.extensions },
                "ttlMs": 0, "cacheScope": "private"
            })
        }
        "subscriptions/listen" if state.subscription_retry.is_some() => {
            state.subscriptions += 1;

            if state.subscriptions == 2 {
                state.subscription_retry.as_ref().unwrap().notify_one();
            }

            let error = json!({ "code": -32601, "message": "Method not found" });
            let response = Json(json!({ "jsonrpc": "2.0", "id": id, "error": error }));

            return Some(response.into_response());
        }
        "initialize" if state.holds_handshakes => {
            state.handshake_held.notify_one();
            return None;
        }
        "initialize" => {
            state.handshakes += 1;
            json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {}, "extensions": state.extensions },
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
            state.call_headers.push(headers);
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
    let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    let is_call = message["method"] == "tools/call";
    if let Some(tools) = state.tools_after_call.take_if(|_| is_call) {
        state.tools = tools;
        let changed = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
        let events = format!("data: {changed}\n\ndata: {response}\n\n");
        let headers = [(header::CONTENT_TYPE, "text/event-stream")];
        return Some((headers, events).into_response());
    }

    Some(Json(response).into_response())
}

async fn resource(State(shared): State<Shared>) -> Json<Value> {
    let state = shared.state.lock().unwrap();
    let mut description = json!({
        "resource": format!("{}/mcp", shared.address),
        "authorization_servers": [shared.address],
        "scopes_supported": ["read", "write"],
        "mycelium/extensions": state.offers,
    });
    if let Some(person) = &state.person {
        description["mycelium/person"] = person.clone();
    }

    Json(description)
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
    let state = shared.state.lock().unwrap();
    if state.registers_clients {
        metadata["registration_endpoint"] = format!("{address}/register").into();
    }

    if state.has_revocation {
        metadata["revocation_endpoint"] = format!("{address}/revoke").into();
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
    let is_refresh = field("grant_type") == "refresh_token";
    let failed = match is_refresh {
        true => state.refresh_answers.pop_front(),
        false => None,
    };
    state.token_requests.push(form);
    if let Some(status) = failed {
        return status.into_response();
    }

    if !is_good || !is_for_this_server || !has_secret {
        let error = json!({ "error": "invalid_grant" });
        return (StatusCode::BAD_REQUEST, Json(error)).into_response();
    }

    if let Some(answer) = &state.token_answer {
        return Json(answer.clone()).into_response();
    }

    state.issued += 1;
    let access_token = format!("access-{}", state.issued);
    let network_token = format!("network-{}", state.issued);
    state.refresh_token = format!("refresh-{}", state.issued);
    let mut answer = json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": state.token_lasts,
        "refresh_token": state.refresh_token,
        "scope": state.granted,
    });
    let opens_mcp = if state.gives_network_token {
        answer["network_token"] = network_token.clone().into();
        network_token
    } else {
        access_token
    };
    let ends_older_tokens = state.ends_older_tokens;
    let tokens = state.tokens.get_or_insert_default();
    if ends_older_tokens {
        tokens.clear();
    }

    tokens.push(opens_mcp);
    Json(answer).into_response()
}

/// The web API. What it does depends on the path.
async fn api(State(shared): State<Shared>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    let path = head
        .uri
        .path_and_query()
        .map_or_else(String::new, ToString::to_string);
    let (body_of, arrived) = oneshot::channel();
    let (is_refused, requests) = {
        let state = shared.state.lock().unwrap();
        (state.refuses_person, state.api_requests.clone())
    };
    if let Some(requests) = requests {
        let _ = requests.send(ApiRequest {
            method: head.method.to_string(),
            path,
            headers: head.headers,
            body: arrived,
        });
    }

    if head.uri.path() == "/api/stall" {
        let _unread = body;
        return std::future::pending().await;
    }

    let reading = tokio::spawn(async move {
        let mut parts = body.into_data_stream();
        let mut read = Vec::new();
        let mut is_complete = true;
        while let Some(part) = parts.next().await {
            let Ok(part) = part else {
                is_complete = false;
                break;
            };
            read.extend_from_slice(&part);
        }

        let _ = body_of.send((read, is_complete));
    });
    if head.uri.path() == "/api/early" {
        return (StatusCode::PAYLOAD_TOO_LARGE, "too large").into_response();
    }

    let _ = reading.await;
    if is_refused {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    match head.uri.path() {
        "/api/hold" => std::future::pending().await,
        "/api/big" => vec![b'a'; BIG].into_response(),
        "/api/moved" => (StatusCode::FOUND, [(header::LOCATION, "/elsewhere")]).into_response(),
        "/api/zipped" => ([(header::CONTENT_ENCODING, "gzip")], "zipped").into_response(),
        _ => ([(header::CONTENT_TYPE, "text/plain")], "ok").into_response(),
    }
}

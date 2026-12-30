//! A server that offers the tools of several accounts, and Runtime using it.

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use runtime_protocol::{
    id::{GroupId, McpServerId},
    mcp::{
        ForRouters, FromMcp, McpServer, NamedGroup, NetworkKey, Reply, Request, Secret,
        ServerStatus, SignInFor, ToMcp,
    },
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_websockets::WebSocketStream;
use url::Url;

use super::{
    Runtime, http_server, http_settings, server_id,
    sign_in::{RETURN_ADDRESS, value},
    web::{LiveSocket, WebServer, tool},
};

/// The network of the routers here.
pub const NETWORK: &str = "7d0c5b1e-3c43-4a7e-9a39-0b7a5f0e4d21";
/// The machines that reach them, as a person sees them.
pub const MACHINES: [&str; 2] = ["atlas", "orion"];

/// What a tool says about the account `id`, which is named `name`.
pub fn account(id: &str, name: &str, of_account: &str) -> Value {
    json!({
        "id": server_id(id).to_string(),
        "name": name,
        "tool": of_account,
        "service": "Garden Chat",
        "state": "connected",
    })
}

/// A tool of the account that is named like its ID, as the router offers it.
pub fn account_tool(id: &str, of_account: &str) -> Value {
    with_account(&format!("{id}__{of_account}"), account(id, id, of_account))
}

pub fn with_account(name: &str, account: Value) -> Value {
    let mut definition = tool(name);
    definition["_meta"] = json!({ "mycelium/account": account });
    definition
}

/// A server that declares that it is a router.
pub async fn router(tools: Vec<Value>) -> WebServer {
    let web = WebServer::start(tools).await;
    web.state().extensions = json!({
        "mycelium/router": {
            "addresses": { "page": "/", "live": "/api/live/runtime" },
        },
    });
    web
}

/// Runtime with these servers and an open chat, once the named ones are ready.
pub async fn runtime_with(servers: Vec<McpServer>, ready: &[&str]) -> (Runtime, tempfile::TempDir) {
    let folder = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    runtime.open_chat().await;
    for server in ready {
        runtime.ready(server).await;
    }

    (runtime, folder)
}

pub fn router_server(name: &str, web: &WebServer) -> McpServer {
    http_server(name, &web.mcp_address())
}

/// The next list of accounts of `router` that `pick` accepts.
pub async fn accounts(
    runtime: &mut Runtime,
    router: &str,
    pick: impl Fn(&[ServerStatus]) -> bool,
) -> Vec<ServerStatus> {
    runtime
        .wait_for(|message| match message {
            FromMcp::AccountsChanged {
                router: of,
                accounts,
            } if *of == server_id(router) && pick(accounts) => Some(accounts.clone()),
            _ => None,
        })
        .await
}

pub fn ids(accounts: &[ServerStatus]) -> Vec<McpServerId> {
    accounts.iter().map(|account| account.server).collect()
}

/// What agents call the tool of an account, among the names they were given.
pub fn named<'a>(names: &'a [String], account: &str, of_account: &str) -> &'a str {
    let found = names.iter().find(|name| {
        name.starts_with(&format!("{account}_")) && name.ends_with(&format!("__{of_account}"))
    });
    found.unwrap_or_else(|| panic!("no {of_account} of {account} in {names:?}"))
}

/// A router that needs a sign-in, and names itself before one.
pub async fn signing_router(tools: Vec<Value>) -> WebServer {
    let web = router(tools).await;
    let mut state = web.state();
    state.offers = vec!["mycelium/router"];
    state.tokens = Some(Vec::new());
    drop(state);
    web
}

/// As [`router_server`], with the network that a router's sign-in is for.
pub fn router_with_network(name: &str, web: &WebServer) -> McpServer {
    with_network(&router_server(name, web))
}

/// With the network that a sign-in for all groups is for.
pub fn with_network(server: &McpServer) -> McpServer {
    let mut server = server.clone();
    let settings = http_settings(&mut server);
    settings.network = Some(NetworkKey {
        network: NETWORK.to_owned(),
        public_key: "synthetic-public-key".to_owned(),
    });
    server
}

/// The sockets that the router sends its mentions to.
pub fn watch_sockets(web: &WebServer) -> mpsc::UnboundedReceiver<LiveSocket> {
    let (told, sockets) = mpsc::unbounded_channel();
    web.state().router_sockets = Some(told);

    sockets
}

/// Runtime with this one server, and a ledger that keeps its login.
pub async fn start(folder: &tempfile::TempDir, server: &McpServer) -> Runtime {
    let mut ledger_server = server.clone();
    let settings = http_settings(&mut ledger_server);
    let login = settings.login.clone();
    let earlier_logins = settings.earlier_logins.clone();
    let audit = folder.path().join("calls.db");
    let mut runtime = Runtime::start_program(&audit, Vec::new(), &[], &[]).await;
    runtime.ledger.login = login;
    runtime.ledger.earlier_logins = earlier_logins;
    runtime.ledger.publishes = Some(server.clone());
    runtime.send(ToMcp::Servers(vec![server.clone()])).await;
    runtime.open_chat().await;

    runtime
}

/// What this node tells `router`, with mentions off unless `mentions` says otherwise.
pub fn for_routers(router: &str, mentions: bool, groups: &[NamedGroup]) -> ForRouters {
    let machines: Vec<String> = MACHINES.iter().map(|name| (*name).to_owned()).collect();
    let named = BTreeMap::from([(server_id(router), machines)]);
    let mentions = match mentions {
        true => BTreeSet::from([server_id(router)]),
        false => BTreeSet::new(),
    };

    ForRouters {
        machines: named,
        groups: groups.to_vec(),
        mentions,
    }
}

pub async fn start_sign_in(
    runtime: &mut Runtime,
    router: &str,
    sign_in_for: Option<SignInFor>,
) -> Url {
    let request = Request::StartSignIn {
        server: server_id(router),
        return_address: RETURN_ADDRESS.to_owned(),
        more_permissions: Vec::new(),
        sign_in_for,
    };
    match runtime.request(request).await {
        Ok(Reply::SignInStarted { address }) => address.parse().unwrap(),
        other => panic!("{other:?}"),
    }
}

/// Signs in to `router` for all groups, and returns the address that was opened.
pub async fn sign_in(runtime: &mut Runtime, router: &str, web: &WebServer) -> Url {
    let opened = start_sign_in(runtime, router, Some(SignInFor::Network)).await;
    match finish_sign_in(runtime, router, web, &opened).await {
        Ok(Reply::SignedIn {
            kept_matches: false,
        }) => {}
        other => panic!("{other:?}"),
    }

    opened
}

/// Comes back from `opened` as a person who agreed there.
pub async fn finish_sign_in(
    runtime: &mut Runtime,
    router: &str,
    web: &WebServer,
    opened: &Url,
) -> Result<Reply, String> {
    web.state().code_challenge = value(opened, "code_challenge");
    let returned = return_to(opened, web);
    let request = Request::FinishSignIn {
        server: server_id(router),
        returned_to: Secret::new(returned.as_str()),
    };

    runtime.request(request).await
}

fn return_to(opened: &Url, web: &WebServer) -> Url {
    let mut returned: Url = RETURN_ADDRESS.parse().unwrap();
    returned
        .query_pairs_mut()
        .append_pair("code", "good-code")
        .append_pair("state", &value(opened, "state"))
        .append_pair("iss", &web.address);

    returned
}

/// The access token of the login that the ledger holds.
pub fn token_of(runtime: &Runtime) -> String {
    let login = runtime.ledger.login.as_ref().expect("it holds a login");
    let login: Value = serde_json::from_str(login.expose()).unwrap();

    login["credentials"]["token_response"]["access_token"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The next message that the router sent to Runtime over a socket.
pub async fn next_message(socket: &mut WebSocketStream<tokio::net::TcpStream>) -> Value {
    let message = socket.next().await.expect("it stays open").unwrap();
    let text = message.as_text().expect("it sends text");

    serde_json::from_str(text).unwrap()
}

/// A mention of the account named `chat`, made of nothing but made-up data.
pub fn mention(id: &str, group: GroupId) -> Value {
    json!({ "mention": {
        "id": id,
        "group": group,
        "service": "Garden Chat",
        "account": server_id("chat"),
        "at": 1_799_064_000_000_u64,
        "message": "301",
        "server": { "id": "401", "name": "Garden club" },
        "place": { "id": "101", "name": "planting", "parent": null },
        "author": { "id": "201", "name": "Sam", "bot": false },
        "text": "when do the beans go in?",
        "link": "https://chat.example.com/301",
        "reply_to": null,
        "attachments": [{ "name": "bed.jpg", "link": null }],
        "context": [],
    }})
}

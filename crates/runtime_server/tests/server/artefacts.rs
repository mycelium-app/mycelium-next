use std::{
    env,
    net::{Ipv4Addr, TcpListener},
    process::Command,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use reqwest::{Method, StatusCode, header};
use runtime_protocol::{
    id::ChatId,
    mcp::Secret,
    raw::RawJson,
    signed_call::{self, Call, Origin, PrivateKey},
};
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use uuid::Uuid;

use crate::server::network::wait_until;

/// The verifier and its challenge are the published example of RFC 7636.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";
const NETWORK_OF_MYCELIUM: &str = "network-of-mycelium";
/// The published example of RFC 8037.
const KEY_OF_MYCELIUM: &str =
    r#"{"kty":"OKP","crv":"Ed25519","d":"nWGxne_9WmC6hEr0kuwsxERJxWl7MmkZcDusAxyuf2A"}"#;

/// A Mycelium Artefacts with a database of its own, where one person is signed in.
/// Both containers are removed when this is dropped.
pub struct Artefacts {
    pub address: String,
    mycelium: String,
    session: String,
    database: Container,
    _service: Container,
    http: reqwest::Client,
    running: Runtime,
}

impl Artefacts {
    /// `mycelium` is the only address that it imports from.
    pub fn start(mycelium: &str) -> Self {
        let image = env::var("ARTEFACTS_IMAGE").expect("ARTEFACTS_IMAGE names an image");
        let database = Container::run(&[
            "--publish=127.0.0.1::5432",
            "--tmpfs=/var/lib/postgresql",
            "--env=POSTGRES_USER=artefacts",
            "--env=POSTGRES_PASSWORD=artefacts",
            "postgres:18-alpine",
        ]);
        let database_at = docker(&["port", &database.0, "5432"]);
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let address = format!("http://127.0.0.1:{port}");
        let service = Container::run(&[
            "--network=host",
            &format!("--env=PORT={port}"),
            &format!("--env=ORIGIN={address}"),
            &format!("--env=DATABASE_URL=postgres://artefacts:artefacts@{database_at}/artefacts"),
            &format!("--env=SESSION_SECRET={}{}", Uuid::new_v4(), Uuid::new_v4()),
            &format!("--env=MYCELIUM_URL={mycelium}"),
            "--env=PAGES_DOMAIN=pages.example.com",
            "--env=OIDC_ISSUER=https://login.example.com",
            "--env=OIDC_CLIENT_ID=artefacts",
            &image,
        ]);
        let artefacts = Self {
            address,
            mycelium: mycelium.to_owned(),
            session: Uuid::new_v4().to_string(),
            database,
            _service: service,
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            running: Runtime::new().unwrap(),
        };
        let is_ready = || {
            let asked = artefacts.http.get(format!("{}/readyz", artefacts.address));
            let answer = artefacts.running.block_on(asked.send());
            answer.is_ok_and(|answer| answer.status() == StatusCode::OK)
        };
        wait_until(is_ready, |is_ready| *is_ready);
        artefacts.query(&format!(
            "with sam as (insert into users (issuer, subject, name)
               values ('https://login.example.com', 'sam', 'Sam') returning id)
             insert into sessions (token_hash, user_id, expires_at)
               select encode(sha256('{}'), 'hex'), id, now() + interval '1 day' from sam",
            artefacts.session
        ));
        artefacts
    }

    /// Mycelium's own sign-in, with a network of its own. Returns the token for its agents.
    pub fn sign_in_from_mycelium(&self) -> String {
        let key: Value = key_of_mycelium().public_jwk().read().unwrap();
        let back = format!("{}/api/v1/artefacts/callback", self.mycelium);
        let request = json!({
            "response_type": "code", "client_id": "mycelium", "redirect_uri": back,
            "code_challenge": CHALLENGE, "code_challenge_method": "S256",
            "network": NETWORK_OF_MYCELIUM, "public_key": key["x"],
        });
        let allowed = json!({ "request": request, "allow": true });
        let allowed = self.ask(Method::POST, "/api/oauth/authorization", &allowed);
        let returned = reqwest::Url::parse(allowed["address"].as_str().unwrap()).unwrap();
        let mut parts = returned.query_pairs();
        let (_, code) = parts.find(|(name, _)| name == "code").unwrap();
        let exchange = json!({
            "grant_type": "authorization_code", "code": code, "client_id": "mycelium",
            "redirect_uri": back, "code_verifier": VERIFIER,
        });
        let tokens = self.ask(Method::POST, "/oauth/token", &exchange);
        tokens["network_token"].as_str().unwrap().to_owned()
    }

    /// What a chat of Mycelium is told when it opens an artefact.
    pub fn read_from_mycelium(&self, token: &str, chat: ChatId, artefact: &str) -> String {
        let address = format!("{}/mcp", self.address);
        let arguments = json!({ "artifact": artefact });
        let call = Call {
            network: NETWORK_OF_MYCELIUM,
            audience: &address,
            tool: "read_artifact",
            arguments: Some(&RawJson::of(&arguments).unwrap()),
        };
        let origin = Origin {
            chat: chat.to_string(),
            group: None,
            agent: "Plan the harbour".to_owned(),
            approved: false,
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let signature = key_of_mycelium().sign(&call, &origin, now).unwrap();
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": call.tool, "arguments": arguments,
                "_meta": { signed_call::KEY: signature },
            },
        });
        let request = self.http.post(&address).bearer_auth(token).json(&request);
        let request = request.header(header::ACCEPT, "application/json, text/event-stream");
        let answer = self
            .running
            .block_on(async { request.send().await.unwrap().text().await })
            .unwrap();
        let event = answer.lines().find_map(|line| line.strip_prefix("data: "));
        let answer: Value = serde_json::from_str(event.unwrap_or(&answer)).unwrap();
        let text = answer["result"]["content"][0]["text"].as_str();
        text.unwrap_or_else(|| panic!("{answer}")).to_owned()
    }

    pub fn import_from_mycelium(&self, token: &str) {
        let token = json!({ "token": token });
        self.ask(Method::POST, "/api/import/mycelium", &token);
        let status = wait_until(
            || self.ask(Method::GET, "/api/import", &Value::Null),
            |status| status["state"] != "importing",
        );
        assert_eq!(status["state"], "done", "{status}");
        assert_eq!(status["kinds"]["artefacts"]["problems"], json!([]));
    }

    /// Lets in a network whose chats sign their calls. Returns its token.
    pub fn connect_network(&self, network: &str, public_key: &Value) -> String {
        let connection = json!({
            "access": "all_groups", "name": "Runtime",
            "network": network, "publicKey": public_key,
        });
        let connected = self.ask(Method::POST, "/api/connections", &connection);
        connected["token"].as_str().unwrap().to_owned()
    }

    /// The IDs, in the app that has them, of the chats with access to an artefact.
    pub fn chats_that_open(&self, artefact: &str) -> String {
        self.query(&format!(
            "select chats.external_id from grants join chats on chats.id = grants.chat_id
             where grants.artefact_id = '{artefact}'"
        ))
    }

    fn query(&self, query: &str) -> String {
        let psql = ["psql", "-U", "artefacts", "-v", "ON_ERROR_STOP=1", "-qtAc"];
        docker(&[&["exec", &self.database.0], &psql[..], &[query]].concat())
    }

    fn ask(&self, method: Method, path: &str, body: &Value) -> Value {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.address))
            .header(
                header::COOKIE,
                format!("artefacts_session={}", self.session),
            )
            .header(header::ORIGIN, &self.address);
        if !body.is_null() {
            request = request.json(body);
        }

        self.running.block_on(async {
            let answer = request.send().await.unwrap();
            let status = answer.status();
            let answer: Value = answer.json().await.unwrap();
            assert!(status.is_success(), "{path}: {status} {}", answer["code"]);
            answer
        })
    }
}

fn key_of_mycelium() -> PrivateKey {
    PrivateKey::from_jwk(&Secret::new(KEY_OF_MYCELIUM)).unwrap()
}

struct Container(String);

impl Container {
    fn run(arguments: &[&str]) -> Self {
        Self(docker(&[&["run", "--detach"], arguments].concat()))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        if thread::panicking() {
            let _ = Command::new("docker")
                .args(["logs", "--tail", "30", &self.0])
                .status();
        }

        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.0])
            .output();
    }
}

fn docker(arguments: &[&str]) -> String {
    let done = Command::new("docker").args(arguments).output().unwrap();
    let failure = String::from_utf8_lossy(&done.stderr);
    assert!(done.status.success(), "docker {}: {failure}", arguments[0]);
    String::from_utf8(done.stdout).unwrap().trim().to_owned()
}

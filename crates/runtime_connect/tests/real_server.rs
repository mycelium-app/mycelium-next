//! The program with the real server and keeper, and a scripted agent.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::OnceLock,
};

use runtime_protocol::{
    client::{Client, socket_in},
    command::{Command as Request, Reply},
    id::{AccountId, HarnessId, ModelId, RouteId},
    raw::RawJson,
    settings::{Account, AccountKind, Group, Route, RouteChoice, RouteStep, SettingId},
};
use serde_json::{Value, json};
use support::App;
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, Command},
};

const NO_ROUTES: &str = "There are no routes yet. Set one up in Runtime settings to continue.";
/// `acp_mock` offers no model, and every choice of a route names one.
const ONE_MODEL: &str = r#""configOptions":[{"configId":"model","name":"Model","category":"model","type":"select","currentValue":"large","options":[{"value":"large","name":"Large"}]}]"#;
const SLOW_TEXT: &str = "one two three four five six seven eight nine ten";

/// The path of a program of this workspace, built first if needed.
fn program(name: &str) -> PathBuf {
    let output = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet", "--offline", "--message-format=json"])
        .args(["--package", name, "--bin", name])
        .output()
        .unwrap();
    assert!(output.status.success(), "{name} does not build");
    let messages = output.stdout.split(|byte| *byte == b'\n');
    messages
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .unwrap()
}

fn programs() -> &'static (PathBuf, PathBuf) {
    static PROGRAMS: OnceLock<(PathBuf, PathBuf)> = OnceLock::new();
    PROGRAMS.get_or_init(|| (program("runtime_server"), program("runtime_keeper")))
}

struct Server {
    folder: TempDir,
    process: Option<Child>,
}

impl Server {
    /// A server with a route, whose agents do what `script` says, see `acp_mock`.
    async fn start(script: Value) -> Self {
        let server = Self::without_routes(script).await;
        server.add_route().await;
        server
    }

    async fn without_routes(script: Value) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().display();
        fs::write(folder.path().join("script.json"), script.to_string()).unwrap();
        fs::create_dir(folder.path().join("sessions")).unwrap();
        fs::create_dir(folder.path().join("bin")).unwrap();
        let agent = folder.path().join("bin/acp_mock");
        let mock = acp_mock::binary();
        let run_mock = format!(
            "#!/bin/sh\n'{}' --script '{root}/script.json' --sessions '{root}/sessions' | sed -u 's/\"result\":{{\"sessionId\":\"[^\"]*\"/&,{ONE_MODEL}/'\n",
            mock.display()
        );
        fs::write(&agent, run_mock).unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
        let mut server = Self {
            folder,
            process: None,
        };
        server.restart().await;
        server
    }

    /// Gives No Group a route with one choice, which is its default.
    async fn add_route(&self) {
        let connected = Client::connect(&socket_in(&self.sockets())).await;
        let (client, _events) = connected.unwrap();
        let name = "atlas".to_owned();
        client
            .request(Request::CreateNetwork { name })
            .await
            .unwrap();
        let reply = client.request(Request::ReadSettings).await.unwrap();
        let Reply::Settings(settings) = reply else {
            panic!("expected settings, got {reply:?}");
        };
        let mut settings = settings.into_iter();
        let group = settings.find(|(id, _)| *id == SettingId::Group(None));
        let mut group: Group = group.unwrap().1.read().unwrap();

        let harness = HarnessId::new("mock");
        let account = AccountId::generate();
        let login = Account {
            name: "Login".to_owned(),
            kind: AccountKind::Subscription {
                harness: harness.clone(),
            },
            monthly_limit: None,
        };
        let choice = RouteChoice {
            harness,
            model: ModelId::new("large"),
            account,
            effort: None,
        };
        let route = RouteId::generate();
        let everyday = Route {
            name: "Everyday".to_owned(),
            steps: vec![RouteStep {
                choices: vec![choice],
            }],
        };
        group.routes.insert(route);
        group.default_route = Some(route);
        let changes = vec![
            (SettingId::Account(account), RawJson::of(&login)),
            (SettingId::Route(route), RawJson::of(&everyday)),
            (SettingId::Group(None), RawJson::of(&group)),
        ];
        let changes = changes.into_iter();
        let changes = changes.map(|(id, value)| (id, Some(value.unwrap())));
        let changes = changes.collect();
        let saved = client
            .request(Request::ChangeSettings {
                changes,
                based_on: Vec::new(),
            })
            .await;
        saved.unwrap();
    }

    fn sockets(&self) -> PathBuf {
        self.folder.path().join("run")
    }

    async fn restart(&mut self) {
        let root = self.folder.path();
        let (server, keeper) = programs();
        let path = std::env::var("PATH").unwrap();
        let mut process = Command::new(server)
            .env_clear()
            .env("HOME", root)
            .env("PATH", format!("{}/bin:{path}", root.display()))
            .args(["--default-harness", "mock", "--no-public-relays"])
            .args(["--releases", "http://127.0.0.1:1"])
            .arg("--keeper")
            .arg(keeper)
            .arg("--data-dir")
            .arg(root.join("data"))
            .arg("--runtime-dir")
            .arg(self.sockets())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let first = lines.next_line().await.unwrap().unwrap_or_default();
        assert!(first.starts_with("Listening on"), "{first}");
        self.process = Some(process);
    }

    async fn kill(&mut self) {
        self.process.take().unwrap().kill().await.unwrap();
    }
}

impl Drop for Server {
    /// Keepers and agents outlive the server on purpose.
    fn drop(&mut self) {
        self.process = None;
        let root = self.folder.path().to_str().unwrap();
        for process in started_in(root) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &process])
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn started_in(root: &str) -> Vec<String> {
    let processes = fs::read_dir("/proc").unwrap().filter_map(|entry| {
        let entry = entry.ok()?;
        let id = entry.file_name().into_string().ok()?;
        id.parse::<u32>().ok()?;
        let environment = fs::read(entry.path().join("environ")).ok()?;
        String::from_utf8_lossy(&environment)
            .contains(root)
            .then_some(id)
    });
    processes.collect()
}

async fn new_session(app: &mut App, folder: &Path) -> Value {
    let id = app.request("session/new", json!({ "cwd": folder })).await;
    app.answer(id).await["result"]["sessionId"].take()
}

async fn prompt(app: &mut App, session: &Value, text: &str) -> u64 {
    let prompt = json!([{ "type": "text", "text": text }]);
    let params = json!({ "sessionId": session, "prompt": prompt });
    app.request("session/prompt", params).await
}

fn spoken(message: &Value) -> &str {
    let update = &message["params"]["update"];
    if update["sessionUpdate"] == "agent_message_chunk" {
        update["content"]["text"].as_str().unwrap()
    } else {
        ""
    }
}

/// Reads until the turn ends, answers "teal" to what the agent asks, and returns
/// what the agent said.
async fn finish_turn(app: &mut App, version: u16, prompt: u64) -> String {
    let mut said = String::new();
    loop {
        let message = app.message().await;
        said += spoken(&message);
        assert_ne!(message["method"], "session/request_permission");
        if message["method"] == "elicitation/create" {
            let result = json!({ "action": "accept", "content": { "answer": "teal" } });
            app.send(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }))
                .await;
        }

        let is_answer = message["method"].is_null() && message["id"] == prompt;
        assert!(!is_answer || message["error"].is_null(), "{message}");
        let update = &message["params"]["update"];
        let ended = if version == 1 {
            is_answer
        } else {
            update["state"] == "idle" && update["stopReason"] == "end_turn"
        };
        if ended {
            return said;
        }
    }
}

#[tokio::test]
async fn an_app_prompts_an_agent_and_answers_its_question() {
    let turn = json!([
        { "ask": { "title": "Run the tests" } },
        { "question": { "message": "Which colour?" } },
        { "say": { "text": "done" } },
    ]);
    let server = Server::start(json!({ "turns": [turn] })).await;
    for version in [1, 2] {
        let mut app = App::open_in(&server.sockets(), version).await;
        let session = new_session(&mut app, server.folder.path()).await;

        let id = prompt(&mut app, &session, "go").await;
        let said = finish_turn(&mut app, version, id).await;

        assert!(said.contains("teal"), "{said}");
        assert!(said.ends_with("done"), "{said}");
    }
}

#[tokio::test]
async fn an_app_says_that_there_are_no_routes_and_its_turn_goes_on_once_there_is_one() {
    let turn = json!([{ "say": { "text": "done" } }]);
    let server = Server::without_routes(json!({ "turns": [turn] })).await;
    let mut waiting = Vec::new();
    for version in [1, 2] {
        let mut app = App::open_in(&server.sockets(), version).await;
        let session = new_session(&mut app, server.folder.path()).await;
        let id = prompt(&mut app, &session, "go").await;
        let told = loop {
            let message = app.message().await;
            assert_ne!(message["id"], id, "the turn ended: {message}");
            let update = &message["params"]["update"];
            let is_notice = update["sessionUpdate"] == "notice";
            let text = if is_notice {
                update["description"].as_str().unwrap()
            } else {
                spoken(&message)
            };
            if !text.is_empty() {
                break text.to_owned();
            }
        };
        assert_eq!(told, NO_ROUTES);
        waiting.push((app, version, id));
    }

    server.add_route().await;

    for (mut app, version, id) in waiting {
        assert_eq!(finish_turn(&mut app, version, id).await, "done");
    }
}

#[tokio::test]
async fn a_turn_reaches_the_app_whole_when_the_server_is_killed_during_it() {
    let turn = json!([{ "say": { "text": SLOW_TEXT, "pause_ms": 100 } }]);
    let mut server = Server::start(json!({ "turns": [turn] })).await;
    let mut app = App::open_in(&server.sockets(), 1).await;
    let session = new_session(&mut app, server.folder.path()).await;
    let id = prompt(&mut app, &session, "count").await;
    let mut said = String::new();
    while !said.contains("two") {
        said += spoken(&app.message().await);
    }

    server.kill().await;
    server.restart().await;
    said += &finish_turn(&mut app, 1, id).await;

    assert_eq!(said, SLOW_TEXT);
}

#[tokio::test]
async fn a_chat_goes_on_without_its_app_and_another_app_loads_it() {
    let turn = json!([{ "say": { "text": SLOW_TEXT, "pause_ms": 50 } }]);
    let server = Server::start(json!({ "turns": [turn] })).await;
    let mut app = App::open_in(&server.sockets(), 1).await;
    let session = new_session(&mut app, server.folder.path()).await;
    prompt(&mut app, &session, "count").await;
    while spoken(&app.message().await).is_empty() {}
    app.quit().await;

    let mut other = App::open_in(&server.sockets(), 1).await;
    let folder = server.folder.path();
    let params = json!({ "sessionId": session, "cwd": folder, "mcpServers": [] });
    other.request("session/load", params).await;
    let mut said = String::new();
    while said.len() < SLOW_TEXT.len() {
        said += spoken(&other.message().await);
    }

    assert_eq!(said, SLOW_TEXT);
}

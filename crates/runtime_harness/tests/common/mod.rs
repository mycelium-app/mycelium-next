#![allow(dead_code)]

use std::{
    env, fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
    time::Duration,
};

use runtime_harness::{
    agent::{Agent, Batch},
    harness::Harness,
    spec::{Spec, Start},
    summary::NoSummary,
};
use runtime_protocol::{
    id::SessionId,
    log::{AcpSide, Event, ExitCause, TurnOutcome},
    raw::RawJson,
};
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(40);

/// Whether these settings keep OpenCode from planned work and from other chats.
pub fn is_opencode_apart(config: &str) -> bool {
    let config: Value = serde_json::from_str(config).unwrap();
    let denied = |tool: &str| json!({ "action": "tool.use", "resource": format!("{tool}:*"), "effect": "deny" });
    config
        == json!({
            "automations": false,
            "permission": {
                "opencode_api": "deny",
                "opencode_session_interrupt": "deny",
                "opencode_session_move": "deny",
                "opencode_session_prompt": "deny",
            },
            "policies": [
                denied("opencode_api"),
                denied("opencode_session_interrupt"),
                denied("opencode_session_move"),
                denied("opencode_session_prompt"),
            ],
        })
}

/// What a server would have stored.
#[derive(Default)]
pub struct Log {
    pub events: Vec<Event>,
    pub bookmark: Option<RawJson>,
    pub ended: Option<ExitCause>,
    pub summary: Option<Result<String, NoSummary>>,
    pub has_refusal: bool,
    pub unreported_tokens: Option<u64>,
}

impl Log {
    pub fn store(&mut self, batch: Batch) {
        self.events.extend(batch.events);
        self.bookmark = Some(batch.bookmark);
        self.ended = batch.ended;
        self.has_refusal |= batch.refusal.is_some();
        self.unreported_tokens = batch.unreported_tokens;
        if batch.summary.is_some() {
            assert_eq!(self.summary, None);
            self.summary = batch.summary.map(|summary| summary.text);
        }
    }

    pub async fn until(&mut self, agent: &mut Agent, matches: impl Fn(&Event) -> bool) {
        let from = self.events.len();
        while !self.events[from..].iter().any(&matches) {
            self.read(agent).await;
        }
    }

    pub async fn until_ended(&mut self, agent: &mut Agent) {
        while self.ended.is_none() {
            self.read(agent).await;
        }
    }

    pub async fn until_summary(&mut self, agent: &mut Agent) -> Result<String, NoSummary> {
        while self.summary.is_none() {
            self.read(agent).await;
        }

        self.summary.take().unwrap()
    }

    pub async fn read(&mut self, agent: &mut Agent) {
        let batch = tokio::time::timeout(PATIENCE, agent.next()).await;
        let batch = batch.unwrap_or_else(|_| panic!("no news after {:?}", self.events));
        let batch = batch.unwrap();
        self.store(batch);
        agent.confirm(self.bookmark.as_ref().unwrap()).unwrap();
    }

    pub fn count(&self, matches: impl Fn(&Event) -> bool) -> usize {
        self.events.iter().filter(|event| matches(event)).count()
    }

    pub fn session(&self) -> SessionId {
        let ready = self.events.iter().find_map(|event| match event {
            Event::SessionReady(ready) => Some(ready.session.clone()),
            _ => None,
        });
        ready.unwrap()
    }

    pub fn last_outcome(&self) -> &TurnOutcome {
        let ends = self.events.iter().rev().find_map(|event| match event {
            Event::TurnEnded(ended) => Some(&ended.outcome),
            _ => None,
        });
        ends.unwrap()
    }

    /// The text of the agent's messages.
    pub fn said(&self) -> String {
        let updates = self.events.iter().filter_map(|event| match event {
            Event::AcpMessage(it) if it.from == AcpSide::Agent => {
                let message: Value = it.message.read().ok()?;
                message.pointer("/params/update").cloned()
            }
            _ => None,
        });
        updates
            .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|update| update["content"]["text"].as_str().map(str::to_owned))
            .collect()
    }

    pub fn contains(&self, words: &str) -> bool {
        self.count(
            |event| matches!(event, Event::AcpMessage(it) if it.message.as_str().contains(words)),
        ) > 0
    }
}

/// A program every test of a file shares. A program that was only just written
/// cannot be started while another test is starting one.
pub fn program(name: &str, script: &str) -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    })
}

/// An agent on its own login that starts a new session, with nothing else chosen.
pub fn plain(harness: Harness, folder: &Path) -> Spec {
    Spec {
        harness,
        program: None,
        wrapper: Vec::new(),
        port: None,
        login: None,
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        provider: None,
        web_search: true,
        model: None,
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: Default::default(),
        settings: Default::default(),
        folder: folder.to_str().unwrap().to_owned(),
        start: Start::New,
        moved: None,
        mcp_servers: Vec::new(),
    }
}

/// Puts an agent under a policy that opens nothing but the chat's folder, and `port`.
/// `RUNTIME_SANDBOX` and `NONO` say where the programs are.
pub fn in_sandbox(mut spec: Spec, root: &Path, port: Option<u16>) -> Spec {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    spec.port = Some(listener.local_addr().unwrap().port());
    let needs = spec.needs();
    let ports: Vec<_> = needs.ports.into_iter().chain(port).collect();
    let settings = json!({
        "nono": env::var("NONO").unwrap(),
        "folder": spec.folder,
        "private_folder": root.join("private"),
        "hidden_folders": [],
        "approvals": root.join("approvals"),
        "harness": {
            "read": needs.read,
            "change": needs.change,
            "environment": spec.variables(),
            "sites": needs.sites,
            "ports": ports,
        },
        "policy": {
            "web_search": false, "internet": "off", "sites": {}, "other_sites": "deny",
            "local_network": false, "files": "folder_only", "change_files": true,
            "extra_folders": {}, "open_ports": false, "containers": false,
            "graphics_card": false, "environment": "basic", "memory_megabytes": null,
            "processes": null, "commands": {},
        },
    });
    let path = root.join("settings.json");
    fs::write(&path, settings.to_string()).unwrap();
    let sandbox = env::var_os("RUNTIME_SANDBOX").unwrap();
    spec.wrapper = vec![sandbox, "run".into(), path.into(), "--".into()];
    spec
}

pub fn keeper() -> PathBuf {
    static KEEPER: OnceLock<PathBuf> = OnceLock::new();
    let build = || {
        let output = Command::new("cargo")
            .args(["build", "--quiet", "--offline", "--message-format=json"])
            .args(["--package", "runtime_keeper", "--bin", "runtime_keeper"])
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .unwrap();
        let messages = String::from_utf8(output.stdout).unwrap();
        messages
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|message| message["executable"].as_str().map(PathBuf::from))
            .expect("the keeper builds")
    };
    KEEPER.get_or_init(build).clone()
}

pub fn text(words: &str) -> RawJson {
    RawJson::of(&json!([{ "type": "text", "text": words }])).unwrap()
}

pub fn is_ready(event: &Event) -> bool {
    matches!(event, Event::SessionReady(_))
}

pub fn is_accepted(event: &Event) -> bool {
    matches!(event, Event::PromptAccepted(_))
}

pub fn is_turn_end(event: &Event) -> bool {
    matches!(event, Event::TurnEnded(_))
}

pub fn is_withdrawn(event: &Event) -> bool {
    matches!(event, Event::PromptWithdrawn(_))
}

pub fn is_cancel(event: &Event) -> bool {
    matches!(event, Event::AcpMessage(it) if it.message.as_str().contains("session/cancel"))
}

pub async fn close(mut agent: Agent, log: &mut Log) {
    agent.close();
    log.until_ended(&mut agent).await;
}

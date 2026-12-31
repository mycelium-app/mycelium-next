#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::PathBuf,
};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, SecretChange, StartChat},
    harness::HarnessSettings,
    id::{AccountId, ChatId, HarnessId, McpServerId},
    log::{AgentChoice, ChatFolder},
    mcp::{FromMcp, Instructions, McpSecrets, Secret, ServerState},
    settings::{McpServer, McpServerKind, SettingId},
};
use serde_json::Value;

use crate::server::{
    Client, Folders, Server,
    agent::agent,
    network::{
        WITHIN, change, create_network, finished_turns, mcp_servers, prompt, reason, settings,
        wait_until,
    },
};

const ADDRESS: &str = "https://artefacts.example.com/mcp";

/// In place of `runtime_mcp`: passes on what Artefacts sent, if there is anything,
/// each time that it hears from the server.
const PASSES_ON_WHAT_ARTEFACTS_SENT: &str = r#"#!/bin/sh
while read -r line; do
  if [ -e "$0.sent" ]; then /bin/cat "$0.sent"; fi
done
"#;

const WRITES_WHAT_IT_WAS_TOLD: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '%s' "$session" > "$HOME/told"
      state '"idle","stopReason":"end_turn"'"#;

struct Artefacts {
    folders: Folders,
    server: McpServerId,
}

impl Artefacts {
    fn new() -> Self {
        let folders = Folders::new();
        let agent = agent(WRITES_WHAT_IT_WAS_TOLD);
        let agent = agent.replace(r#""session":{}"#, r#""session":{"systemPrompt":{}}"#);
        folders.install("codex-acp", &agent);
        folders.install("stand_in", PASSES_ON_WHAT_ARTEFACTS_SENT);
        let program = folders.home().join("bin/stand_in");
        Self {
            folders: folders.with_mcp_at(program),
            server: McpServerId::generate(),
        }
    }

    fn connect(&self, client: &mut Client) {
        let server = McpServer {
            name: "Artefacts".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
                mentions: false,
            },
        };
        change(client, SettingId::McpServer(self.server), &server).unwrap();
        let secrets = McpSecrets {
            address: Some(Secret::new(ADDRESS)),
            ..McpSecrets::default()
        };
        let secrets = SecretChange::McpServer {
            server: self.server,
            secrets: Some(secrets),
        };
        client.ask(Command::SetSecret(secrets)).unwrap();
    }

    fn send(&self, client: &mut Client, text: &str) {
        let sent = FromMcp::Instructions {
            server: self.server,
            address: Secret::new(ADDRESS),
            instructions: for_all(text),
        };
        self.pass_on(client, &sent);
    }

    fn refuse_login(&self, client: &mut Client) {
        let refused = FromMcp::InstructionsDisconnected {
            server: self.server,
            address: Secret::new(ADDRESS),
        };
        self.pass_on(client, &refused);
    }

    fn pass_on(&self, client: &mut Client, sent: &FromMcp) {
        let sent = format!("{}\n", serde_json::to_string(sent).unwrap());
        let file = self.sent();
        fs::write(file.with_extension("new"), sent).unwrap();
        fs::rename(file.with_extension("new"), file).unwrap();
        self.wake(client);
    }

    fn needs_login(&self, client: &mut Client) -> bool {
        let servers = mcp_servers(client).unwrap_or_default();
        let mut artefacts = servers.iter().filter(|it| it.server == self.server);
        artefacts.any(|it| it.state == ServerState::NeedsLogin)
    }

    fn has_saved_instructions(&self, client: &mut Client) -> bool {
        let servers = mcp_servers(client).unwrap_or_default();
        let mut artefacts = servers.iter().filter(|it| it.server == self.server);
        artefacts.any(|it| it.has_saved_instructions)
    }

    /// The stand-in hears of every change to the settings.
    fn wake(&self, client: &mut Client) {
        for settings in [
            HarnessSettings {
                own: BTreeMap::new(),
                main: serde_json::from_str(r#"{"fast_mode":true}"#).unwrap(),
                ..HarnessSettings::default()
            },
            HarnessSettings::default(),
        ] {
            change(client, SettingId::Harness(None), &settings).unwrap();
        }
    }

    fn sent(&self) -> PathBuf {
        self.folders.home().join("bin/stand_in.sent")
    }
}

fn for_all(text: &str) -> Instructions {
    Instructions {
        for_all: text.to_owned(),
        groups: BTreeMap::new(),
    }
}

/// What a new chat's agent is told, beside its prompt.
fn told_to_new_agent(client: &mut Client, folders: &Folders) -> String {
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: Some(AgentChoice {
            harness: HarnessId::new("codex"),
            model: None,
        }),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        repository: None,
    };
    client.ask(Command::StartChat(start)).unwrap();
    prompt(client, chat, "work");
    finished_turns(client, chat, 1);
    let told = fs::read(folders.home().join("told")).unwrap();
    let told: Value = serde_json::from_slice(&told).unwrap();
    let told = told["params"]["systemPrompt"]["content"][0]["text"].as_str();
    told.unwrap_or_default().to_owned()
}

#[test]
fn a_new_chat_gets_the_newest_instructions_also_after_a_restart_without_artefacts() {
    let artefacts = Artefacts::new();
    let folders = &artefacts.folders;
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    artefacts.connect(&mut client);
    assert_eq!(told_to_new_agent(&mut client, folders), "");

    for text in ["Be brief.", "Use the tide table."] {
        artefacts.send(&mut client, text);
        let told = || told_to_new_agent(&mut client, folders);
        wait_until(told, |told| told == text);
    }

    fs::remove_file(artefacts.sent()).unwrap();
    server.stop();
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    assert_eq!(
        told_to_new_agent(&mut client, folders),
        "Use the tide table."
    );
}

#[test]
fn a_new_chat_keeps_its_instructions_while_artefacts_refuses_the_login_and_after_a_new_token() {
    let artefacts = Artefacts::new();
    let folders = &artefacts.folders;
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    artefacts.connect(&mut client);
    assert!(!artefacts.has_saved_instructions(&mut client));
    artefacts.send(&mut client, "Be brief.");
    let told = || told_to_new_agent(&mut client, folders);
    wait_until(told, |told| told == "Be brief.");

    artefacts.refuse_login(&mut client);
    wait_until(|| artefacts.needs_login(&mut client), |needs| *needs);
    assert!(artefacts.has_saved_instructions(&mut client));
    assert_eq!(told_to_new_agent(&mut client, folders), "Be brief.");

    fs::remove_file(artefacts.sent()).unwrap();
    let token = SecretChange::McpToken {
        server: artefacts.server,
        token: Some(Secret::new("made-up-new-token")),
    };
    client.ask(Command::SetSecret(token)).unwrap();
    assert_eq!(told_to_new_agent(&mut client, folders), "Be brief.");

    artefacts.send(&mut client, "Use the tide table.");
    let told = || told_to_new_agent(&mut client, folders);
    wait_until(told, |told| told == "Use the tide table.");
    assert!(!artefacts.needs_login(&mut client));

    artefacts.send(&mut client, "\n");
    let has_some = || artefacts.has_saved_instructions(&mut client);
    wait_until(has_some, |has_some| !has_some);
}

#[test]
fn clients_neither_see_nor_change_the_copy_of_the_instructions() {
    let artefacts = Artefacts::new();
    let server = Server::start(&artefacts.folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    artefacts.connect(&mut client);
    artefacts.send(&mut client, "Be brief.");
    let told = || told_to_new_agent(&mut client, &artefacts.folders);
    wait_until(told, |told| told == "Be brief.");

    let id = SettingId::Instructions(artefacts.server);
    let mut shown = settings(&mut client).into_iter();
    assert!(!shown.any(|(shown, _)| shown == id));
    let refused = change(&mut client, id.clone(), &for_all("Be loud."));
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);

    let guess = |id: SettingId| {
        client.ask(Command::ChangeSettings {
            changes: vec![(SettingId::Named("handover".to_owned()), None)],
            based_on: vec![(id, None)],
        })
    };
    let hidden = [id, SettingId::Models(AccountId::generate())];
    for refused in hidden.map(guess) {
        assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    }
}

#[test]
fn the_network_identity_exposes_only_the_public_signing_key() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    assert_eq!(
        reason(client.ask(Command::NetworkIdentity)),
        ErrorReason::Unavailable
    );

    create_network(&mut client, "atlas");
    let Reply::NetworkIdentity(identity) = client.ask(Command::NetworkIdentity).unwrap() else {
        panic!("expected the network identity");
    };

    let key = identity.key.read::<Value>().unwrap();
    assert!(!identity.id.is_empty());
    assert_eq!(key["crv"], "Ed25519");
    assert!(key["x"].is_string());
    assert!(key.get("d").is_none());
}

#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, fs};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, StartChat},
    harness::{HarnessSettings, MainSettings},
    id::{AccountId, ChatId, HarnessId},
    log::{AgentChoice, ChatFolder},
    raw::RawJson,
    settings::{Account, AccountKind, SettingId},
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server,
    agent::{FINISHES, agent},
    network::{WITHIN, change, create_network, finished_turns, prompt, reason, wait_until},
};

const WRITES_ITS_CONFIG: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '%s' "$CODEX_CONFIG" > "$HOME/config"
      state '"idle","stopReason":"end_turn"'"#;

fn codex() -> HarnessId {
    HarnessId::new("codex")
}

fn chat_with_codex(client: &mut Client) -> ChatId {
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: Some(AgentChoice {
            harness: codex(),
            model: None,
        }),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
    };
    client.ask(Command::StartChat(start)).unwrap();
    chat
}

/// What the agent was started with, once it has finished this many turns.
fn config_after_turn(client: &mut Client, chat: ChatId, turn: usize, folders: &Folders) -> Value {
    prompt(client, chat, "work");
    finished_turns(client, chat, turn);
    let config = fs::read(folders.home().join("config")).unwrap();
    serde_json::from_slice(&config).unwrap()
}

#[test]
fn an_agent_starts_with_the_settings_for_it_and_with_the_shared_ones() {
    let folders = Folders::new();
    folders.install("codex-acp", &agent(WRITES_ITS_CONFIG));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let before = chat_with_codex(&mut client);
    let config = config_after_turn(&mut client, before, 1, &folders);
    assert_eq!(config["service_tier"], "default");

    let shared = HarnessSettings {
        main: MainSettings {
            fast_mode: Some(true),
            show_reasoning: Some(false),
            ..MainSettings::default()
        },
        ..HarnessSettings::default()
    };
    let own = HarnessSettings {
        main: MainSettings {
            show_reasoning: Some(true),
            ..MainSettings::default()
        },
        own: [("allow_login_shell".to_owned(), RawJson::of(&false).unwrap())].into(),
    };
    change(&mut client, SettingId::Harness(None), &shared).unwrap();
    change(&mut client, SettingId::Harness(Some(codex())), &own).unwrap();

    let unchanged = config_after_turn(&mut client, before, 2, &folders);
    assert_eq!(unchanged, config, "the agent has not started again");
    let after = chat_with_codex(&mut client);
    let config = config_after_turn(&mut client, after, 1, &folders);
    assert_eq!(config["service_tier"], "priority");
    assert_eq!(config["model_reasoning_summary"], "auto");
    assert_eq!(config["allow_login_shell"], false);
}

#[test]
fn settings_that_no_agent_could_start_with_are_refused() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let one = |harness| SettingId::Harness(Some(HarnessId::new(harness)));
    for (id, settings) in [
        (
            SettingId::Harness(None),
            json!({ "own": { "allow_login_shell": false } }),
        ),
        (one("codex"), json!({ "own": { "made_up": false } })),
        (
            one("codex"),
            json!({ "own": { "allow_login_shell": "never" } }),
        ),
        (
            one("codex"),
            json!({ "own": { "approval_policy": "never" } }),
        ),
        (one("codex"), json!({ "main": { "made_up": true } })),
        (one("made-up"), json!({})),
    ] {
        let refused = change(&mut client, id, &settings);
        assert_eq!(reason(refused), ErrorReason::InvalidRequest, "{settings}");
    }
}

#[test]
fn a_person_sees_what_can_be_set_for_an_agent() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();

    let listed = client.ask(Command::ListHarnessSettings { harness: codex() });
    let unknown = client.ask(Command::ListHarnessSettings {
        harness: HarnessId::new("made-up"),
    });

    let Ok(Reply::HarnessSettings(list)) = listed else {
        panic!("expected settings, got {listed:?}");
    };
    assert_eq!(list.harness, codex());
    assert!(list.main.contains("fast_mode"));
    assert!(list.own.iter().any(|it| it.name == "allow_login_shell"));
    assert_eq!(reason(unknown), ErrorReason::InvalidRequest);
}

#[test]
fn models_that_claude_code_leaves_out_without_usage_data_are_kept() {
    let folders = Folders::new();
    let on_choice = r#"*'"session/set_config_option"'*) answer "$options" ;;
    *'"session/prompt"'*)"#;
    let claude_code = agent(FINISHES).replace(r#"*'"session/prompt"'*)"#, on_choice);
    let install = |model: &str| {
        let script = claude_code.replace("\"large\"", &format!("\"{model}\""));
        folders.install("claude-agent-acp", &script);
    };
    install("older");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let claude = HarnessId::new("claude");
    let account = AccountId::generate();
    let settings = Account {
        name: "Work".to_owned(),
        kind: AccountKind::Subscription {
            harness: claude.clone(),
        },
    };
    change(&mut client, SettingId::Account(account), &settings).unwrap();
    let mut offered_with = |model: &str| {
        install(model);
        let refresh = true;
        let read = || client.ask(Command::ListModels { account, refresh });
        let listed = wait_until(read, Result::is_ok);
        let Ok(Reply::Models(list)) = listed else {
            panic!("expected models, got {listed:?}");
        };
        let models = list.models.iter().flatten();
        let models = models.map(|it| (it.model.to_string(), it.is_unconfirmed));
        (models.collect::<Vec<_>>(), list.may_have_more)
    };

    let older = |is_unconfirmed| ("older".to_owned(), is_unconfirmed);
    let newer = ("newer".to_owned(), false);
    assert_eq!(offered_with("older"), (vec![older(false)], true));
    let both = vec![newer.clone(), older(true)];
    assert_eq!(offered_with("newer"), (both, true));

    let mut client = server.connect();
    let sends = HarnessSettings {
        main: MainSettings {
            send_usage_data: Some(true),
            ..MainSettings::default()
        },
        ..HarnessSettings::default()
    };
    change(&mut client, SettingId::Harness(Some(claude)), &sends).unwrap();
    assert_eq!(offered_with("newer"), (vec![newer], false));
}

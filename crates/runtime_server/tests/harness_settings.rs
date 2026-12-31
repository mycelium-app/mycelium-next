#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, fs};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, StartChat},
    harness::{HarnessSettings, MainSettings},
    id::{AccountId, ChatId, HarnessId},
    log::{AgentChoice, ChatFolder, Event},
    raw::RawJson,
    settings::{Account, AccountKind, Role, SettingId},
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    network::{
        WITHIN, change, create_network, finished_turns, join, paused, prompt, reason,
        restart_with_stored, start_in, wait_until, wait_until_it_follows,
    },
};

const WRITES_ITS_CONFIG: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '%s' "$CODEX_CONFIG" > "$HOME/config"
      state '"idle","stopReason":"end_turn"'"#;

fn codex() -> HarnessId {
    HarnessId::new("codex")
}

fn of_mock() -> SettingId {
    SettingId::Harness(Some(HarnessId::new("mock")))
}

/// A server whose mock agent has this setting.
fn start_with_stored(folders: &Folders, settings: &Value) -> (Server, Client) {
    folders.install("acp_mock", &agent(FINISHES));
    let server = Server::start(folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let server = restart_with_stored(folders, server, &mut client, &of_mock(), settings);
    (server, client)
}

fn starts(transcript: &Transcript) -> usize {
    let starts = transcript.pick(|event| matches!(event, Event::AgentStarting(_)).then_some(()));
    starts.len()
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
        repository: None,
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
        ..HarnessSettings::default()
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
        monthly_limit: None,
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

#[test]
fn a_chat_waits_while_a_setting_keeps_its_agent_from_starting() {
    let folders = Folders::new();
    let unknown = json!({ "own": { "made_up": true } });
    let (_server, mut client) = start_with_stored(&folders, &unknown);
    let chat = client.start_chat();

    prompt(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let says = transcript.pick(paused).remove(0);
    assert!(says.contains("made_up"), "{says}");
    assert_eq!(starts(&transcript), 0);

    change(&mut client, of_mock(), &json!({})).unwrap();

    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(starts(&transcript), 1);
}

#[test]
fn a_harmless_unknown_setting_is_left_out_and_named_once() {
    let folders = Folders::new();
    let harmless = json!({ "own": { "made_up": true }, "harmless": ["own.made_up"] });
    let (server, mut client) = start_with_stored(&folders, &harmless);
    let chat = client.start_chat();
    prompt(&mut client, chat, "work");
    finished_turns(&mut client, chat, 1);
    folders.kill_agents();
    let _server = restart_with_stored(&folders, server, &mut client, &of_mock(), &harmless);

    prompt(&mut client, chat, "go on");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(starts(&transcript), 2);
    let said = transcript.pick(|event| match event {
        Event::NotEnforced(missing) => Some(missing.detail),
        _ => None,
    });
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("made_up"), "{said:?}");
}

#[test]
fn an_agent_that_runs_keeps_answering_when_a_setting_would_keep_it_from_starting() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    at_orion.install("acp_mock", &agent(FINISHES));
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    prompt(&mut on_orion, chat, "work");
    finished_turns(&mut on_orion, chat, 1);
    let unknown = json!({ "own": { "made_up": true } });
    let _atlas = restart_with_stored(&at_atlas, atlas, &mut on_atlas, &of_mock(), &unknown);
    let unknown = RawJson::of(&unknown).unwrap();
    wait_until_it_follows(&mut on_orion, &of_mock(), &unknown);

    prompt(&mut on_orion, chat, "go on");

    let transcript = finished_turns(&mut on_orion, chat, 2);
    assert_eq!(starts(&transcript), 1);
}

const OPENCODE: &str = r#"#!/bin/sh
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":1,"agentCapabilities":{}' ;;
    *'"session/new"'* | *'"session/resume"'*) answer '"sessionId":"s1"' ;;
    *'"session/prompt"'*) answer '"stopReason":"end_turn"' ;;
  esac
done
"#;

#[test]
fn only_a_chat_from_before_is_told_once_that_opencode_leaves_out_folder_settings() {
    let folders = Folders::new();
    folders.install("opencode", OPENCODE);
    let work = tempfile::tempdir().unwrap();
    fs::write(work.path().join("opencode.json"), "{}").unwrap();
    let mut start = start_in(work.path());
    start.agent = Some(AgentChoice {
        harness: HarnessId::new("opencode"),
        model: None,
    });
    let chat = start.chat;
    let mut start = Some(start);
    let mut notices_after_start = |number: usize| {
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);
        if let Some(start) = start.take() {
            create_network(&mut client, "atlas");
            client.ask(Command::StartChat(start)).unwrap();
        }

        prompt(&mut client, chat, "work");
        let transcript = finished_turns(&mut client, chat, number);
        assert_eq!(starts(&transcript), number);
        server.kill();
        folders.kill_agents();
        let notices = transcript.pick(|event| match event {
            Event::NotEnforced(missing) => Some(missing.detail),
            _ => None,
        });
        let is_about_folder = |it: &&String| it.contains("Use harness settings in the folder");
        notices.iter().filter(is_about_folder).count()
    };
    assert_eq!(notices_after_start(1), 0);
    assert_eq!(notices_after_start(2), 0, "the chat is new");

    let agent = folders.data().join("agents").join(chat.to_string());
    let file = agent.join("given.json");
    let mut given: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    let of_this_version = given.as_object_mut().unwrap();
    assert!(of_this_version.remove("knows_folder_settings").is_some());
    fs::write(&file, given.to_string()).unwrap();

    assert_eq!(notices_after_start(3), 1);
    assert_eq!(notices_after_start(4), 1, "it was said before");
}

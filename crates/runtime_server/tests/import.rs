#![allow(clippy::unwrap_used)]

mod server;

use std::collections::BTreeMap;

use runtime_log::Log;
use runtime_protocol::{
    command::{Command, CommandError, ErrorReason, FollowFrom, Reply},
    id::{ChatId, GroupId},
    log::{ChatCreated, ChatFolder, Event},
    raw::RawJson,
    settings::{Role, SettingId},
};
use serde_json::{Value, json};

use crate::server::{
    Client, Folders, Server, Transcript, mock_agent,
    network::{
        WITHIN, change, create_network, finished_turns, join, no_group, paused, prompt, reason,
        wait_until,
    },
};

const GROUP: &str = "3f0c9a52-77aa-4be1-8d15-51b0c6a4de10";

/// A chat as Mycelium's API describes it, which leaves a missing group out.
fn conversation(chat: ChatId, group: Option<&str>) -> Value {
    let mut conversation = json!({
        "id": chat, "cwd": "", "title": "Plan the harbour",
        "status": "done", "created_at": "2026-12-01T08:00:00Z", "archived_at": null,
    });
    if let Some(group) = group {
        conversation["group_id"] = json!(group);
    }

    conversation
}

fn import(client: &mut Client, conversation: &Value, text: &str) -> Result<Reply, CommandError> {
    let events = [
        ("user_message", json!({ "text": text })),
        ("turn_end", json!({ "stop_reason": "end_turn" })),
    ];
    let events = (1..).zip(events).map(|(seq, (kind, payload))| {
        let event = json!({
            "conversation_id": conversation["id"], "seq": seq, "kind": kind,
            "payload": payload, "created_at": "2026-12-01T08:00:01Z",
        });
        RawJson::of(&event).unwrap()
    });
    client.ask(Command::Import {
        conversation: RawJson::of(conversation).unwrap(),
        events: events.collect(),
        images: BTreeMap::new(),
    })
}

fn is_imported(answer: Result<Reply, CommandError>, wanted: ChatId) {
    let answer = answer.unwrap();
    assert!(
        matches!(answer, Reply::Imported { chat, .. } if chat == wanted),
        "{answer:?}"
    );
}

fn created(transcript: &Transcript) -> ChatCreated {
    let mut created = transcript.pick(|event| match event {
        Event::ChatCreated(created) => Some(created),
        _ => None,
    });
    created.remove(0)
}

/// An imported chat has neither a route nor an agent until a person chooses one.
fn choose_agent(client: &mut Client, chat: ChatId) {
    let choice = Command::SetRoute {
        chat,
        route: None,
        agent: Some(mock_agent()),
    };
    client.ask(choice).unwrap();
}

fn everything(client: &mut Client, chat: ChatId) -> Vec<Event> {
    finished_turns(client, chat, 1).events()
}

#[test]
fn an_imported_chat_keeps_its_id_and_messages_and_goes_on_after_a_restart_offline() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = ChatId::generate();

    let answer = import(&mut client, &conversation(chat, None), "Hello");

    is_imported(answer, chat);
    let before = everything(&mut client, chat);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    assert_eq!(client.list(Default::default()), [chat]);
    assert_eq!(everything(&mut client, chat), before);
    let transcript = finished_turns(&mut client, chat, 1);
    assert_eq!(created(&transcript).folder, ChatFolder::Throwaway);
    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    finished_turns(&mut client, chat, 2);
}

#[test]
fn importing_a_chat_again_changes_nothing() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let original = conversation(chat, None);
    is_imported(import(&mut client, &original, "Hello"), chat);
    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    let before = finished_turns(&mut client, chat, 2).events();

    is_imported(import(&mut client, &original, "Hello"), chat);

    let mut archived = original;
    archived["archived_at"] = json!("2026-12-02T08:00:00Z");
    let refused = import(&mut client, &archived, "Hello");
    assert_eq!(reason(refused), ErrorReason::Conflict);
    assert_eq!(finished_turns(&mut client, chat, 2).events(), before);
    let Reply::Chats(chats) = client
        .ask(Command::ListChats {
            tags: Default::default(),
        })
        .unwrap()
    else {
        panic!("expected chats");
    };
    assert!(!chats[0].archived);
}

#[test]
fn a_chat_imported_again_after_a_stop_runs_in_the_folder_that_it_has_now() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let mut original = conversation(chat, None);
    is_imported(import(&mut client, &original, "Hello"), chat);
    server.kill();
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    log.delete_chat(chat).unwrap();
    drop(log);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let folder = tempfile::tempdir().unwrap();
    original["cwd"] = json!(folder.path());

    is_imported(import(&mut client, &original, "Hello"), chat);

    choose_agent(&mut client, chat);
    prompt(&mut client, chat, "go on");
    finished_turns(&mut client, chat, 2);
}

#[test]
fn an_import_never_replaces_another_chat_or_brings_a_deleted_one_back() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    prompt(&mut client, chat, "mine");
    let before = everything(&mut client, chat);

    let refused = import(&mut client, &conversation(chat, None), "Hello");

    assert_eq!(reason(refused), ErrorReason::Conflict);
    assert_eq!(everything(&mut client, chat), before);
    client.ask(Command::DeleteChat { chat }).unwrap();
    let refused = wait_until(
        || reason(import(&mut client, &conversation(chat, None), "Hello")),
        |reason| *reason == ErrorReason::Conflict,
    );
    assert_eq!(refused, ErrorReason::Conflict);
    assert!(client.list(Default::default()).is_empty());
}

#[test]
fn a_chat_that_cannot_be_imported_whole_is_refused_and_leaves_nothing() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let chat = ChatId::generate();
    let mut working = conversation(chat, None);
    working["status"] = json!("working");

    let unfinished = import(&mut client, &working, "Hello");
    let unknown_group = import(&mut client, &conversation(chat, Some(GROUP)), "Hello");

    assert_eq!(reason(unfinished), ErrorReason::InvalidRequest);
    assert_eq!(reason(unknown_group), ErrorReason::NotAllowed);
    assert!(client.list(Default::default()).is_empty());
}

#[test]
fn an_imported_chat_is_in_its_group_and_its_missing_folder_only_stops_new_turns() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let group: GroupId = GROUP.parse().unwrap();
    let mut settings = no_group(&mut client);
    settings.name = "Harbour".to_owned();
    settings.readers = [Some(group)].into();
    change(&mut client, SettingId::Group(Some(group)), &settings).unwrap();
    let chat = ChatId::generate();
    let mut original = conversation(chat, Some(GROUP));
    original["cwd"] = json!("/srv/not-there");

    is_imported(import(&mut client, &original, "Hello"), chat);

    let transcript = finished_turns(&mut client, chat, 1);
    let created = created(&transcript);
    assert_eq!(created.group, Some(group));
    assert_eq!(
        created.folder,
        ChatFolder::Chosen("/srv/not-there".to_owned())
    );
    prompt(&mut client, chat, "go on");
    client.follow_until(chat, |it| !it.pick(paused).is_empty());
}

#[test]
fn an_imported_chat_is_read_on_every_machine_and_its_id_is_taken_there() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    let chat = ChatId::generate();
    let original = conversation(chat, None);

    is_imported(import(&mut on_atlas, &original, "Hello"), chat);

    wait_until(
        || on_orion.follow(chat, FollowFrom::Start),
        |answer| answer.is_ok(),
    )
    .unwrap();
    let there = everything(&mut on_orion, chat);
    assert_eq!(there, everything(&mut on_atlas, chat));
    let other = import(&mut on_orion, &original, "Something else");
    assert_eq!(reason(other), ErrorReason::Conflict);
    assert_eq!(everything(&mut on_atlas, chat), there);
}

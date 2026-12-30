#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, fs};

use runtime_log::Log;
use runtime_protocol::{
    command::Command,
    id::{ChatId, GroupId, Tag, Term, Timestamp},
    log::{AcpMessage, AcpSide, ChatCreated, ChatFolder, Event},
    raw::RawJson,
    search::Source,
    settings::{Group, SettingId},
};
use serde_json::json;

use crate::server::{
    Folders, Server,
    agent::{FINISHES, agent},
    network::{
        WITHIN, change, create_network, finished_turns, found, found_with_tags, no_group, prompt,
        route, start_in_group, wait_until,
    },
    policy::free_throwaway_chats,
};

fn folders() -> Folders {
    let folders = Folders::new();
    folders.install("acp_mock", &agent(FINISHES));
    folders
}

#[test]
fn a_person_finds_what_was_said_in_the_groups_that_are_open_on_this_machine() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let route = route(&mut client);
    let harbour = GroupId::generate();
    let mut group = Group {
        name: "Harbour".to_owned(),
        routes: [route].into(),
        default_route: Some(route),
        ..no_group(&mut client)
    };
    change(&mut client, SettingId::Group(Some(harbour)), &group).unwrap();
    let own = start_in_group(&mut client, None);
    let other = start_in_group(&mut client, Some(harbour));
    for chat in [own, other] {
        prompt(&mut client, chat, "Paint the lighthouse");
    }

    let chats = |client: &mut _| -> BTreeSet<_> {
        let found = found(client, "light paint");
        found.into_iter().map(|it| it.chat).collect()
    };
    wait_until(|| chats(&mut client), |it| *it == [own, other].into());

    group.machines.clear();
    change(&mut client, SettingId::Group(Some(harbour)), &group).unwrap();

    wait_until(|| chats(&mut client), |it| *it == [own].into());
}

/// A chat of an app in which its agent said `text` in this many messages.
fn log_chat(log: &Log, app: &str, at: u64, text: &str, messages: usize) -> ChatId {
    let chat = ChatId::generate();
    let created = ChatCreated {
        group: None,
        folder: ChatFolder::Throwaway,
        tags: [Tag::new(app)].into(),
        route: None,
        agent: None,
        limits: Default::default(),
    };
    log.create_chat(chat, Term::FIRST, Timestamp(at), &created)
        .unwrap();
    let said: Vec<Event> = (0..messages)
        .map(|message| {
            let message = json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "session-1", "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": format!("message-{message}"),
                    "content": { "type": "text", "text": text },
                } },
            });
            let message = RawJson::of(&message).unwrap();
            let from = AcpSide::Agent;
            AcpMessage { from, message }.into()
        })
        .collect();
    log.append(chat, Term::FIRST, Timestamp(at), &said, None)
        .unwrap();
    chat
}

#[test]
fn newer_finds_of_another_app_do_not_hide_those_of_the_tags_asked_for() {
    let folders = folders();
    Server::start(&folders).stop();
    let log = Log::open(folders.data().join("chats.db")).unwrap();
    let wanted = log_chat(&log, "chats", 1_000, "Paint the lighthouse", 1);
    for other in 0..4 {
        log_chat(&log, "swarm", 2_000 + other, "Paint the lighthouse", 3);
    }

    drop(log);
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let mut chats = |tags: &[&str], limit| -> Vec<_> {
        let tags = tags.iter().map(|tag| Tag::new(*tag)).collect();
        let found = found_with_tags(&mut client, "lighthouse", tags, limit);
        found.into_iter().map(|it| it.chat).collect()
    };
    wait_until(|| chats(&[], 500).len(), |count| *count == 13);

    assert!(!chats(&[], 10).contains(&wanted));
    assert_eq!(chats(&["chats"], 10), [wanted]);
    assert!(chats(&["chats", "swarm"], 10).is_empty());
}

#[test]
fn what_an_agent_said_is_found_once_its_turn_has_ended() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    prompt(&mut client, chat, "Paint the lighthouse");
    finished_turns(&mut client, chat, 1);

    let found = wait_until(|| found(&mut client, "done"), |found| !found.is_empty());

    assert_eq!((found[0].chat, found[0].source), (chat, Source::Agent));
    assert_eq!(found[0].extract.text, "done");
}

#[test]
fn a_deleted_chat_is_not_found_any_more_also_after_a_restart() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let [kept, deleted] = ["harbour", "cellar"].map(|place| {
        let chat = client.start_chat();
        prompt(
            &mut client,
            chat,
            &format!("Paint the lighthouse and the {place}"),
        );
        chat
    });
    wait_until(
        || found(&mut client, "lighthouse").len(),
        |count| *count == 2,
    );

    let is_kept = || {
        let index = fs::read(folders.data().join("search.db")).unwrap();
        let mut parts = index.windows("cellar".len());
        parts.any(|part| part == b"cellar")
    };
    assert!(is_kept());

    client.ask(Command::DeleteChat { chat: deleted }).unwrap();

    let chats: Vec<_> = found(&mut client, "lighthouse")
        .iter()
        .map(|it| it.chat)
        .collect();
    assert_eq!(chats, [kept]);
    wait_until(is_kept, |is_kept| !is_kept);

    server.stop();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let found = found(&mut client, "lighthouse");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].chat, kept);
}

#[test]
fn a_server_without_its_index_makes_it_again_from_the_chats() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();
    prompt(&mut client, chat, "Paint the lighthouse");
    finished_turns(&mut client, chat, 1);
    server.stop();
    fs::remove_file(folders.data().join("search.db")).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);

    let found = wait_until(
        || found(&mut client, "lighthouse"),
        |found| !found.is_empty(),
    );
    assert_eq!(found[0].chat, chat);
}

#[test]
fn a_server_whose_index_cannot_be_opened_still_runs_chats() {
    let folders = folders();
    Server::start(&folders).stop();
    let index = folders.data().join("search.db");
    fs::remove_file(&index).unwrap();
    fs::create_dir(&index).unwrap();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let chat = client.start_chat();

    prompt(&mut client, chat, "Paint the lighthouse");

    finished_turns(&mut client, chat, 1);
    let search = Command::SearchChats {
        text: "lighthouse".to_owned(),
        tags: BTreeSet::new(),
        limit: 10,
    };
    let refused = client.ask(search).unwrap_err();
    assert!(refused.message.contains("cannot be searched"));
}

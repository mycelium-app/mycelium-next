#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, mem, path::Path};

use runtime_protocol::{
    backup,
    command::{Command, ErrorReason, FollowFrom, Reply, StartChat},
    id::{ChatId, GroupId, PromptId},
    log::{ChatFolder, Event},
    notifications::Request,
    settings::{GroupPolicy, PlaceChoice, Role, SettingId},
};
use server::{
    Client, Folders, Server,
    network::{
        WITHIN, are_online, change, create_network, finished_turns, found, join, no_group, prompt,
        reason, start_in, start_in_group, wait_until,
    },
    phone::Phone,
};

/// A server in a network of its own, and a client of the person there.
fn atlas(folders: &Folders) -> (Server, Client) {
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");

    (server, client)
}

fn is_closed(mut client: Client) {
    while !client.receive_line().is_empty() {}
}

fn throwaway() -> StartChat {
    StartChat {
        folder: ChatFolder::Throwaway,
        ..start_in(Path::new("/"))
    }
}

#[test]
fn a_chat_is_started_used_and_deleted_from_a_phone() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();

    let chat = start_in_group(&mut app, None);
    prompt(&mut app, chat, "Plan the harbour");
    finished_turns(&mut app, chat, 1);

    assert_eq!(app.list(BTreeSet::new()), [chat]);
    assert_eq!(at_atlas.list(BTreeSet::new()), [chat]);
    let finds = wait_until(|| found(&mut app, "harbour"), |finds| !finds.is_empty());
    assert_eq!(finds[0].chat, chat);
    let archived = true;
    let done = Ok(Reply::Done);
    assert_eq!(app.ask(Command::SetArchived { chat, archived }), done);
    let place = PlaceChoice {
        machine: Some(node),
        policy: None,
    };
    assert_eq!(app.ask(Command::SetPlace { chat, place }), done);
    assert_eq!(app.ask(Command::DeleteChat { chat }), done);
    assert_eq!(app.ask(Command::DeleteChat { chat }), done);
    assert!(at_atlas.list(BTreeSet::new()).is_empty());
}

#[test]
fn a_phone_may_do_nothing_but_use_chats() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let chat = at_atlas.start_chat();
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();
    let group = no_group(&mut at_atlas);

    assert_eq!(
        reason(change(&mut app, SettingId::Group(None), &group)),
        ErrorReason::NotAllowed
    );
    let refused = [
        Command::ListAccounts,
        Command::Invite,
        Command::CreateNetwork {
            name: "orion".to_owned(),
        },
        Command::LeaveNetwork,
        Command::NetworkIdentity,
        Command::ListRelays,
        Command::ListMcpServers,
        Command::CancelSignIn,
        Command::UpdateMachine {
            machine: node.clone(),
        },
        Command::Backup(backup::Request::Read),
        Command::Notifications(Request::SendTest),
        Command::MoveChat {
            chat,
            to: Some(node.clone()),
        },
        Command::SetTags {
            chat,
            tags: BTreeSet::new(),
        },
        Command::StartChat(start_in(folders.home())),
        Command::StartChat(StartChat {
            place: PlaceChoice {
                machine: None,
                policy: Some(GroupPolicy::None),
            },
            ..throwaway()
        }),
        Command::SetPlace {
            chat,
            place: PlaceChoice {
                machine: Some(node),
                policy: Some(GroupPolicy::None),
            },
        },
    ];
    for command in refused {
        let asked = format!("{command:?}");
        assert_eq!(reason(app.ask(command)), ErrorReason::NotAllowed, "{asked}");
    }

    assert_eq!(at_atlas.list(BTreeSet::new()), [chat]);
}

#[test]
fn only_a_viewer_is_served_as_a_phone() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (arbiter, node) = Phone::join(&mut at_atlas, Role::Arbiter);

    let refused = arbiter.connect(&node).err().unwrap();

    assert_eq!(refused.reason, ErrorReason::NotAllowed);
}

#[test]
fn a_phone_that_is_removed_is_cut_off() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let app = phone.connect(&node).unwrap();

    let removed = at_atlas.ask(Command::ChangeSettings {
        changes: vec![(SettingId::Machine(phone.machine()), None)],
        based_on: Vec::new(),
    });

    assert_eq!(removed, Ok(Reply::Done));
    is_closed(app);
}

#[test]
fn a_phone_reaches_no_chat_that_is_out_of_reach_on_its_node() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let chat = at_atlas.start_chat();
    prompt(&mut at_atlas, chat, "Plan the harbour");
    finished_turns(&mut at_atlas, chat, 1);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();
    assert_eq!(app.list(BTreeSet::new()), [chat]);
    let mut group = no_group(&mut at_atlas);
    mem::take(&mut group.machines);

    change(&mut at_atlas, SettingId::Group(None), &group).unwrap();

    wait_until(|| app.list(BTreeSet::new()), Vec::is_empty);
    assert!(found(&mut app, "harbour").is_empty());
    let followed = app.follow(chat, FollowFrom::Start);
    assert_eq!(reason(followed), ErrorReason::NotAllowed);
    let sent = app.ask(Server::prompt(chat, PromptId::generate(), "again"));
    assert_eq!(reason(sent), ErrorReason::NotAllowed);
    let deleted = app.ask(Command::DeleteChat { chat });
    assert_eq!(reason(deleted), ErrorReason::NotAllowed);
    let unknown = StartChat {
        group: Some(GroupId::generate()),
        ..throwaway()
    };
    assert!(app.ask(Command::StartChat(unknown)).is_err());
}

#[test]
fn a_prompt_that_a_phone_sends_again_at_another_node_runs_once() {
    let (first, second) = (Folders::new(), Folders::new());
    let (_atlas, mut at_atlas) = atlas(&first);
    let orion = Server::start(&second);
    let mut at_orion = orion.connect();
    let other = join(&mut at_atlas, &mut at_orion, "orion", Role::ControlPlane);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    wait_until(
        || at_orion.machines(),
        |machines| machines.iter().any(|it| it.machine == phone.machine()),
    );
    phone.reach(&[&node, &other]);
    let mut app = phone.connect(&node).unwrap();
    let chat = start_in_group(&mut app, None);
    let sent = Server::prompt(chat, PromptId::generate(), "once");
    assert_eq!(app.ask(sent.clone()), Ok(Reply::Done));
    drop(app);

    let mut app = phone.connect(&other).unwrap();
    wait_until(|| app.list(BTreeSet::new()), |chats| *chats == [chat]);
    assert_eq!(app.ask(sent), Ok(Reply::Done));
    prompt(&mut app, chat, "twice");

    let transcript = finished_turns(&mut app, chat, 2);
    let queued = transcript.pick(|event| matches!(event, Event::PromptQueued(_)).then_some(()));
    assert_eq!(queued.len(), 2);
}

#[test]
fn a_phone_without_connections_rests() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (phone, _) = Phone::join(&mut at_atlas, Role::Viewer);
    let machine = phone.machine();

    phone.rest();

    let machines = wait_until(|| at_atlas.machines(), are_online(&["atlas"]));
    let resting = machines.iter().filter(|it| it.is_resting);
    let resting: Vec<_> = resting.map(|it| &it.machine).collect();
    assert_eq!(resting, [&machine]);
}

#[test]
fn a_chat_that_never_was_is_not_found_on_a_phone() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();

    let sent = Server::prompt(ChatId::generate(), PromptId::generate(), "hello");

    assert_eq!(reason(app.ask(sent)), ErrorReason::ChatNotFound);
}

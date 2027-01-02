#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, mem, path::Path};

use runtime_protocol::{
    app::{self, OpenedBy},
    backup,
    command::{Command, ErrorReason, FromServer, Reply, StartChat},
    desktop::{self, State},
    id::{ChatId, GroupId, MachineId, McpServerId, PromptId, Tag},
    log::{ChatFolder, Event},
    mcp::Secret,
    notifications::Request,
    settings::{GroupPolicy, PlaceChoice, Role, SettingId},
};
use serde_json::json;
use server::{
    Client, Folders, Server,
    app::{App, passes_on, received},
    network::{
        WITHIN, are_online, change, create_network, finished_turns, found, join, machine_settings,
        moved, no_group, prompt, reason, start_in, start_in_group, wait_until,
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
fn a_phone_may_do_nothing_but_use_chats_and_apps() {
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
        Command::App(app::Command::AttachDesktop {
            ticket: Secret::new("made up".to_owned()),
        }),
        Command::App(app::Command::PrepareTerminal {
            chat,
            command: None,
        }),
        Command::App(app::Command::OpenPersonChannel {
            server: McpServerId::generate(),
        }),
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
    phone.until_removed(&node);
}

#[test]
fn a_phone_reads_a_chat_that_no_machine_may_run_but_sends_it_nothing() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let chat = at_atlas.start_chat();
    prompt(&mut at_atlas, chat, "Plan the harbour");
    let newest = finished_turns(&mut at_atlas, chat, 1).mark(3);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();
    assert_eq!(app.list(BTreeSet::new()), [chat]);
    let mut group = no_group(&mut at_atlas);
    mem::take(&mut group.machines);

    change(&mut at_atlas, SettingId::Group(None), &group).unwrap();

    let sent = wait_until(
        || app.ask(Server::prompt(chat, PromptId::generate(), "again")),
        Result::is_err,
    );
    assert_eq!(reason(sent), ErrorReason::NotAllowed);
    assert_eq!(app.list(BTreeSet::new()), [chat]);
    assert!(!found(&mut app, "harbour").is_empty());
    finished_turns(&mut app, chat, 1);
    let earlier = app.ask(Command::ReadEarlier {
        chat,
        before: newest,
        count: 10,
        back_to: None,
    });
    assert!(matches!(earlier, Ok(Reply::Earlier(_))), "{earlier:?}");
    let unknown = StartChat {
        group: Some(GroupId::generate()),
        ..throwaway()
    };
    assert!(app.ask(Command::StartChat(unknown)).is_err());
}

#[test]
fn a_phone_goes_on_with_a_chat_that_has_left_its_node() {
    let (first, second) = (Folders::new(), Folders::new());
    let (_atlas, mut at_atlas) = atlas(&first);
    let (_orion, _at_orion, other) = orion(&mut at_atlas, &second);
    let chat = at_atlas.start_chat();
    prompt(&mut at_atlas, chat, "one");
    finished_turns(&mut at_atlas, chat, 1);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();
    app.wait_at_most(WITHIN);
    let mut group = no_group(&mut at_atlas);
    group.machines = [other.clone()].into();
    change(&mut at_atlas, SettingId::Group(None), &group).unwrap();

    prompt(&mut app, chat, "two");
    moved(&mut at_atlas, chat, &other, 2);

    prompt(&mut app, chat, "three");
    finished_turns(&mut app, chat, 3);
    assert_eq!(app.list(BTreeSet::new()), [chat]);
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

/// The worker orion in the network of atlas.
fn orion(at_atlas: &mut Client, folders: &Folders) -> (Server, Client, MachineId) {
    let server = Server::start(folders);
    let mut client = server.connect();
    let machine = join(at_atlas, &mut client, "orion", Role::Worker);

    (server, client, machine)
}

fn remove(client: &mut Client, machine: MachineId) {
    let removed = client.ask(Command::ChangeSettings {
        changes: vec![(SettingId::Machine(machine), None)],
        based_on: Vec::new(),
    });
    assert_eq!(removed, Ok(Reply::Done));
}

/// Waits until the server of an app has heard of a channel by `by`, and if `is_over` also
/// of its end.
fn hears(app: &Path, by: &OpenedBy, is_over: bool) {
    received(app, |got| {
        let events = || {
            got.iter().filter_map(|message| match message {
                FromServer::App(event) => Some(event),
                _ => None,
            })
        };
        let opened = events().find_map(|event| match event {
            app::Event::ChannelOpened { channel, by: it } if it == by => Some(*channel),
            _ => None,
        });
        opened.is_some_and(|opened| {
            !is_over
                || events().any(|event| {
                    matches!(event, app::Event::ChannelClosed { channel, .. } if *channel == opened)
                })
        })
    });
}

#[test]
fn a_phone_starts_a_chat_in_a_folder_and_tags_and_moves_one() {
    let (first, second) = (Folders::new(), Folders::new());
    let (_atlas, mut at_atlas) = atlas(&first);
    let (_orion, _at_orion, other) = orion(&mut at_atlas, &second);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();
    let in_folder = start_in(first.home());
    let chat = in_folder.chat;
    let tags = BTreeSet::from([Tag::new("notes")]);

    app.ask(Command::StartChat(in_folder)).unwrap();
    let tagged = Command::SetTags {
        chat,
        tags: tags.clone(),
    };
    app.ask(tagged).unwrap();
    assert_eq!(at_atlas.list(tags), [chat]);

    let chat = start_in_group(&mut app, None);
    let to = Some(other);
    assert_eq!(app.ask(Command::MoveChat { chat, to }), Ok(Reply::Done));
}

#[test]
fn a_phone_uses_apps_on_every_machine_until_it_is_removed() {
    let (first, second) = (Folders::new(), Folders::new());
    let notes = [&first, &second].map(|folders| folders.install_app("notes", &passes_on()));
    let (_atlas, mut at_atlas) = atlas(&first);
    let (_orion, _at_orion, other) = orion(&mut at_atlas, &second);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let mut app = phone.connect(&node).unwrap();

    for (machine, notes) in [None, Some(other)].into_iter().zip(&notes) {
        let mut channel = App::open_on(machine, notes.clone(), &mut app);
        channel.ask(&mut app, Command::ListMachines).unwrap();
    }

    let by = OpenedBy::Phone {
        phone: phone.machine(),
        through: node,
    };
    for notes in &notes {
        hears(notes, &by, false);
    }

    remove(&mut at_atlas, phone.machine());

    for notes in &notes {
        hears(notes, &by, true);
    }
}

#[test]
fn a_phone_sees_desktops_on_allowed_machines_until_it_is_removed() {
    let (first, second) = (Folders::new(), Folders::new());
    let (_atlas, mut at_atlas) = atlas(&first);
    let (_orion, mut at_orion, _) = orion(&mut at_atlas, &second);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let (chat_at_atlas, chat_at_orion) = (at_atlas.start_chat(), at_orion.start_chat());
    let open = |chat| {
        let mut desktop = phone.connect(&node).unwrap();
        let opens = || {
            desktop = phone.connect(&node).unwrap();
            desktop.ask(Command::App(app::Command::OpenDesktop { chat }))
        };
        wait_until(opens, Result::is_ok).unwrap();
        let shown: desktop::Event = serde_json::from_str(&desktop.receive_line()).unwrap();
        let (state, has_control) = (State::Off, false);
        assert_eq!(shown, desktop::Event::State { state, has_control });
        desktop
    };
    let (of_atlas, of_orion) = (open(chat_at_atlas), open(chat_at_orion));
    let mut without_atlas = no_group(&mut at_atlas);
    without_atlas.machines.remove(&node);

    change(&mut at_atlas, SettingId::Group(None), &without_atlas).unwrap();
    is_closed(of_atlas);
    let again = open(chat_at_orion);

    remove(&mut at_atlas, phone.machine());
    [of_orion, again].into_iter().for_each(is_closed);
}

#[test]
fn a_viewer_that_asks_a_worker_directly_is_cut_off_once_it_is_removed() {
    let (first, second) = (Folders::new(), Folders::new());
    let notes = second.install_app("notes", &passes_on());
    let (_atlas, mut at_atlas) = atlas(&first);
    let (_orion, mut at_orion, other) = orion(&mut at_atlas, &second);
    let chat = at_orion.start_chat();
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    wait_until(
        || at_orion.machines(),
        |machines| machines.iter().any(|it| it.machine == phone.machine()),
    );
    phone.reach(&[&node, &other]);
    let desktop = phone
        .ask_directly(&other, "desktop", &json!([chat, false]))
        .unwrap();
    let question = json!({ "app": "notes", "is_server": false });
    let channel = phone
        .ask_directly(&other, "app_channel", &question)
        .unwrap();
    let by = OpenedBy::Window(Some(phone.machine()));
    hears(&notes, &by, false);

    remove(&mut at_atlas, phone.machine());
    hears(&notes, &by, true);
    phone.until_closed(desktop);
    phone.until_closed(channel);
}

#[test]
fn a_phone_uses_servers_as_a_person_only_with_the_right_to_change_settings() {
    let folders = Folders::new();
    let (_server, mut at_atlas) = atlas(&folders);
    let (phone, node) = Phone::join(&mut at_atlas, Role::Viewer);
    let server = McpServerId::generate();
    let asked = Command::App(app::Command::OpenPersonChannel { server });
    let mut app = phone.connect(&node).unwrap();
    assert_eq!(reason(app.ask(asked.clone())), ErrorReason::NotAllowed);
    let id = SettingId::Machine(phone.machine());
    let mut willow = machine_settings(&mut at_atlas, &phone.machine());

    willow.can_change_settings = true;
    change(&mut at_atlas, id.clone(), &willow).unwrap();
    is_closed(app);
    let mut app = phone.connect(&node).unwrap();
    assert_ne!(reason(app.ask(asked)), ErrorReason::NotAllowed);

    willow.can_change_settings = false;
    change(&mut at_atlas, id, &willow).unwrap();
    is_closed(app);
}

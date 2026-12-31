//! No test here shows a desktop that runs. Those of `runtime_sandbox` start one.
#![allow(clippy::unwrap_used)]

mod server;

use std::{fs, os::unix::fs::symlink, path::Path};

use runtime_protocol::{
    app,
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    desktop::{Command as Asked, Event, Request, State},
    id::{ChatId, MachineId},
    mcp::Secret,
    settings::{Role, SettingId},
};

use crate::server::{
    Client, Folders, Server, kill,
    network::{
        WITHIN, change, create_network, join, machine_settings, no_group, reason, start_in,
        wait_until,
    },
    policy::{free_throwaway_chats, isolated, limit_all_chats},
};

fn open(chat: ChatId) -> Command {
    Command::App(app::Command::OpenDesktop { chat })
}

fn attach(ticket: &Secret) -> Command {
    let ticket = ticket.clone();
    Command::App(app::Command::AttachDesktop { ticket })
}

/// A window's own connection to the desktop.
fn opened(server: &Server, chat: ChatId) -> Client {
    let mut window = server.connect();
    window.ask(open(chat)).unwrap();
    window
}

fn next_event(desktop: &mut Client) -> Event {
    serde_json::from_str(&desktop.receive_line()).unwrap()
}

fn shows(state: State) -> Event {
    Event::State {
        state,
        has_control: false,
    }
}

fn is_closed(desktop: &mut Client) {
    while !desktop.receive_line().is_empty() {}
}

fn allow_desktops(client: &mut Client, machine: &MachineId) {
    let mut settings = machine_settings(client, machine);
    settings.vnc = true;
    change(client, SettingId::Machine(machine.clone()), &settings).unwrap();
}

fn install_desktop(folders: &Folders) {
    let ran = folders.home().join("desktop_ran");
    let script = format!("#!/bin/sh\necho run >> '{}'\n", ran.display());
    for program in ["sway", "wayvnc"] {
        folders.install(program, &script);
    }
}

/// The server of an app that asks for the desktop of `chat` each time the test writes a
/// line to `ask`, and keeps what it gets.
fn asks_for_desktops(chat: ChatId) -> String {
    let hello = serde_json::to_string(&FromClient::Hello { version: VERSION }).unwrap();
    let command = open(chat);
    let request = serde_json::to_string(&FromClient::Request { id: 1, command }).unwrap();
    format!(
        "#!/bin/sh
printf '%s\\n' '{hello}'
/usr/bin/mkfifo ask
while read -r _; do printf '%s\\n' '{request}'; done <> ask &
asking=$!
trap 'kill $asking; exit 0' TERM
echo $$ > process
while IFS= read -r line; do printf '%s\\n' \"$line\" >> received; done
kill $asking
"
    )
}

/// Has the app's server ask once more, and returns its newest answer.
fn asked_by_app(app: &Path) -> Result<Reply, CommandError> {
    let answers = || {
        let text = fs::read_to_string(app.join("received")).unwrap_or_default();
        let lines = text.split_inclusive('\n');
        let whole = lines.filter(|line| line.ends_with('\n'));
        let messages = whole.map(|line| serde_json::from_str(line).unwrap());
        let answers = messages.filter_map(|message| match message {
            FromServer::Answer { result, .. } => Some(result),
            _ => None,
        });
        answers.collect::<Vec<_>>()
    };
    wait_until(|| app.join("process").exists(), |is_ready| *is_ready);
    let before = answers().len();
    fs::write(app.join("ask"), "\n").unwrap();
    wait_until(answers, |answers| answers.len() > before).remove(before)
}

fn ticket_from(app: &Path) -> Secret {
    match asked_by_app(app).unwrap() {
        Reply::App(app::Reply::DesktopTicket { ticket }) => ticket,
        reply => panic!("expected a ticket, got {reply:?}"),
    }
}

#[test]
fn a_window_sees_that_desktops_are_off_until_the_machine_allows_them() {
    let folders = Folders::new();
    install_desktop(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);
    assert_eq!(next_event(&mut desktop), shows(State::Off));

    allow_desktops(&mut client, &atlas);

    while next_event(&mut desktop) != shows(State::None) {}
}

#[test]
fn a_window_reads_which_programs_a_desktop_lacks() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    allow_desktops(&mut client, &atlas);
    let chat = client.start_chat();

    let mut desktop = opened(&server, chat);

    let missing = ["sway", "wayvnc"].map(str::to_owned).to_vec();
    assert_eq!(next_event(&mut desktop), shows(State::Missing(missing)));
}

#[test]
fn a_desktop_uses_programs_that_are_named_for_it_and_not_in_path() {
    let folders = Folders::new();
    let packaged = Folders::new();
    install_desktop(&packaged);
    let programs = packaged.home().join("bin");
    let variable = "MYCELIUM_RUNTIME_DESKTOP_PATH";
    let server = Server::start_with_variable(&folders, variable, programs.to_str().unwrap());
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    allow_desktops(&mut client, &atlas);
    let chat = client.start_chat();

    let mut desktop = opened(&server, chat);

    assert_eq!(next_event(&mut desktop), shows(State::None));
}

#[test]
fn a_desktop_of_a_chat_with_a_policy_does_not_start_where_nothing_hides_it() {
    let folders = Folders::new();
    install_desktop(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    allow_desktops(&mut client, &atlas);
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);
    assert_eq!(next_event(&mut desktop), shows(State::None));

    desktop.send(&Request::Command(Asked::Start));

    let reason = loop {
        if let Event::Error { message } = next_event(&mut desktop) {
            break message;
        }
    };
    assert!(reason.contains("cannot keep its agent away"), "{reason}");
    assert!(!folders.home().join("desktop_ran").exists());

    let mut later = opened(&server, chat);
    while next_event(&mut later)
        != (Event::Error {
            message: reason.clone(),
        })
    {}
}

#[test]
fn each_failed_start_is_in_the_log_once_and_names_no_folder() {
    let folders = Folders::new();
    install_desktop(&folders);
    let (server, log) = Server::start_with_log(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    limit_all_chats(&mut client, &isolated());
    let atlas = client.machines().remove(0).machine;
    allow_desktops(&mut client, &atlas);
    let places = tempfile::tempdir().unwrap();
    let places = places.path().canonicalize().unwrap();
    let [work, private] = ["work", "private"].map(|name| places.join(name));
    fs::create_dir(&work).unwrap();
    fs::create_dir(&private).unwrap();
    let start = start_in(&work);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    fs::remove_dir(&work).unwrap();
    symlink(&private, &work).unwrap();
    let mut desktop = opened(&server, chat);
    let mut fails = || {
        desktop.send(&Request::Command(Asked::Start));
        loop {
            if let Event::Error { message } = next_event(&mut desktop) {
                break message;
            }
        }
    };

    let reason = fails();
    assert_eq!(fails(), reason);

    let line = format!("Chat {chat}: {reason}");
    let logged = || fs::read_to_string(&log).unwrap();
    let logged = wait_until(logged, |logged| logged.matches(&line).count() >= 2);
    assert_eq!(logged.matches(&line).count(), 2);
    assert!(
        reason.contains("may not use one of its folders"),
        "{reason}"
    );
    assert!(!logged.contains(places.to_str().unwrap()), "{logged}");
}

#[test]
fn a_desktop_that_is_off_refuses_to_start_and_stays_open() {
    let folders = Folders::new();
    install_desktop(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let atlas = client.machines().remove(0).machine;
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);
    assert_eq!(next_event(&mut desktop), shows(State::Off));

    desktop.send(&Request::Command(Asked::Start));

    let refused = next_event(&mut desktop);
    assert!(matches!(refused, Event::Error { .. }), "{refused:?}");
    allow_desktops(&mut client, &atlas);
    while next_event(&mut desktop) != shows(State::None) {}
}

#[test]
fn a_request_right_behind_the_first_one_reaches_the_desktop() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let command = open(client.start_chat());
    let mut desktop = server.connect();

    desktop.send(&FromClient::Request { id: 1, command });
    desktop.send(&Request::Command(Asked::Start));

    let opened = desktop.receive();
    assert!(
        matches!(opened, FromServer::Answer { result: Ok(_), .. }),
        "{opened:?}"
    );
    while !matches!(next_event(&mut desktop), Event::Error { .. }) {}
}

#[test]
fn a_desktop_of_a_chat_without_a_policy_starts_where_nothing_hides_it() {
    let folders = Folders::new().with_sandbox();
    install_desktop(&folders);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let atlas = client.machines().remove(0).machine;
    allow_desktops(&mut client, &atlas);
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);

    desktop.send(&Request::Command(Asked::Start));

    let ran = folders.home().join("desktop_ran");
    wait_until(|| ran.exists(), |has_run| *has_run);
}

#[test]
fn a_desktop_closes_once_its_chat_gets_a_policy() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    free_throwaway_chats(&mut client);
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);

    limit_all_chats(&mut client, &isolated());

    is_closed(&mut desktop);
    assert_eq!(next_event(&mut opened(&server, chat)), shows(State::Off));
}

#[test]
fn a_desktop_needs_a_connection_of_its_own() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = client.start_chat();

    let refused = client.ask(open(chat));

    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    assert_eq!(client.list(Default::default()), [chat]);
}

#[test]
fn an_app_whose_manifest_allows_it_opens_a_desktop_with_a_ticket_that_works_once() {
    let folders = Folders::new();
    let chat = ChatId::generate();
    let screens = folders.install_app_with("screens", &asks_for_desktops(chat), true);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    client.start_chat_as(chat);

    let ticket = ticket_from(&screens);
    let mut desktop = server.connect();
    desktop.ask(attach(&ticket)).unwrap();

    assert_eq!(next_event(&mut desktop), shows(State::Off));
    let again = server.connect().ask(attach(&ticket));
    assert_eq!(reason(again), ErrorReason::NotAllowed);
    assert_ne!(ticket_from(&screens), ticket);
}

#[test]
fn a_ticket_and_its_desktop_end_with_the_server_that_asked() {
    let folders = Folders::new();
    let chat = ChatId::generate();
    let screens = folders.install_app_with("screens", &asks_for_desktops(chat), true);
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    client.start_chat_as(chat);
    let [used, unused] = [(); 2].map(|()| ticket_from(&screens));
    let mut desktop = server.connect();
    desktop.ask(attach(&used)).unwrap();

    let process = fs::read_to_string(screens.join("process")).unwrap();
    kill("-KILL", &[process.trim().parse().unwrap()]);

    is_closed(&mut desktop);
    let late = server.connect().ask(attach(&unused));
    assert_eq!(reason(late), ErrorReason::NotAllowed);
}

#[test]
fn an_app_whose_manifest_does_not_allow_it_gets_no_desktop_whatever_its_name() {
    let folders = Folders::new();
    let chat = ChatId::generate();
    let app = folders.install_app("workspaces", &asks_for_desktops(chat));
    let _server = Server::start(&folders);

    assert_eq!(reason(asked_by_app(&app)), ErrorReason::NotAllowed);
}

#[test]
fn a_desktop_is_seen_from_another_machine_until_the_chat_moves() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let to = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_atlas.start_chat();
    let mut desktop = orion.connect();
    let opens = || {
        desktop = orion.connect();
        desktop.ask(open(chat))
    };
    wait_until(opens, Result::is_ok).unwrap();
    assert_eq!(next_event(&mut desktop), shows(State::Off));

    on_atlas
        .ask(Command::MoveChat { chat, to: Some(to) })
        .unwrap();

    is_closed(&mut desktop);
}

#[test]
fn a_desktop_closes_once_its_machine_may_not_run_the_chat() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let chat = client.start_chat();
    let mut desktop = opened(&server, chat);
    let mut group = no_group(&mut client);
    group.machines.clear();

    change(&mut client, SettingId::Group(None), &group).unwrap();

    is_closed(&mut desktop);
    let refused = server.connect().ask(open(chat));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
}

#[test]
fn a_desktop_closes_once_the_machine_of_its_viewer_may_not_open_the_chat() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let viewer = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_atlas.start_chat();
    let mut desktop = orion.connect();
    let opens = || {
        desktop = orion.connect();
        desktop.ask(open(chat))
    };
    wait_until(opens, Result::is_ok).unwrap();
    let mut group = no_group(&mut on_atlas);
    group.machines.remove(&viewer);

    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();

    is_closed(&mut desktop);
}

#[test]
fn a_desktop_closes_once_its_machine_was_cut_off_for_too_long() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let chat = on_orion.start_chat();
    let mut desktop = orion.connect();
    let opens = || {
        desktop = orion.connect();
        desktop.ask(open(chat))
    };
    wait_until(opens, Result::is_ok).unwrap();
    desktop.wait_at_most(WITHIN);

    atlas.kill();

    is_closed(&mut desktop);
}

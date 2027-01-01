#![allow(clippy::unwrap_used)]

#[allow(dead_code)]
#[path = "../../runtime_notify/tests/bus/mod.rs"]
mod bus;
mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr},
    os::unix::net::UnixStream,
};

use bus::{Notification, PrivateBus, Server as Desktop};
use runtime_mesh::{Priority, SecretKey};
use runtime_protocol::{
    command::{Command, ErrorReason, MachineSummary, Reply, StartChat},
    id::{ChatId, PromptId, Tag},
    log::{AcpSide, ChatFolder, Entry, Event},
    notifications::{Level, Notifications, Request},
    raw::RawJson,
    settings::{Relays, Role, SettingId},
};
use serde_json::{Value, json};
use server::{
    Client, Folders, Server,
    app::passes_on,
    mock_agent,
    network::{
        are_online, change, create_network, finished_turns, join, join_as, prompt, reason,
        start_relay, wait_until,
    },
    phone::Phone,
    policy::{isolated, limit_throwaway_chats},
};
use tokio::runtime::Runtime;

const CAPABILITIES: &[&str] = &["actions", "body"];

fn saying(text: &str) -> Folders {
    with_app(Folders::with_script(
        json!({ "turns": [[{ "say": { "text": text } }]] }),
    ))
}

fn hanging() -> Folders {
    with_app(Folders::with_script(json!({ "turns": [[{ "hang": {} }]] })))
}

/// A stand-in for the program of Chats, which writes down how it was started.
fn with_app(folders: Folders) -> Folders {
    let started = folders.home().join("started");
    let script = format!("#!/bin/sh\necho \"$@\" > '{}'\n", started.display());
    folders.install("chats_app", &script);
    folders
}

fn start_on(folders: &Folders, bus: &PrivateBus) -> Server {
    let programs = folders.home().join("bin");
    Server::start_with_variables(
        folders,
        &[
            ("DBUS_SESSION_BUS_ADDRESS", &bus.address()),
            ("MYCELIUM_RUNTIME_APP_PROGRAMS", programs.to_str().unwrap()),
        ],
    )
}

fn start_chat(client: &mut Client) -> ChatId {
    let chat = ChatId::generate();
    let started = client.ask(Command::StartChat(StartChat {
        chat,
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::from([Tag::new("chat")]),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        agent: Some(mock_agent()),
        repository: None,
    }));
    started.unwrap();
    chat
}

fn run_turn(client: &mut Client, chat: ChatId, text: &str) {
    let sent = Server::prompt(chat, PromptId::generate(), text);
    client.ask(sent).unwrap();
    finished_turns(client, chat, 1);
}

fn notify(client: &mut Client, request: Request) -> Result<Reply, ErrorReason> {
    let answer = client.ask(Command::Notifications(request));
    answer.map_err(|error| error.reason)
}

/// A turn that goes on, whose sandbox asks for a site.
fn ask_for_site(folders: &Folders, client: &mut Client, host: &str) -> (ChatId, UnixStream) {
    let chat = start_chat(client);
    prompt(client, chat, "go");
    client.follow_until(chat, |transcript| {
        let mut events = transcript.events().into_iter();
        events.any(|event| matches!(event, Event::PromptAccepted(_)))
    });

    (chat, ask_from_sandbox(folders, chat, host))
}

fn ask_from_sandbox(folders: &Folders, chat: ChatId, host: &str) -> UnixStream {
    let socket = folders.runtime().join("sandbox").join(chat.to_string());
    let socket = socket.join("ask.sock");
    let mut sandbox = wait_until(|| UnixStream::connect(&socket).ok(), Option::is_some).unwrap();
    let question = json!({ "site": { "host": host, "port": 443 } });
    writeln!(sandbox, "{question}").unwrap();

    sandbox
}

fn verdict(sandbox: UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(sandbox).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// A server with a policy under which a sandbox asks its person.
fn asking(folders: &Folders, bus: &PrivateBus) -> (Server, Client) {
    let server = start_on(folders, bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    limit_throwaway_chats(&mut client, &isolated());

    (server, client)
}

async fn question(desktop: &mut Desktop) -> Notification {
    let shown = desktop.notification().await;

    assert_eq!(shown.title, "go");
    shown
}

#[tokio::test(flavor = "multi_thread")]
async fn a_finished_chat_gives_one_notification_that_opens_its_app() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    let chat = start_chat(&mut client);

    run_turn(&mut client, chat, "go");
    let shown = desktop.notification().await;

    assert_eq!(shown.app, "Chats");
    assert_eq!(
        shown.hint::<String>("desktop-entry").unwrap(),
        "mycelium-chats"
    );
    assert_eq!(shown.title, "go");
    assert_eq!(shown.text, "Finished: All done.");
    assert_eq!(shown.actions, ["default", "Open"]);

    desktop.action(shown.id, "default").await;
    let started = folders.home().join("started");
    let arguments = wait_until(
        || fs::read_to_string(&started).unwrap_or_default(),
        |written| written.ends_with('\n'),
    );
    assert_eq!(arguments.trim(), format!("--chat {chat}"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_allow_once_lets_the_chat_go_on() {
    let folders = hanging();
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (_server, mut client) = asking(&folders, &bus);

    let (_chat, sandbox) = ask_for_site(&folders, &mut client, "example.com");
    let shown = question(&mut desktop).await;

    assert_eq!(
        shown.text,
        "May this chat open example.com? The site is not in the list of this chat's policy."
    );
    assert_eq!(
        shown.actions,
        [
            "default",
            "Open",
            "allow_once",
            "Allow once",
            "reject",
            "Deny"
        ]
    );
    desktop.action(shown.id, "allow_once").await;
    assert_eq!(verdict(sandbox), json!({ "allow": true }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_deny_refuses() {
    let folders = hanging();
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (_server, mut client) = asking(&folders, &bus);

    let (_chat, sandbox) = ask_for_site(&folders, &mut client, "example.com");
    let shown = question(&mut desktop).await;
    desktop.action(shown.id, "reject").await;

    assert_eq!(verdict(sandbox), json!({ "allow": false }));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_older_question_is_told_again_once_a_newer_one_is_answered() {
    let folders = hanging();
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (_server, mut client) = asking(&folders, &bus);

    let (chat, first) = ask_for_site(&folders, &mut client, "example.com");
    let older = question(&mut desktop).await;
    let second = ask_from_sandbox(&folders, chat, "example.org");
    let newer = question(&mut desktop).await;
    assert!(newer.text.contains("example.org"));
    assert_eq!(desktop.closed().await, older.id);

    desktop.action(newer.id, "allow_once").await;
    assert_eq!(verdict(second), json!({ "allow": true }));
    let again = question(&mut desktop).await;
    assert_eq!(again.text, older.text);

    desktop.action(again.id, "reject").await;
    assert_eq!(verdict(first), json!({ "allow": false }));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_too_long_to_read_in_full_has_no_buttons() {
    let folders = hanging();
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (_server, mut client) = asking(&folders, &bus);
    let host = format!("{}.example.com", "a".repeat(240));

    let (_chat, _sandbox) = ask_for_site(&folders, &mut client, &host);
    let shown = question(&mut desktop).await;

    assert_eq!(shown.actions, ["default", "Open"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_answer_in_a_client_closes_the_notification() {
    let folders = hanging();
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (_server, mut client) = asking(&folders, &bus);
    let (chat, _sandbox) = ask_for_site(&folders, &mut client, "example.com");
    let shown = question(&mut desktop).await;
    let is_request =
        |event: &Event| matches!(event, Event::AcpMessage(acp) if acp.from == AcpSide::Runtime);
    let transcript = client.follow_until(chat, |transcript| {
        transcript.events().iter().any(is_request)
    });
    let mut entries = transcript.entries().iter();
    let request = entries.find(|entry| is_request(&entry.read().unwrap().unwrap()));

    let result = json!({ "outcome": { "outcome": "selected", "optionId": "allow_once" } });
    let answer = Command::AnswerAgent {
        chat,
        request: request.unwrap().mark(),
        result: RawJson::of(&result).unwrap(),
    };
    client.ask(answer).unwrap();

    assert_eq!(desktop.closed().await, shown.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_of_the_agent_answered_in_a_client_closes_the_notification() {
    let turns = json!([[{ "question": { "message": "Which branch?" } }]]);
    let folders = with_app(Folders::with_script(json!({ "turns": turns })));
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    let chat = start_chat(&mut client);
    prompt(&mut client, chat, "go");
    let shown = question(&mut desktop).await;
    assert_eq!(shown.text, "Has a question: Which branch?");
    assert_eq!(shown.actions, ["default", "Open"]);

    let is_request = |entry: &&Entry| entry.data.as_str().contains("elicitation/create");
    let transcript = client.follow_until(chat, |transcript| {
        transcript.entries().iter().any(|entry| is_request(&entry))
    });
    let request = transcript.entries().iter().find(is_request).unwrap().mark();
    let result = json!({ "action": "accept", "content": { "answer": "main" } });
    let answer = Command::AnswerAgent {
        chat,
        request,
        result: RawJson::of(&result).unwrap(),
    };
    client.ask(answer).unwrap();

    assert_eq!(desktop.closed().await, shown.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chat_in_front_is_not_told_and_opening_one_closes_its_notification() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    let in_front = start_chat(&mut client);
    let other = start_chat(&mut client);
    let request = Request::InFront {
        chat: Some(in_front),
    };
    assert_eq!(notify(&mut client, request), Ok(Reply::Done));

    run_turn(&mut client, in_front, "first");
    run_turn(&mut client, other, "second");
    let shown = desktop.notification().await;
    assert_eq!(shown.title, "second");

    let request = Request::InFront { chat: Some(other) };
    assert_eq!(notify(&mut client, request), Ok(Reply::Done));
    assert_eq!(desktop.closed().await, shown.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_that_is_told_only_when_needed_says_nothing_of_a_finished_chat() {
    let folders = with_app(Folders::with_script(json!({ "turns": [
        [{ "say": { "text": "All done." } }],
    ] })));
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let setting = Notifications {
        groups: BTreeMap::new(),
        no_group: Level::OnlyWhenNeeded,
        sound: false,
    };
    change(&mut client, Notifications::setting_id(), &setting).unwrap();
    let unreadable = change(
        &mut client,
        Notifications::setting_id(),
        &json!({ "sound": 1 }),
    );
    assert_eq!(reason(unreadable), ErrorReason::InvalidRequest);
    limit_throwaway_chats(&mut client, &isolated());
    let finished = start_chat(&mut client);
    run_turn(&mut client, finished, "finished");

    let script = json!({ "turns": [[{ "hang": {} }]] });
    fs::write(folders.home().join("script.json"), script.to_string()).unwrap();
    let (_chat, _sandbox) = ask_for_site(&folders, &mut client, "example.com");

    let shown = question(&mut desktop).await;
    assert!(shown.hint::<bool>("suppress-sound").unwrap());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_tells_nothing_again() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "first");
    assert_eq!(desktop.notification().await.title, "first");
    server.stop();

    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    let other = start_chat(&mut client);
    run_turn(&mut client, other, "second");

    assert_eq!(desktop.notification().await.title, "second");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_desktop_chats_go_on_and_a_test_says_why() {
    let folders = saying("All done.");
    let server = Server::start(&folders);
    let mut client = server.connect();
    let chat = start_chat(&mut client);

    run_turn(&mut client, chat, "go");

    assert_eq!(
        notify(&mut client, Request::SendTest),
        Err(ErrorReason::Unavailable)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn only_the_machine_used_last_shows_a_notification() {
    let (first, second) = (saying("All done."), saying("All done."));
    let (bus, other_bus) = (PrivateBus::started(), PrivateBus::started());
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let mut other_desktop = Desktop::start(&other_bus, CAPABILITIES).await;
    let (atlas, orion) = (start_on(&first, &bus), start_on(&second, &other_bus));
    let (mut at_atlas, mut at_orion) = (atlas.connect(), orion.connect());
    let mut without_window = atlas.connect();
    create_network(&mut at_atlas, "atlas");
    join(&mut at_atlas, &mut at_orion, "orion", Role::ControlPlane);
    notify(&mut at_orion, Request::InFront { chat: None }).unwrap();

    let chat = start_chat(&mut without_window);
    run_turn(&mut without_window, chat, "go");

    assert_eq!(other_desktop.notification().await.title, "go");

    notify(&mut at_atlas, Request::InFront { chat: None }).unwrap();
    let chat = start_chat(&mut without_window);
    run_turn(&mut without_window, chat, "second");
    assert_eq!(desktop.notification().await.title, "second");
}

#[tokio::test(flavor = "multi_thread")]
async fn opening_a_chat_on_a_worker_closes_its_notification_elsewhere() {
    let (first, second) = (saying("All done."), saying("All done."));
    let (bus, other_bus) = (PrivateBus::started(), PrivateBus::started());
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (atlas, orion) = (start_on(&first, &bus), start_on(&second, &other_bus));
    let (mut at_atlas, mut at_orion) = (atlas.connect(), orion.connect());
    create_network(&mut at_atlas, "atlas");
    join(&mut at_atlas, &mut at_orion, "orion", Role::Worker);
    let chat = start_chat(&mut at_atlas);
    run_turn(&mut at_atlas, chat, "go");
    let shown = desktop.notification().await;

    notify(&mut at_orion, Request::InFront { chat: Some(chat) }).unwrap();

    assert_eq!(desktop.closed().await, shown.id);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_that_cannot_answer_says_so() {
    let (first, second) = (hanging(), hanging());
    let (bus, other_bus) = (PrivateBus::stopped(), PrivateBus::started());
    let mut desktop = Desktop::start(&other_bus, CAPABILITIES).await;
    let (atlas, mut at_atlas) = asking(&first, &bus);
    let orion = start_on(&second, &other_bus);
    let mut at_orion = orion.connect();
    join(&mut at_atlas, &mut at_orion, "orion", Role::ControlPlane);
    let (_chat, _sandbox) = ask_for_site(&first, &mut at_atlas, "example.com");
    let shown = question(&mut desktop).await;

    drop(atlas);
    wait_until(|| at_orion.machines(), are_online(&["orion"]));
    desktop.action(shown.id, "allow_once").await;

    let refused = question(&mut desktop).await;
    assert!(refused.text.starts_with("Not answered: "), "{refused:?}");
    assert_eq!(refused.actions, ["default", "Open"]);
}

#[test]
fn a_machine_can_neither_show_nor_withdraw_what_is_not_its_own() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let running = Runtime::new().unwrap();
    let mut desktop = running.block_on(Desktop::start(&bus, CAPABILITIES));
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "go");
    running.block_on(desktop.notification());
    let secret = SecretKey::generate();
    let (willow, atlas) = join_as(&mut client, &running, secret, "willow", Role::Arbiter);
    let ask = |question: Value| -> Value {
        let question = question.to_string();
        let asked = willow.ask(&atlas, "notice", Priority::Normal, question.as_bytes());
        let answer = running.block_on(asked).unwrap();
        serde_json::from_slice(&answer).unwrap()
    };

    let show = ask(json!({ "show": {
        "chat": chat,
        "app": "chat",
        "title": "go",
        "text": "May this chat open example.com?",
        "about": { "position": 1, "term": 1 },
        "is_question": true,
        "question": null,
        "sound": false,
    } }));
    assert_eq!(show, json!({ "Ok": "cannot_show" }));
    assert_eq!(ask(json!({ "when_used": chat })), json!({ "Ok": null }));
    assert!(ask(json!({ "seen": chat })).get("Err").is_some());

    assert!(desktop.nothing_closed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_without_a_notification_server_leaves_it_to_the_next() {
    let (first, second) = (saying("All done."), saying("All done."));
    let (bus, other_bus) = (PrivateBus::started(), PrivateBus::started());
    let mut desktop = Desktop::start(&bus, CAPABILITIES).await;
    let (atlas, orion) = (start_on(&first, &bus), start_on(&second, &other_bus));
    let (mut at_atlas, mut at_orion) = (atlas.connect(), orion.connect());
    create_network(&mut at_atlas, "atlas");
    join(&mut at_atlas, &mut at_orion, "orion", Role::ControlPlane);
    notify(&mut at_orion, Request::InFront { chat: None }).unwrap();

    let chat = start_chat(&mut at_atlas);
    run_turn(&mut at_atlas, chat, "go");

    assert_eq!(desktop.notification().await.title, "go");
}

fn told_chat(asked: &Value) -> Option<ChatId> {
    serde_json::from_value(asked["show"]["chat"].clone()).ok()
}

#[test]
fn a_phone_is_told_of_a_chat_until_a_person_opens_it() {
    let folders = saying("All done.");
    let bus = PrivateBus::stopped();
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let (phone, _) = Phone::join(&mut client, Role::Viewer);

    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "go");

    let asked = phone.next_notice(&json!({ "Ok": null }));
    assert_eq!(asked, json!({ "when_used": chat }));
    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
    assert_eq!(asked["show"]["title"], "go");
    assert_eq!(asked["show"]["needs_person"], false);

    notify(&mut client, Request::InFront { chat: Some(chat) }).unwrap();
    let asked = phone.next_notice(&json!({ "Ok": null }));
    assert_eq!(asked, json!({ "withdraw": chat }));
}

#[test]
fn a_phone_is_told_of_the_chats_of_every_app() {
    let folders = saying("All done.");
    folders.install_app("notes", &passes_on());
    let bus = PrivateBus::stopped();
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let (phone, _) = Phone::join(&mut client, Role::Viewer);
    let chat = start_chat(&mut client);
    let tags = BTreeSet::from([Tag::new("notes")]);
    client.ask(Command::SetTags { chat, tags }).unwrap();

    run_turn(&mut client, chat, "go");

    phone.next_notice(&json!({ "Ok": null }));
    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
    assert_eq!(asked["show"]["app"], "notes");
}

#[test]
fn a_phone_that_has_the_chat_open_closes_its_notification_on_the_desktop() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let running = Runtime::new().unwrap();
    let mut desktop = running.block_on(Desktop::start(&bus, CAPABILITIES));
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let (phone, node) = Phone::join(&mut client, Role::Viewer);

    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "go");
    let asked = phone.next_notice(&json!({ "Ok": null }));
    assert_eq!(asked, json!({ "when_used": chat }));
    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
    let shown = running.block_on(desktop.notification());

    let mut app = phone.connect(&node).unwrap();
    notify(&mut app, Request::InFront { chat: Some(chat) }).unwrap();

    assert_eq!(running.block_on(desktop.closed()), shown.id);
}

#[test]
fn only_the_desktop_in_use_makes_a_sound_and_the_phone_does_if_it_cannot_tell() {
    let folders = saying("All done.");
    let bus = PrivateBus::started();
    let running = Runtime::new().unwrap();
    let mut desktop = running.block_on(Desktop::start(&bus, CAPABILITIES));
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let sound = Notifications {
        sound: true,
        ..Notifications::default()
    };
    change(&mut client, Notifications::setting_id(), &sound).unwrap();
    let (phone, _) = Phone::join(&mut client, Role::Viewer);
    notify(&mut client, Request::InFront { chat: None }).unwrap();
    let unused = json!({ "Ok": null });

    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "first");
    assert_eq!(phone.next_notice(&unused), json!({ "when_used": chat }));
    assert_eq!(running.block_on(desktop.notification()).title, "first");
    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
    assert_eq!(asked["show"]["sound"], false);

    drop(desktop);
    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "second");
    assert_eq!(phone.next_notice(&unused), json!({ "when_used": chat }));
    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
    assert_eq!(asked["show"]["sound"], true);
}

#[test]
fn a_resting_phone_is_called_again_once_its_relay_is_back() {
    let folders = saying("All done.");
    let bus = PrivateBus::stopped();
    let relays_run = Runtime::new().unwrap();
    let anywhere = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let (relay, address) = relays_run.block_on(start_relay(anywhere));
    let port = relay.http_addr().unwrap();
    let server = start_on(&folders, &bus);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let relays = Relays {
        addresses: vec![address.clone()],
        use_public: false,
    };
    let setting = SettingId::Named("relays".to_owned());
    change(&mut client, setting, &relays).unwrap();
    let (phone, node) = Phone::join(&mut client, Role::Viewer);
    let willow = phone.machine();
    let resting = phone.rest();
    let rests = |machines: &Vec<MachineSummary>| {
        let mut machines = machines.iter();
        machines.any(|it| it.machine == willow && it.is_resting)
    };
    wait_until(|| client.machines(), rests);
    relays_run.block_on(relay.shutdown()).unwrap();

    let chat = start_chat(&mut client);
    run_turn(&mut client, chat, "go");
    wait_until(|| client.machines(), |machines| !rests(machines));
    let (_relay, _) = relays_run.block_on(start_relay(port));
    let phone = resting.wake_when_called(&address.parse().unwrap(), &node);

    let asked = phone.next_notice(&json!({ "Ok": "shown" }));
    assert_eq!(told_chat(&asked), Some(chat), "{asked}");
}

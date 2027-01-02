#![allow(clippy::unwrap_used)]

use runtime_client::app::{
    RequestError, Runtime, refuse_unread,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    app::{self, ChannelId, Event, OpenedBy},
    command::{Command, ErrorReason, FromServer, Reply},
    id::{AppId, ChatId, GroupId, MachineId, McpServerId},
    mcp,
    raw::RawJson,
    settings::Role,
};
use tokio::sync::mpsc::UnboundedReceiver;

type Messages = UnboundedReceiver<FromServer>;

fn network() -> (PretendRuntime, AppId, MachineId, MachineId) {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let willow = runtime.add_machine("willow", Role::Worker);
    (runtime, AppId::new("swarm"), atlas, willow)
}

#[test]
fn a_request_that_cannot_be_read_is_refused_under_its_number() {
    let refuse = |message: &str, number: &str| {
        let message = RawJson::parse(message.to_owned()).unwrap();
        refuse_unread(&message, number, "Swarm")
    };
    let words = "The Swarm server is a different version from the app that asked and does not \
                 know this request. Update and restart Mycelium Runtime on the server's machine, \
                 then open the app again.";
    let refused = |number| Some((number, words.to_owned()));

    assert_eq!(refuse(r#"{"id":5,"request":{"new":{}}}"#, "id"), refused(5));
    assert_eq!(
        refuse(r#"{"ask":{"id":6,"request":"new"}}"#, "id"),
        refused(6)
    );
    assert_eq!(
        refuse(r#"{"act":{"request":7,"action":{}}}"#, "request"),
        refused(7)
    );
    for without in [
        r#"{"id":-5}"#,
        r#"{"id":"5"}"#,
        r#"{"ask":{"id":5},"more":1}"#,
        r#"{"new":{}}"#,
        r#""open""#,
    ] {
        assert_eq!(refuse(without, "id"), None, "{without}");
    }
}

fn next(messages: &mut Messages) -> Option<Event> {
    match messages.try_recv().ok()? {
        FromServer::App(event) => Some(event),
        other => panic!("{other:?} is not about an app"),
    }
}

async fn open(
    from: &Runtime,
    app: &AppId,
    machine: Option<&MachineId>,
) -> Result<ChannelId, ErrorReason> {
    let command = app::Command::OpenChannel {
        app: app.clone(),
        machine: machine.cloned(),
    };
    match from.request(Command::App(command)).await {
        Ok(Reply::App(app::Reply::ChannelOpened { channel })) => Ok(channel),
        Err(RequestError::Refused(error)) => Err(error.reason),
        other => panic!("{other:?} does not answer open_channel"),
    }
}

async fn say(from: &Runtime, channel: ChannelId, message: &str) -> Result<Reply, RequestError> {
    let message = RawJson::parse(message.to_owned()).unwrap();
    let command = app::Command::Send { channel, message };
    from.request(Command::App(command)).await
}

fn opened(messages: &mut Messages) -> (ChannelId, OpenedBy) {
    match next(messages) {
        Some(Event::ChannelOpened { channel, by }) => (channel, by),
        other => panic!("{other:?} does not open a channel"),
    }
}

fn heard(messages: &mut Messages, on: ChannelId) -> String {
    match next(messages) {
        Some(Event::Message { channel, message }) if channel == on => message.as_str().to_owned(),
        other => panic!("{other:?} is not a message on {on:?}"),
    }
}

#[tokio::test]
async fn a_window_and_a_server_on_another_machine_talk_in_order() {
    let (runtime, app, atlas, willow) = network();
    let (server, mut at_server) = runtime.start_server(&app, &willow);
    next(&mut at_server);
    let (window, mut at_window) = runtime.open_window(&atlas);

    let from_window = open(&window, &app, Some(&willow)).await.unwrap();
    let (from_server, by) = opened(&mut at_server);
    assert_eq!(by, OpenedBy::Window(Some(atlas)));

    say(&window, from_window, "1").await.unwrap();
    say(&window, from_window, r#"{ "b": 2 }"#).await.unwrap();
    say(&server, from_server, "3").await.unwrap();
    assert_eq!(heard(&mut at_server, from_server), "1");
    assert_eq!(heard(&mut at_server, from_server), r#"{ "b": 2 }"#);
    assert_eq!(heard(&mut at_window, from_window), "3");

    let close = app::Command::CloseChannel {
        channel: from_window,
    };
    window.request(Command::App(close)).await.unwrap();
    let closed = Event::ChannelClosed {
        channel: from_server,
        reason: None,
    };
    assert_eq!(next(&mut at_server), Some(closed));
    assert!(say(&server, from_server, "4").await.is_err());
}

#[tokio::test]
async fn a_server_reaches_its_own_app_only() {
    let (runtime, app, atlas, willow) = network();
    let (server, _messages) = runtime.start_server(&app, &atlas);
    let (_other, mut at_other) = runtime.start_server(&app, &willow);
    next(&mut at_other);
    let memories = AppId::new("memories");
    let _memories = runtime.start_server(&memories, &atlas);

    assert!(open(&server, &app, Some(&willow)).await.is_ok());
    assert_eq!(opened(&mut at_other).1, OpenedBy::Server(atlas));
    assert_eq!(
        open(&server, &memories, None).await,
        Err(ErrorReason::NotAllowed)
    );
}

#[tokio::test]
async fn a_window_cannot_use_the_store() {
    let (runtime, _app, atlas, _willow) = network();
    let (window, _messages) = runtime.open_window(&atlas);

    let RequestError::Refused(error) = window.list(None, "").await.unwrap_err() else {
        panic!("the connection was lost");
    };
    assert_eq!(error.reason, ErrorReason::NotAllowed);
}

#[tokio::test]
async fn losing_a_machine_closes_the_channels_to_it() {
    let (runtime, app, atlas, willow) = network();
    let (_server, mut at_server) = runtime.start_server(&app, &willow);
    next(&mut at_server);
    let (window, mut at_window) = runtime.open_window(&atlas);
    let channel = open(&window, &app, Some(&willow)).await.unwrap();
    opened(&mut at_server);

    runtime.cut_off(&willow);

    for messages in [&mut at_window, &mut at_server] {
        let Some(Event::ChannelClosed { reason, .. }) = next(messages) else {
            panic!("an end was not told");
        };
        assert!(reason.is_some());
    }
    assert!(say(&window, channel, "1").await.is_err());
    assert_eq!(
        open(&window, &app, Some(&willow)).await,
        Err(ErrorReason::Unavailable)
    );
    let (at_home, _messages) = runtime.open_window(&willow);
    assert!(open(&at_home, &app, None).await.is_ok());
}

#[tokio::test]
async fn a_stopped_server_loses_its_connection_and_its_channels() {
    let (runtime, app, atlas, _willow) = network();
    let (server, mut at_server) = runtime.start_server(&app, &atlas);
    let (window, mut at_window) = runtime.open_window(&atlas);
    open(&window, &app, None).await.unwrap();

    runtime.stop_server(&app, &atlas);

    assert!(matches!(
        next(&mut at_window),
        Some(Event::ChannelClosed { .. })
    ));
    assert!(matches!(
        server.list(None, "").await,
        Err(RequestError::Disconnected)
    ));
    while at_server.recv().await.is_some() {}
    assert_eq!(
        open(&window, &app, None).await,
        Err(ErrorReason::Unavailable)
    );
}

#[tokio::test]
async fn a_message_over_one_mebibyte_is_refused() {
    let (runtime, app, atlas, _willow) = network();
    let _server = runtime.start_server(&app, &atlas);
    let (window, _messages) = runtime.open_window(&atlas);
    let channel = open(&window, &app, None).await.unwrap();
    let of_size = |size: usize| format!("\"{}\"", "m".repeat(size - 2));

    assert!(say(&window, channel, &of_size(1 << 20)).await.is_ok());
    let refused = say(&window, channel, &of_size((1 << 20) + 1)).await;
    let Err(RequestError::Refused(error)) = refused else {
        panic!("the message was sent");
    };
    assert_eq!(error.reason, ErrorReason::TooLarge);
}

#[tokio::test]
async fn a_machine_may_open_only_its_own_groups() {
    let (runtime, app, atlas, willow) = network();
    let work = GroupId::generate();
    runtime.set_group(Some(work), group("Work", [&atlas]));
    let (server, mut messages) = runtime.start_server(&app, &atlas);
    let may_open = async |machine, group| server.may_open(machine, group).await.unwrap();

    assert!(may_open(Some(&atlas), Some(work)).await);
    assert!(!may_open(Some(&willow), Some(work)).await);
    assert!(may_open(Some(&willow), None).await);
    assert!(!may_open(Some(&atlas), Some(GroupId::generate())).await);

    runtime.set_in_network(&atlas, false);
    while next(&mut messages).is_some() {}
    assert!(may_open(None, Some(work)).await);
    assert!(!may_open(Some(&willow), Some(work)).await);
}

#[tokio::test]
async fn a_control_plane_node_may_open_every_group_and_runs_only_its_own() {
    let (runtime, app, atlas, willow) = network();
    let work = Some(GroupId::generate());
    runtime.set_group(work, group("Work", [&willow]));
    let (server, _messages) = runtime.start_server(&app, &atlas);
    let (worker, _messages) = runtime.start_server(&app, &willow);

    assert!(server.may_open(None, work).await.unwrap());
    assert!(worker.may_open(Some(&atlas), work).await.unwrap());
    assert!(!server.may_run(work).await.unwrap());
    assert!(worker.may_run(work).await.unwrap());
    assert!(
        !server
            .may_open(None, Some(GroupId::generate()))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_viewer_may_open_every_group_that_exists_while_it_is_in_the_network() {
    let (runtime, app, atlas, _willow) = network();
    let phone = runtime.add_machine("orion", Role::Viewer);
    let work = GroupId::generate();
    runtime.set_group(Some(work), group("Work", [&atlas]));
    let (server, _messages) = runtime.start_server(&app, &atlas);
    let may_open = async |machine, group| server.may_open(Some(machine), group).await.unwrap();

    assert!(may_open(&phone, Some(work)).await);
    assert!(!may_open(&phone, Some(GroupId::generate())).await);
    assert!(!may_open(&MachineId::new("removed"), Some(work)).await);
}

#[tokio::test]
async fn a_server_hears_which_phone_opened_a_channel() {
    let (runtime, app, atlas, _willow) = network();
    let phone = runtime.add_machine("orion", Role::Viewer);
    let (_server, mut at_server) = runtime.start_server(&app, &atlas);
    next(&mut at_server);
    let (window, _messages) = runtime.open_phone(&phone, &atlas);
    open(&window, &app, None).await.unwrap();

    let through = atlas;
    assert_eq!(opened(&mut at_server).1, OpenedBy::Phone { phone, through });
}

#[tokio::test]
async fn a_machine_that_is_cut_off_learns_of_a_changed_group_afterwards() {
    let (runtime, app, atlas, willow) = network();
    let work = GroupId::generate();
    runtime.set_group(Some(work), group("Work", [&atlas, &willow]));
    let (server, mut messages) = runtime.start_server(&app, &atlas);
    server.request(Command::FollowNetwork).await.unwrap();
    runtime.cut_off(&atlas);
    while messages.try_recv().is_ok() {}

    runtime.set_group(Some(work), group("Work", [&atlas]));
    assert!(messages.try_recv().is_err());
    assert!(server.may_open(Some(&willow), Some(work)).await.unwrap());

    runtime.reconnect(&atlas);
    let in_reach = FromServer::App(Event::StoreInReach(true));
    assert_eq!(messages.try_recv().unwrap(), in_reach);
    assert_eq!(messages.try_recv().unwrap(), FromServer::NetworkChanged);
    assert!(!server.may_open(Some(&willow), Some(work)).await.unwrap());
}

#[tokio::test]
async fn a_program_runs_in_the_folder_of_a_chat_on_its_machine() {
    let (runtime, app, atlas, willow) = network();
    let (server, _messages) = runtime.start_server(&app, &atlas);
    let (elsewhere, _messages) = runtime.start_server(&app, &willow);
    let folder = tempfile::tempdir().unwrap();
    let chat = ChatId::generate();
    runtime.set_folder(chat, &atlas, folder.path());
    let prepare = |command: &[&str]| {
        let command = command.iter().map(|part| (*part).to_owned()).collect();
        Command::App(app::Command::PrepareTerminal {
            chat,
            command: Some(command),
        })
    };

    let reply = server.request(prepare(&["touch", "made here"])).await;
    let Ok(Reply::App(app::Reply::Terminal(terminal))) = reply else {
        panic!("{reply:?} is not a program");
    };
    let status = std::process::Command::new(terminal.program)
        .args(terminal.arguments)
        .env_clear()
        .envs(terminal.environment)
        .current_dir(terminal.folder)
        .status();

    assert!(status.unwrap().success());
    assert!(folder.path().join("made here").exists());
    assert!(server.request(prepare(&[])).await.is_err());
    assert!(elsewhere.request(prepare(&["true"])).await.is_err());
}

#[tokio::test]
async fn what_only_a_person_does_is_refused_for_a_server() {
    let (runtime, app, atlas, _willow) = network();
    let (server, _messages) = runtime.start_server(&app, &atlas);
    runtime.answer_with(|_, _| Ok(Reply::Done));

    let RequestError::Refused(error) = server.request(Command::LeaveNetwork).await.unwrap_err()
    else {
        panic!("the connection was lost");
    };
    assert_eq!(error.reason, ErrorReason::NotAllowed);
    let sign_in = mcp::Request::CancelSignIn {
        server: McpServerId::of_app(&app),
    };
    assert!(server.request(Command::Mcp(sign_in)).await.is_err());
    assert_eq!(
        server.request(Command::ListRoutes).await.unwrap(),
        Reply::Done
    );
}

#[tokio::test]
async fn a_server_hears_of_changes_to_the_network_and_what_the_test_sends() {
    let (runtime, app, atlas, _willow) = network();
    let (server, mut messages) = runtime.start_server(&app, &atlas);
    next(&mut messages);
    server.request(Command::FollowNetwork).await.unwrap();

    runtime.set_group(Some(GroupId::generate()), group("Work", [&atlas]));
    assert_eq!(messages.try_recv().unwrap(), FromServer::NetworkChanged);

    for _ in 0..1000 {
        runtime.send(&app, &atlas, FromServer::NetworkChanged);
    }
    assert!(server.request(Command::ReadSettings).await.is_ok());
    while messages.try_recv().is_ok() {}

    let sent = FromServer::ChatGone {
        chat: ChatId::generate(),
    };
    runtime.send(&app, &atlas, sent.clone());
    assert_eq!(messages.try_recv().unwrap(), sent);
}

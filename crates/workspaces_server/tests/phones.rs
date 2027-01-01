#![allow(clippy::unwrap_used)]

mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_client::app::{refuse_unread, testing::group};
use runtime_protocol::{
    app,
    command::{Command, FromServer},
    id::{AppId, ChatId, GroupId, MachineId, PromptId},
    raw::RawJson,
    settings::Role,
};
use serde::Deserialize;
use serde_json::json;
use support::Folder;
use tokio::{io::AsyncReadExt, time::timeout};
use workspaces_protocol::{
    APP, files,
    message::{AssistantLook, Reply, Request, Size, ToWindow, What},
    record::{AssistantId, Key},
};
use world::{Window, World};

fn add_phone(world: &World) -> MachineId {
    world.runtime.add_machine("willow", Role::Viewer)
}

fn size() -> Size {
    Size {
        rows: 24,
        columns: 80,
    }
}

fn hello(group: Option<GroupId>, assistant: AssistantId) -> Request {
    Request::WriteToAssistant {
        group,
        assistant,
        prompt: PromptId::generate(),
        content: RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap(),
    }
}

/// An assistant that works on this machine.
async fn add_assistant(window: &mut Window, machine: &MachineId) -> AssistantId {
    let assistant = AssistantId::generate();
    let look = AssistantLook {
        name: "Release captain".to_owned(),
        icon: "rocket".to_owned(),
        colour: "violet".to_owned(),
        route: None,
        machine: Some(machine.clone()),
    };
    window
        .change(What::SaveAssistant { assistant, look })
        .await
        .unwrap();
    assistant
}

fn rename(chat: ChatId) -> What {
    What::Rename {
        chat,
        name: Some("Webhooks".to_owned()),
    }
}

async fn sees_records(phone: &mut Window) -> bool {
    let messages = phone.everything().await;
    messages
        .iter()
        .any(|message| matches!(message, ToWindow::Item { .. }))
}

#[tokio::test]
async fn a_phone_does_what_a_window_does() {
    let world = World::new();
    let folder = Folder::repository();
    let chat = world.add_chat(folder.path());
    let willow = add_phone(&world);
    let mut phone = world.phone(&willow).await;

    phone.ask(Request::Follow).await.unwrap();
    phone.change(rename(chat)).await.unwrap();
    phone.item(&Key::Workspace(chat), |_| true).await;
    let request = files::Request::List {
        path: String::new(),
    };
    let listed = phone.ask(Request::Files { chat, request }).await;
    assert!(matches!(listed, Ok(Reply::Files(_))), "{listed:?}");
    let opened = phone
        .ask(Request::OpenTerminal { chat, size: size() })
        .await;
    assert!(matches!(opened, Ok(Reply::Terminal(_))), "{opened:?}");
}

#[tokio::test]
async fn a_terminal_ends_once_the_group_is_closed() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let willow = add_phone(&world);
    let mut phone = world.phone(&willow).await;
    let open = Request::OpenTerminal { chat, size: size() };
    phone.ask(open).await.unwrap();

    let orion = world.runtime.add_machine("orion", Role::Worker);
    world
        .runtime
        .set_group(world.group, group("Work", [&orion]));

    while !matches!(phone.next().await, ToWindow::TerminalEnded { .. }) {}
}

#[tokio::test]
async fn a_folder_is_watched_only_while_the_group_is_open() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let willow = add_phone(&world);
    let mut phone = world.phone(&willow).await;
    let is_changed = |message: &ToWindow| matches!(message, ToWindow::FolderChanged { .. });
    phone
        .ask(Request::Watch { chat: Some(chat) })
        .await
        .unwrap();
    let writing = async {
        let mut text = String::new();
        loop {
            text.push('x');
            folder.write("notes.txt", &text);
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    };
    let first = async { while !is_changed(&phone.next().await) {} };
    tokio::select! {
        () = first => {}
        () = writing => {}
    }

    let orion = world.runtime.add_machine("orion", Role::Worker);
    world
        .runtime
        .set_group(world.group, group("Work", [&orion]));
    folder.write("plan.txt", "hidden");
    let hears = async { while !is_changed(&phone.next().await) {} };
    timeout(Duration::from_secs(8), hears).await.unwrap_err();

    let open = group("Work", [&world.atlas]);
    world.runtime.set_group(world.group, open);
    while !is_changed(&phone.next().await) {}
}

#[tokio::test]
async fn a_terminal_takes_no_more_input_once_the_channel_of_the_phone_is_closed() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let willow = add_phone(&world);
    let mut phone = world.phone(&willow).await;
    let open = Request::OpenTerminal { chat, size: size() };
    let Reply::Terminal(terminal) = phone.ask(open).await.unwrap() else {
        panic!("no terminal");
    };
    let typed = |text: &str| Request::Type {
        terminal,
        bytes: STANDARD.encode(text),
    };
    let held = folder.path().join("held");
    let hold = "mkfifo held; exec 3<>held; echo re''ady; exec sleep 1000\n";
    phone.ask(typed(hold)).await.unwrap();
    let mut output = Vec::new();
    while !String::from_utf8_lossy(&output).contains("ready") {
        if let ToWindow::Output { bytes, .. } = phone.next().await {
            output.extend(STANDARD.decode(bytes).unwrap());
        }
    }

    let mut alive = tokio::fs::File::open(&held).await.unwrap();
    phone
        .ask(typed(&"touch late\n".repeat(20_000)))
        .await
        .unwrap();
    phone.close().await;

    let mut rest = Vec::new();
    let ended = timeout(Duration::from_secs(30), alive.read_to_end(&mut rest)).await;
    assert!(ended.is_ok(), "the terminal goes on");
    assert!(!folder.path().join("late").exists());
}

#[tokio::test(start_paused = true)]
async fn a_phone_sees_a_group_while_the_machine_it_goes_through_is_in_it() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::Worker);
    let chat = world.add_chat(Folder::empty().path());
    let willow = add_phone(&world);
    let mut inside = world.window().await;
    inside.change(rename(chat)).await.unwrap();
    world
        .runtime
        .set_group(world.group, group("Work", [&orion]));
    let mut phone = world.phone(&willow).await;
    phone.ask(Request::Follow).await.unwrap();

    assert!(!sees_records(&mut phone).await);
    phone.change(rename(chat)).await.unwrap_err();
    let request = files::Request::List {
        path: String::new(),
    };
    let listed = phone.ask(Request::Files { chat, request }).await;
    listed.unwrap_err();

    let open = group("Work", [&world.atlas]);
    world.runtime.set_group(world.group, open);
    phone.item(&Key::Workspace(chat), |_| true).await;
    world
        .runtime
        .set_group(world.group, group("Work", [&orion]));
    while !matches!(phone.next().await, ToWindow::Gone { .. }) {}
}

#[tokio::test(start_paused = true)]
async fn a_machine_outside_the_network_is_no_phone() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut phone = world.phone(&MachineId::new("removed")).await;

    phone.change(rename(chat)).await.unwrap_err();
}

#[tokio::test(start_paused = true)]
async fn a_phone_cannot_import_or_ask_what_only_servers_may() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let willow = add_phone(&world);
    let mut phone = world.phone(&willow).await;
    let command = vec!["true".to_owned()];
    let requests = [
        Request::FindToImport,
        Request::RunOnDesktop { chat, command },
    ];

    for request in requests {
        let refused = phone.ask(request).await.unwrap_err();
        assert!(refused.contains("may not use"), "{refused}");
    }

    let start = Request::StartAssistant {
        group: world.group,
        assistant: AssistantId::generate(),
    };
    let refused = phone.ask_for(&willow, start).await.unwrap_err();
    assert!(refused.contains("may not use"), "{refused}");
}

#[tokio::test(start_paused = true)]
async fn an_assistant_on_another_machine_answers_a_phone() {
    let world = World::new();
    let willow = add_phone(&world);
    let orion = world.runtime.add_machine("orion", Role::Worker);
    let all = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, all);
    world.start_server(&orion);
    let mut phone = world.phone(&willow).await;
    let assistant = add_assistant(&mut phone, &orion).await;

    let written = phone.ask(hello(world.group, assistant)).await;

    assert!(matches!(written, Ok(Reply::Started { .. })), "{written:?}");
    assert_eq!(world.prompts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn another_machine_hears_which_phone_asks() {
    let world = World::new();
    let willow = add_phone(&world);
    let orion = world.runtime.add_machine("orion", Role::ControlPlane);
    let all = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, all.clone());
    let mut window = world.window().await;
    let assistant = add_assistant(&mut window, &world.atlas).await;
    let mut server = world.server_on(&orion).await;
    let removed = MachineId::new("removed");
    let greet = || hello(world.group, assistant);

    server.ask_for(&removed, greet()).await.unwrap_err();
    world
        .runtime
        .set_group(world.group, group("Work", [&world.atlas]));
    server.ask_for(&willow, greet()).await.unwrap_err();
    world.runtime.set_group(world.group, all);
    server.ask_for(&willow, Request::Follow).await.unwrap_err();
    assert_eq!(world.started().len(), 0);

    server.ask_for(&willow, greet()).await.unwrap();
    assert_eq!(world.started().len(), 1);
}

/// The requests that 0.13 knows and a server passes on.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
enum OlderRequest {
    StartAssistant(serde::de::IgnoredAny),
    WriteToAssistant(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct FromOlder {
    id: u64,
    request: OlderRequest,
}

#[tokio::test(start_paused = true)]
async fn an_older_machine_refuses_what_a_phone_asks() {
    let world = World::new();
    let willow = add_phone(&world);
    let orion = world.runtime.add_machine("orion", Role::Worker);
    let all = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, all);
    let (older, mut messages) = world.runtime.start_server(&AppId::new(APP), &orion);
    let answering = tokio::spawn(async move {
        let mut understood = Vec::new();
        while let Some(message) = messages.recv().await {
            let FromServer::App(app::Event::Message { channel, message }) = message else {
                continue;
            };
            let is_understood = message.read::<FromOlder>().is_ok();
            understood.push(is_understood);
            let result = match is_understood {
                true => Ok(Reply::Done),
                false => Err(refuse_unread(&message, "id", "Workspaces").unwrap().1),
            };
            let answer = ToWindow::Answer { id: 0, result };
            let message = RawJson::of(&answer).unwrap();
            let send = Command::App(app::Command::Send { channel, message });
            older.request(send).await.unwrap();
            if understood.len() == 2 {
                break;
            }
        }

        understood
    });
    let mut phone = world.phone(&willow).await;
    let assistant = add_assistant(&mut phone, &orion).await;
    let refused = phone.ask(hello(world.group, assistant)).await.unwrap_err();
    assert!(refused.contains("Update and restart"), "{refused}");

    let mut window = world.window().await;
    drop(window.ask(hello(world.group, assistant)).await);
    assert_eq!(answering.await.unwrap(), [false, true]);
}

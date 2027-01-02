#![allow(clippy::unwrap_used)]

mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::{collections::BTreeSet, os::unix::fs::symlink, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_client::app::testing::group;
use runtime_protocol::{
    command::ChatSummary,
    id::{AccountId, AppId, ChatId, GroupId, PromptId, Tag, Timestamp},
    log::{ChatFolder, Status, TurnOutcome},
    raw::RawJson,
    settings::{Percent, PlaceChoice, Role},
    usage::UsageWindow,
};
use serde_json::json;
use support::Folder;
use tokio::time::advance;
use workspaces_protocol::{
    APP, ASSISTANT_TAG, TAG,
    files::{self, Preview},
    git::{self, State},
    message::{
        AssistantLook, MOST_OUTPUT_WAITING, Reply, Request, SecretValue, Size, ToWindow, What,
    },
    record::{
        AssistantId, GoalLimits, GoalState, Item, Key, Repeats, Schedule, ScheduleId, Secret,
        StepState, WorkflowId, WorkflowState,
    },
};
use world::{START, World};

const MINUTE: Duration = Duration::from_secs(60);

fn look(name: &str) -> AssistantLook {
    AssistantLook {
        name: name.to_owned(),
        icon: "rocket".to_owned(),
        colour: "violet".to_owned(),
        route: None,
        machine: None,
    }
}

/// At 08:30 UTC.
fn daily(message: &str) -> Schedule {
    Schedule {
        name: "Morning check".to_owned(),
        message: message.to_owned(),
        repeats: Repeats::Daily,
        minute: 8 * 60 + 30,
        since: Timestamp(START),
        is_paused: false,
    }
}

fn hello() -> RawJson {
    RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap()
}

#[tokio::test(start_paused = true)]
async fn windows_get_every_record_and_each_change() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut first = world.window().await;
    first.ask(Request::Follow).await.unwrap();
    let rename = What::Rename {
        chat,
        name: Some("Webhooks".to_owned()),
    };
    first.change(rename).await.unwrap();
    first
        .item(
            &Key::Workspace(chat),
            |item| matches!(item, Item::Workspace(workspace) if workspace.name.is_some()),
        )
        .await;

    let mut second = world.window().await;
    second.ask(Request::Follow).await.unwrap();

    second.item(&Key::Workspace(chat), |_| true).await;
}

#[tokio::test(start_paused = true)]
async fn a_change_keeps_what_a_newer_version_added_to_the_record() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::ControlPlane);
    let both = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, both);
    let store = world.store_on(&orion);
    let mut window = world.window().await;
    let (chat, assistant) = (ChatId::generate(), AssistantId::generate());
    let schedule = ScheduleId::generate();
    let rename = |name: &str| What::Rename {
        chat,
        name: Some(name.to_owned()),
    };
    let save = |name: &str| What::SaveAssistant {
        assistant,
        look: look(name),
    };
    let plan = |message: &str| What::SaveSchedule {
        assistant,
        schedule,
        to: daily(message),
    };
    let site_token = |value: &str| What::SaveSecret {
        assistant,
        name: "SITE_TOKEN".to_owned(),
        value: SecretValue(value.to_owned()),
    };
    let goal = What::SetGoal {
        chat,
        text: "Every webhook test passes".to_owned(),
        limits: GoalLimits::default(),
    };
    let changes = [
        (
            Key::Workspace(chat),
            "",
            rename("Hooks"),
            rename("Webhooks"),
        ),
        (Key::Goal(chat), "", goal, What::PauseGoal { chat }),
        (Key::Assistant(assistant), "", save("Release"), save("Ship")),
        (
            Key::Schedule(assistant, schedule),
            "",
            plan("Check"),
            plan("Check the release"),
        ),
        (
            Key::Secret(assistant, "SITE_TOKEN".to_owned()),
            "/saved",
            site_token("one"),
            site_token("two"),
        ),
    ];
    for (key, place, first, second) in changes {
        window.change(first).await.unwrap();
        let mut value = store.read(&key).await;
        value.pointer_mut(place).unwrap()["added"] = json!("kept");
        store.write(&key, &value).await;
        advance(MINUTE).await;

        window.change(second).await.unwrap();

        let changed = store.read(&key).await;
        assert_ne!(changed, value, "{key}");
        assert_eq!(changed.pointer(place).unwrap()["added"], "kept", "{key}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_machine_outside_the_group_sees_and_changes_nothing() {
    let world = World::new();
    let folder = Folder::repository();
    let chat = world.add_chat(folder.path());
    let willow = world.runtime.add_machine("willow", Role::Worker);
    let mut inside = world.window().await;
    let seen = What::Seen {
        chat,
        at: Timestamp(START),
    };
    inside.change(seen.clone()).await.unwrap();

    let mut outside = world.window_on(&willow, &world.atlas).await;
    outside.ask(Request::Follow).await.unwrap();
    let requests = [
        Request::Git {
            chat,
            request: git::Request::Read,
        },
        Request::OpenTerminal {
            chat,
            size: Size {
                rows: 24,
                columns: 80,
            },
        },
    ];
    for request in requests {
        outside.ask(request).await.unwrap_err();
    }

    outside.change(seen).await.unwrap_err();
    let everything = outside.everything().await;
    let is_item = |message: &ToWindow| matches!(message, ToWindow::Item { .. });
    assert!(!everything.iter().any(is_item));

    let both = group("Work", [&world.atlas, &willow]);
    world.runtime.set_group(world.group, both);
    outside.item(&Key::Workspace(chat), |_| true).await;
}

#[tokio::test]
async fn git_and_files_work_in_the_folder_of_the_chat() {
    let world = World::new();
    let folder = Folder::repository();
    folder.write("src/hook.rs", "fn hook() {}\n");
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;

    let request = git::Request::StageAll;
    let reply = window.ask(Request::Git { chat, request }).await.unwrap();
    let Reply::Git(git::Reply::State(State::Repository(repository))) = reply else {
        panic!("not a repository: {reply:?}");
    };
    assert_eq!(repository.staged[0].path, "src/hook.rs");

    let request = files::Request::List {
        path: String::new(),
    };
    let reply = window.ask(Request::Files { chat, request }).await.unwrap();
    let Reply::Files(files::Reply::Entries(entries)) = reply else {
        panic!("not entries: {reply:?}");
    };
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, ["src", "list.txt"]);

    let branches = Request::Branches { chats: vec![chat] };
    let branches = window.ask(branches).await.unwrap();
    assert_eq!(branches, Reply::Branches(vec![(chat, "main".to_owned())]));
}

#[tokio::test]
async fn what_is_asked_before_the_server_hears_of_the_chat_is_answered() {
    let world = World::new();
    let folder = Folder::repository();
    let summary = world.unheard_chat(folder.path());
    let chat = summary.chat;
    let mut window = world.window().await;
    let request = git::Request::Read;
    let read = window.send(Request::Git { chat, request }).await;
    let request = files::Request::List {
        path: String::new(),
    };
    let list = window.send(Request::Files { chat, request }).await;
    let branches = window.send(Request::Branches { chats: vec![chat] }).await;
    window.ask(Request::Follow).await.unwrap();
    world.add(summary);

    let reply = window.answer_to(read).await.unwrap();
    assert!(matches!(
        reply,
        Reply::Git(git::Reply::State(State::Repository(_)))
    ));
    let reply = window.answer_to(list).await.unwrap();
    assert!(matches!(reply, Reply::Files(files::Reply::Entries(_))));
    let reply = window.answer_to(branches).await.unwrap();
    assert_eq!(reply, Reply::Branches(vec![(chat, "main".to_owned())]));
}

#[tokio::test(start_paused = true)]
async fn files_are_read_once_the_place_of_the_chat_is_known() {
    let world = World::new();
    let folder = Folder::empty();
    let known = world.unheard_chat(folder.path());
    let chat = known.chat;
    let without_folder = ChatSummary {
        folder: ChatFolder::Throwaway,
        path: None,
        ..known.clone()
    };
    let without_machine = ChatSummary {
        machine: None,
        ..known.clone()
    };
    let mut window = world.window().await;
    for summary in [without_folder, without_machine] {
        world.add(summary);
        let request = files::Request::List {
            path: String::new(),
        };
        let list = window.send(Request::Files { chat, request }).await;
        window.ask(Request::Follow).await.unwrap();
        world.add(known.clone());

        let reply = window.answer_to(list).await.unwrap();
        assert_eq!(reply, Reply::Files(files::Reply::Entries(Vec::new())));
    }
}

#[tokio::test(start_paused = true)]
async fn a_chat_that_never_comes_has_no_folder() {
    let world = World::new();
    let mut window = world.window().await;
    let request = files::Request::List {
        path: String::new(),
    };
    let chat = ChatId::generate();
    let problem = window.ask(Request::Files { chat, request }).await;
    assert_eq!(
        problem.unwrap_err(),
        "This workspace has no folder on this machine"
    );
}

#[tokio::test]
async fn a_window_hears_when_the_folder_that_it_watches_is_known() {
    let world = World::new();
    let folder = Folder::empty();
    let summary = world.unheard_chat(folder.path());
    let chat = summary.chat;
    let mut window = world.window().await;
    let watch = Request::Watch { chat: Some(chat) };
    window.ask(watch).await.unwrap();
    window.ask(Request::Follow).await.unwrap();
    world.add(summary);

    let is_changed =
        |message: &ToWindow| matches!(message, ToWindow::FolderChanged { chat: of } if *of == chat);
    while !is_changed(&window.next().await) {}
}

#[tokio::test]
async fn a_file_outside_the_folder_cannot_be_read_through_a_link() {
    let world = World::new();
    let outside = Folder::empty();
    outside.write("secret.txt", "hidden");
    let folder = Folder::empty();
    folder.write("inside.txt", "shown");
    symlink(outside.path(), folder.path().join("link")).unwrap();
    symlink("inside.txt", folder.path().join("also.txt")).unwrap();
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;

    let name = outside.path().file_name().unwrap().to_str().unwrap();
    let paths = [
        "link/secret.txt".to_owned(),
        format!("../{name}/secret.txt"),
        outside.path().join("secret.txt").display().to_string(),
    ];
    for path in paths {
        let requests = [
            files::Request::Preview { path: path.clone() },
            files::Request::Read { path, from: 0 },
        ];
        for request in requests {
            window
                .ask(Request::Files { chat, request })
                .await
                .unwrap_err();
        }
    }

    let request = files::Request::Preview {
        path: "also.txt".to_owned(),
    };
    let reply = window.ask(Request::Files { chat, request }).await.unwrap();
    let shown = Preview::Text {
        text: "shown".to_owned(),
        is_cut: false,
    };
    assert_eq!(reply, Reply::Files(files::Reply::Preview(shown)));
}

#[tokio::test]
async fn a_large_file_arrives_in_parts() {
    let world = World::new();
    let folder = Folder::empty();
    let text = "0123456789".repeat(100_000);
    folder.write("large.txt", &text);
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;

    let mut whole = Vec::new();
    loop {
        let request = files::Request::Read {
            path: "large.txt".to_owned(),
            from: whole.len() as u64,
        };
        let reply = window.ask(Request::Files { chat, request }).await.unwrap();
        let Reply::Files(files::Reply::Part { bytes, size }) = reply else {
            panic!("not a part: {reply:?}");
        };
        assert_eq!(size, 1_000_000);
        if bytes.is_empty() {
            break;
        }

        whole.extend(STANDARD.decode(bytes).unwrap());
    }

    assert_eq!(whole, text.as_bytes());
}

#[tokio::test]
async fn a_terminal_runs_a_shell_in_the_folder_and_ends_with_it() {
    let world = World::new();
    let folder = Folder::empty();
    folder.write("here.txt", "found it");
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;
    let size = Size {
        rows: 30,
        columns: 100,
    };
    let Reply::Terminal(terminal) = window
        .ask(Request::OpenTerminal { chat, size })
        .await
        .unwrap()
    else {
        panic!("no terminal");
    };

    let bytes = STANDARD.encode("cat here.txt; stty size; exit\n");
    window.ask(Request::Type { terminal, bytes }).await.unwrap();

    let mut output = Vec::new();
    loop {
        match window.next().await {
            ToWindow::Output { bytes, .. } => output.extend(STANDARD.decode(bytes).unwrap()),
            ToWindow::TerminalEnded { terminal: ended } => {
                assert_eq!(ended, terminal);
                break;
            }
            _ => {}
        }
    }

    let output = String::from_utf8_lossy(&output);
    assert!(output.contains("found it"), "{output}");
    assert!(output.contains("30 100"), "{output}");
}

#[tokio::test]
async fn a_chat_without_a_chosen_folder_has_files_git_and_terminals() {
    let world = World::new();
    let folder = Folder::empty();
    folder.write("notes.txt", "three tablets");
    let summary = ChatSummary {
        folder: ChatFolder::Throwaway,
        ..world.unheard_chat(folder.path())
    };
    let chat = summary.chat;
    world.add(summary);
    let mut window = world.window().await;

    let request = files::Request::List {
        path: String::new(),
    };
    let list = window.ask(Request::Files { chat, request }).await.unwrap();
    let Reply::Files(files::Reply::Entries(entries)) = list else {
        panic!("no entries: {list:?}");
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "notes.txt");

    let request = git::Request::Read;
    let read = window.ask(Request::Git { chat, request }).await.unwrap();
    assert_eq!(read, Reply::Git(git::Reply::State(State::NoRepository)));

    let size = Size {
        rows: 30,
        columns: 100,
    };
    let opened = window.ask(Request::OpenTerminal { chat, size }).await;
    assert!(matches!(opened, Ok(Reply::Terminal(_))), "{opened:?}");
}

#[tokio::test]
async fn a_terminal_waits_for_its_chat_and_holds_nothing_else_up() {
    let world = World::new();
    let folder = Folder::empty();
    let summary = world.unheard_chat(folder.path());
    let mut window = world.window().await;
    let open = Request::OpenTerminal {
        chat: summary.chat,
        size: Size {
            rows: 24,
            columns: 80,
        },
    };
    let opened = window.send(open).await;
    window.ask(Request::Follow).await.unwrap();
    world.add(summary);

    let reply = window.answer_to(opened).await.unwrap();
    assert!(matches!(reply, Reply::Terminal(_)));
}

#[tokio::test]
async fn a_terminal_ends_when_the_limits_of_its_chat_change() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;
    let size = Size {
        rows: 24,
        columns: 80,
    };
    let open = Request::OpenTerminal { chat, size };
    let Reply::Terminal(terminal) = window.ask(open).await.unwrap() else {
        panic!("no terminal");
    };
    world.change_limits(chat);
    loop {
        if let ToWindow::TerminalEnded { terminal: ended } = window.next().await {
            assert_eq!(ended, terminal);
            break;
        }
    }
}

#[tokio::test]
async fn a_terminal_waits_until_the_window_has_shown_its_output() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;
    let size = Size {
        rows: 24,
        columns: 80,
    };
    let open = Request::OpenTerminal { chat, size };
    let Reply::Terminal(terminal) = window.ask(open).await.unwrap() else {
        panic!("no terminal");
    };
    let bytes = STANDARD.encode("yes\n");
    window.ask(Request::Type { terminal, bytes }).await.unwrap();

    let mut waiting = 0;
    for message in window.everything().await {
        if let ToWindow::Output { bytes, .. } = message {
            waiting += STANDARD.decode(bytes).unwrap().len() as u64;
        }
    }

    assert!(waiting <= MOST_OUTPUT_WAITING);
    let shown = Request::Shown {
        terminal,
        bytes: waiting,
    };
    window.ask(shown).await.unwrap();
    let next = window.next().await;
    assert!(matches!(next, ToWindow::Output { .. }));
}

#[tokio::test(start_paused = true)]
async fn an_assistant_gets_one_chat_with_its_instructions_and_secrets() {
    let world = World::new();
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let assistant = AssistantId::generate();
    let save = What::SaveAssistant {
        assistant,
        look: look("Release captain"),
    };
    window.change(save).await.unwrap();

    let start = Request::StartAssistant {
        group: world.group,
        assistant,
    };
    let reply = window.ask(start).await.unwrap();
    let chat = assistant.first_chat();
    assert_eq!(reply, Reply::Started { chat });
    assert!(world.prompts().is_empty());
    for _ in 0..2 {
        let write = Request::WriteToAssistant {
            group: world.group,
            assistant,
            prompt: PromptId::generate(),
            content: hello(),
        };
        let reply = window.ask(write).await.unwrap();
        assert_eq!(reply, Reply::Started { chat });
    }

    let started = world.started();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].folder, ChatFolder::Throwaway);
    assert!(started[0].tags.contains(&Tag::new(ASSISTANT_TAG)));
    let instructions = Key::Instructions(assistant).address(world.group);
    assert_eq!(started[0].inputs.instructions, Some(instructions));
    assert_eq!(world.prompts().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_secret_reaches_the_agent_and_never_a_window() {
    let world = World::new();
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let (assistant, chat) = assistant_with_chat(&world, &mut window).await;
    let ask = json!({ "name": "SITE_TOKEN", "reason": "To publish the notes" });
    world.call(chat, "request_secret", ask).await.unwrap();
    let key = Key::Secret(assistant, "SITE_TOKEN".to_owned());
    window
        .item(&key, |item| {
            matches!(item, Item::Secret(Secret::Wanted { .. }))
        })
        .await;

    let save = What::SaveSecret {
        assistant,
        name: "SITE_TOKEN".to_owned(),
        value: SecretValue("hidden-value".to_owned()),
    };
    window.change(save).await.unwrap();

    let prompts = world.prompts_after(2).await;
    assert!(prompts[1].1.contains("saved SITE_TOKEN"));
    assert!(!prompts[1].1.contains("hidden-value"));
    let everything = format!("{:?}", window.everything().await);
    assert!(!everything.contains("hidden-value"));
    assert!(everything.contains("Saved"));
}

#[tokio::test(start_paused = true)]
async fn a_secret_cannot_replace_what_programs_depend_on() {
    let world = World::new();
    let mut window = world.window().await;
    for name in ["PATH", "GIT_SSH_COMMAND", "OPENAI_API_KEY", "a-b", "1A", ""] {
        let save = What::SaveSecret {
            assistant: AssistantId::generate(),
            name: name.to_owned(),
            value: SecretValue("x".to_owned()),
        };
        window.change(save).await.unwrap_err();
    }
}

async fn assistant_with_chat(world: &World, window: &mut world::Window) -> (AssistantId, ChatId) {
    let assistant = AssistantId::generate();
    let save = What::SaveAssistant {
        assistant,
        look: look("Release captain"),
    };
    window.change(save).await.unwrap();
    let write = Request::WriteToAssistant {
        group: world.group,
        assistant,
        prompt: PromptId::generate(),
        content: hello(),
    };
    let Reply::Started { chat } = window.ask(write).await.unwrap() else {
        panic!("no chat");
    };
    (assistant, chat)
}

async fn write_to(
    world: &World,
    window: &mut world::Window,
    assistant: AssistantId,
) -> Result<ChatId, String> {
    let write = Request::WriteToAssistant {
        group: world.group,
        assistant,
        prompt: PromptId::generate(),
        content: hello(),
    };
    match window.ask(write).await? {
        Reply::Started { chat } => Ok(chat),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_assistant_with_the_id_of_a_chat_in_another_group_cannot_reach_that_chat() {
    for tags in [BTreeSet::from([Tag::new(TAG)]), BTreeSet::new()] {
        let world = World::new();
        let folder = Folder::empty();
        let chat = ChatSummary {
            group: Some(GroupId::generate()),
            tags,
            ..world.unheard_chat(folder.path())
        };
        world.add(chat.clone());
        world.start_server(&world.atlas);
        let mut window = world.window().await;
        let assistant: AssistantId = chat.chat.to_string().parse().unwrap();

        let delete = What::DeleteAssistant { assistant };
        window.change(delete.clone()).await.unwrap();
        assert!(world.has_chat(chat.chat), "{:?}", chat.tags);

        let save = What::SaveAssistant {
            assistant,
            look: look("Release captain"),
        };
        window.change(save).await.unwrap();
        write_to(&world, &mut window, assistant).await.unwrap_err();
        assert!(world.prompts().is_empty(), "{:?}", chat.tags);

        window.change(delete).await.unwrap();
        assert!(world.has_chat(chat.chat), "{:?}", chat.tags);
    }
}

#[tokio::test(start_paused = true)]
async fn deleting_an_assistant_leaves_a_chat_alone_that_this_machine_has_no_copy_of() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::Worker);
    let folder = Folder::empty();
    let chat = ChatSummary {
        group: Some(GroupId::generate()),
        machine: Some(orion),
        ..world.unheard_chat(folder.path())
    };
    world.add_without_copy(chat.clone());
    let mut window = world.window().await;
    let assistant: AssistantId = chat.chat.to_string().parse().unwrap();

    let delete = What::DeleteAssistant { assistant };
    window.change(delete).await.unwrap();

    assert!(world.has_chat(chat.chat));
}

#[tokio::test(start_paused = true)]
async fn an_assistant_whose_chat_was_deleted_answers_in_another_one() {
    let world = World::new();
    let mut window = world.window().await;
    let (assistant, first) = assistant_with_chat(&world, &mut window).await;
    world.delete_chat(first);

    let second = write_to(&world, &mut window, assistant).await.unwrap();
    assert_ne!(second, first);
    let rename = What::SaveAssistant {
        assistant,
        look: look("Harbour captain"),
    };
    window.change(rename).await.unwrap();
    world.start_server(&world.atlas);
    let mut window = world.window().await;
    let again = write_to(&world, &mut window, assistant).await;
    assert_eq!(again, Ok(second));
    assert_eq!(world.started().len(), 2);

    world.delete_chat(second);
    world.start_server(&world.atlas);
    let mut window = world.window().await;
    let third = write_to(&world, &mut window, assistant).await.unwrap();
    assert!(![first, second].contains(&third));
    let chats: Vec<_> = world.prompts().into_iter().map(|(chat, _)| chat).collect();
    assert_eq!(chats, [first, second, second, third]);
}

#[tokio::test(start_paused = true)]
async fn a_deleted_assistant_leaves_no_chat_behind_that_replaced_its_first_one() {
    let world = World::new();
    let mut window = world.window().await;
    let (assistant, first) = assistant_with_chat(&world, &mut window).await;
    world.delete_chat(first);
    let second = write_to(&world, &mut window, assistant).await.unwrap();

    let delete = What::DeleteAssistant { assistant };
    window.change(delete).await.unwrap();
    assert!(!world.has_chat(second));
    write_to(&world, &mut window, assistant).await.unwrap_err();
    assert_eq!(world.started().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_message_reaches_an_assistant_before_its_server_hears_that_the_chat_was_deleted() {
    let world = World::new();
    let mut window = world.window().await;
    let (assistant, first) = assistant_with_chat(&world, &mut window).await;
    world.delete_chat_unheard(first);

    let second = write_to(&world, &mut window, assistant).await.unwrap();
    assert_ne!(second, first);
    assert_eq!(world.prompts()[1].0, second);
    assert_eq!(world.prompts().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_workflow_goes_on_for_an_assistant_whose_chat_was_deleted() {
    let world = World::new();
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let (assistant, first) = assistant_with_chat(&world, &mut window).await;
    let steps = json!({ "title": "Release harbour 2.4", "steps": [
        { "key": "ok", "title": "Approve the notes" },
    ] });
    let proposed = world.call(first, "propose_workflow", steps).await.unwrap();
    let workflow: WorkflowId = proposed
        .split_whitespace()
        .find_map(|word| word.trim_end_matches('.').parse().ok())
        .unwrap();
    let key = Key::Workflow(workflow);
    window.item(&key, |_| true).await;
    window
        .change(What::StartWorkflow { workflow })
        .await
        .unwrap();
    set_goal(&mut window, first, GoalLimits::default()).await;
    world.delete_chat(first);

    let second = write_to(&world, &mut window, assistant).await.unwrap();
    let is_asking = |item: &Item| {
        matches!(item, Item::Workflow(workflow)
            if workflow.proposed_by == second
                && matches!(workflow.steps[0].state, StepState::Running { .. }))
    };
    window.item(&key, is_asking).await;
    let approve = What::ApproveStep {
        workflow,
        step: "ok".to_owned(),
    };
    window.change(approve).await.unwrap();
    let is_told = |(chat, text): &(ChatId, String)| {
        *chat == second && text.contains("Release harbour 2.4") && text.contains("has ended")
    };
    let waiting = async {
        while !world.prompts().iter().any(is_told) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(MINUTE, waiting).await.unwrap();

    let mut later = world.window().await;
    later.ask(Request::Follow).await.unwrap();
    let records = later.everything().await;
    let is_old_goal = |message: &ToWindow| matches!(message, ToWindow::Item { key, .. } if *key == Key::Goal(first));
    assert!(!records.iter().any(is_old_goal));
}

#[tokio::test(start_paused = true)]
async fn two_machines_give_an_assistant_the_same_new_chat() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::ControlPlane);
    let both = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, both);
    world.start_server(&orion);
    let mut here = world.window().await;
    let mut there = world.window_on(&orion, &orion).await;
    let (assistant, first) = assistant_with_chat(&world, &mut here).await;
    world.delete_chat(first);

    let (one, other) = tokio::join!(
        write_to(&world, &mut here, assistant),
        write_to(&world, &mut there, assistant),
    );
    assert_ne!(one, Ok(first));
    assert!(one.is_ok());
    assert_eq!(one, other);
    assert_eq!(world.started().len(), 2);
    assert_eq!(world.prompts().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_schedule_goes_on_in_another_chat_once_the_first_one_was_deleted() {
    let world = World::new();
    let mut window = world.window().await;
    let (assistant, first) = assistant_with_chat(&world, &mut window).await;
    let schedule = What::SaveSchedule {
        assistant,
        schedule: ScheduleId::generate(),
        to: daily("Check the release"),
    };
    window.change(schedule).await.unwrap();
    world.delete_chat(first);
    world.start_server(&world.atlas);

    advance(31 * MINUTE).await;
    let prompts = world.prompts_after(2).await;
    assert_ne!(prompts[1].0, first);
    assert!(prompts[1].1.ends_with("Check the release"));
    assert!(world.has_chat(prompts[1].0));
}

#[tokio::test(start_paused = true)]
async fn a_run_taken_over_keeps_what_a_newer_version_added_to_it() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::ControlPlane);
    let both = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, both);
    let store = world.store_on(&orion);
    let mut window = world.window().await;
    let (assistant, chat) = assistant_with_chat(&world, &mut window).await;
    world.finish_turn(chat, "Hello", None);
    let schedule = ScheduleId::generate();
    let run = Key::Run(schedule, Timestamp(START + 30 * 60_000));
    let given_up = json!({
        "machine": orion,
        "until": START,
        "prompt": PromptId::generate(),
        "is_done": false,
        "added": "kept",
    });
    store.write(&run, &given_up).await;
    let plan = What::SaveSchedule {
        assistant,
        schedule,
        to: daily("Check the release"),
    };
    window.change(plan).await.unwrap();

    advance(31 * MINUTE).await;
    world.prompts_after(2).await;
    tokio::time::sleep(MINUTE).await;

    let done = store.read(&run).await;
    assert_eq!(done["is_done"], true);
    assert_eq!(done["machine"], json!(world.atlas));
    assert_eq!(done["added"], "kept");
}

#[tokio::test(start_paused = true)]
async fn a_paused_schedule_runs_only_once_a_person_starts_it() {
    let world = World::new();
    let mut window = world.window().await;
    let (assistant, chat) = assistant_with_chat(&world, &mut window).await;
    world.finish_turn(chat, "Hello", None);
    let schedule = ScheduleId::generate();
    let save = |is_paused| What::SaveSchedule {
        assistant,
        schedule,
        to: Schedule {
            is_paused,
            ..daily("Check the release")
        },
    };
    window.change(save(true)).await.unwrap();

    advance(31 * MINUTE).await;
    assert_eq!(world.prompts().len(), 1);

    window.change(save(false)).await.unwrap();
    let prompts = world.prompts_after(2).await;
    assert!(prompts[1].1.ends_with("Check the release"));
}

#[tokio::test(start_paused = true)]
async fn a_schedule_runs_once_although_two_machines_could() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::ControlPlane);
    let both = group("Work", [&world.atlas, &orion]);
    world.runtime.set_group(world.group, both);
    world.start_server(&orion);
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let (assistant, chat) = assistant_with_chat(&world, &mut window).await;
    world.finish_turn(chat, "Hello", None);
    let schedule = What::SaveSchedule {
        assistant,
        schedule: ScheduleId::generate(),
        to: daily("Check the release"),
    };
    window.change(schedule).await.unwrap();

    advance(29 * MINUTE).await;
    assert_eq!(world.prompts().len(), 1);
    let prompts = world.prompts_after(2).await;
    assert_eq!(prompts[1].0, chat);
    assert!(prompts[1].1.ends_with("Check the release"));

    tokio::time::sleep(5 * MINUTE).await;
    assert_eq!(world.prompts().len(), 2);
}

async fn set_goal(window: &mut world::Window, chat: ChatId, limits: GoalLimits) {
    window.ask(Request::Follow).await.unwrap();
    let goal = What::SetGoal {
        chat,
        text: "Every webhook test passes".to_owned(),
        limits,
    };
    window.change(goal).await.unwrap();
}

fn has_state(wanted: GoalState) -> impl Fn(&Item) -> bool {
    move |item| matches!(item, Item::Goal(goal) if goal.state == wanted && goal.working_since.is_none())
}

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_until_the_agent_reports_it() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    set_goal(&mut window, chat, GoalLimits::default()).await;

    let prompts = world.prompts_after(1).await;
    assert!(prompts[0].1.contains("Every webhook test passes"));
    advance(MINUTE).await;
    world.finish_turn(chat, "Two of three pass", Some(1_000));

    world.prompts_after(2).await;
    advance(MINUTE).await;
    let report = json!({ "outcome": "done", "message": "All three pass" });
    world.call(chat, "report_goal", report).await.unwrap();
    world.finish_turn(chat, "Done", Some(500));

    let done = has_state(GoalState::Done("All three pass".to_owned()));
    let Item::Goal(goal) = window.item(&Key::Goal(chat), done).await else {
        panic!("not a goal");
    };
    assert_eq!(goal.tokens, Some(1_500));
    assert_eq!(goal.turns, 2);
    assert!(goal.worked_ms >= 120_000);
    tokio::time::sleep(5 * MINUTE).await;
    assert_eq!(world.prompts().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_goal_stops_at_its_limit() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    let limits = GoalLimits {
        tokens: Some(1_000),
        ..GoalLimits::default()
    };
    set_goal(&mut window, chat, limits).await;
    world.prompts_after(1).await;

    world.finish_turn(chat, "Not yet", Some(1_200));

    let limit = |item: &Item| matches!(item, Item::Goal(goal) if matches!(goal.state, GoalState::LimitReached(_)));
    window.item(&Key::Goal(chat), limit).await;
    assert_eq!(world.prompts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_without_the_tokens_of_a_turn_and_says_so() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    let limits = GoalLimits {
        tokens: Some(1_000),
        ..GoalLimits::default()
    };
    set_goal(&mut window, chat, limits).await;
    world.prompts_after(1).await;

    world.finish_turn(chat, "Not yet", None);
    let says_so = |item: &Item| matches!(item, Item::Goal(goal) if goal.has_unknown_tokens);
    window.item(&Key::Goal(chat), says_so).await;
    world.prompts_after(2).await;

    world.finish_turn(chat, "Not yet", Some(1_200));
    let limit = |item: &Item| matches!(item, Item::Goal(goal) if matches!(goal.state, GoalState::LimitReached(_)));
    let Item::Goal(goal) = window.item(&Key::Goal(chat), limit).await else {
        panic!("not a goal");
    };
    assert_eq!(goal.tokens, Some(1_200));
    assert!(goal.has_unknown_tokens);
}

const SHORT_MS: u64 = 5 * 60 * 60 * 1_000;
const WEEK_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

fn usage_window(length_ms: Option<u64>, used: u32) -> UsageWindow {
    UsageWindow {
        name: "five_hour".to_owned(),
        label: None,
        length_ms,
        model: None,
        used: Percent::whole(used),
        resets_at: None,
    }
}

fn window_limits() -> GoalLimits {
    GoalLimits {
        short_window: Some(80),
        weekly_window: Some(50),
        ..GoalLimits::default()
    }
}

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_without_the_usage_of_its_account_and_says_so() {
    let without_length = vec![usage_window(None, 90)];
    for usage in [None, Some(Vec::new()), Some(without_length)] {
        let world = World::new();
        let chat = world.add_chat(Folder::empty().path());
        if let Some(usage) = usage {
            let account = AccountId::generate();
            world.set_usage(account, usage);
            world.start_agent(chat, account);
        }

        let mut window = world.window().await;
        set_goal(&mut window, chat, window_limits()).await;

        let says_so = |item: &Item| matches!(item, Item::Goal(goal) if goal.has_unknown_short_window && goal.has_unknown_weekly_window);
        window.item(&Key::Goal(chat), says_so).await;
        world.prompts_after(1).await;
        world.finish_turn(chat, "Not yet", Some(100));
        world.prompts_after(2).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_goal_stops_at_one_usage_limit_while_the_other_cannot_be_checked() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let account = AccountId::generate();
    world.set_usage(account, vec![usage_window(Some(SHORT_MS), 90)]);
    world.start_agent(chat, account);
    let mut window = world.window().await;

    set_goal(&mut window, chat, window_limits()).await;

    let reached = "The account reached the 5-hour limit of this goal".to_owned();
    let stopped = has_state(GoalState::LimitReached(reached));
    let Item::Goal(goal) = window.item(&Key::Goal(chat), stopped).await else {
        panic!("not a goal");
    };
    assert!(!goal.has_unknown_short_window);
    assert!(goal.has_unknown_weekly_window);
    assert!(world.prompts().is_empty());
}

/// More than Runtime sends of a chat at once.
const LARGE: usize = 600 * 1024;

#[tokio::test(start_paused = true)]
async fn a_goal_finds_its_turn_before_the_large_end_of_its_chat() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    set_goal(&mut window, chat, GoalLimits::default()).await;
    world.prompts_after(1).await;
    advance(MINUTE).await;
    world.stop_server();
    world.finish_turn(chat, "Two of three pass", Some(1_000));
    advance(MINUTE).await;
    world.use_tool(chat, LARGE);
    world.use_tool(chat, LARGE);
    world.finish_turn(chat, "Something a person asked for", Some(7));

    world.start_server(&world.atlas);

    world.prompts_after(2).await;
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let goes_on = |item: &Item| matches!(item, Item::Goal(goal) if goal.turns == 2);
    let Item::Goal(goal) = window.item(&Key::Goal(chat), goes_on).await else {
        panic!("not a goal");
    };
    assert_eq!(goal.tokens, Some(1_000));
}

#[tokio::test(start_paused = true)]
async fn a_goal_finds_its_turn_in_what_replaced_the_end_of_its_chat() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    set_goal(&mut window, chat, GoalLimits::default()).await;
    world.prompts_after(1).await;
    advance(MINUTE).await;
    world.stop_server();
    world.use_tool(chat, LARGE);
    world.finish_turn(chat, "Never said", Some(7));
    world.replace_when_read(chat, 1_000);

    world.start_server(&world.atlas);

    world.prompts_after(2).await;
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let goes_on = |item: &Item| matches!(item, Item::Goal(goal) if goal.turns == 2);
    let Item::Goal(goal) = window.item(&Key::Goal(chat), goes_on).await else {
        panic!("not a goal");
    };
    assert_eq!(goal.tokens, Some(1_000));
}

/// A chat whose agent started long ago with an account that has little usage left.
fn long_chat(world: &World) -> ChatId {
    let chat = world.add_chat(Folder::empty().path());
    let account = AccountId::generate();
    world.set_usage(account, vec![usage_window(Some(SHORT_MS), 90)]);
    world.start_agent(chat, account);
    for _ in 0..2_100 {
        world.use_tool(chat, 1);
    }

    world.use_tool(chat, LARGE);
    chat
}

#[tokio::test(start_paused = true)]
async fn a_goal_knows_the_account_of_an_agent_that_started_long_ago() {
    let world = World::new();
    let chat = long_chat(&world);
    let mut window = world.window().await;

    set_goal(&mut window, chat, window_limits()).await;

    let limit = |item: &Item| matches!(item, Item::Goal(goal) if matches!(goal.state, GoalState::LimitReached(_)));
    window.item(&Key::Goal(chat), limit).await;
    assert!(world.prompts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_goal_uses_the_newest_account_and_not_one_from_long_ago() {
    let world = World::new();
    let chat = long_chat(&world);
    let account = AccountId::generate();
    world.set_usage(account, vec![usage_window(Some(SHORT_MS), 10)]);
    world.start_agent(chat, account);
    let mut window = world.window().await;

    set_goal(&mut window, chat, window_limits()).await;

    world.prompts_after(1).await;
}

#[tokio::test(start_paused = true)]
async fn a_goal_goes_on_with_a_runtime_that_does_not_say_what_came_before() {
    let world = World::new();
    world.use_older_runtime();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    set_goal(&mut window, chat, GoalLimits::default()).await;
    world.prompts_after(1).await;
    advance(MINUTE).await;
    world.stop_server();
    world.finish_turn(chat, "Two of three pass", Some(1_000));
    advance(MINUTE).await;
    world.use_tool(chat, LARGE);
    world.finish_turn(chat, "Something a person asked for", Some(7));

    world.start_server(&world.atlas);

    world.prompts_after(2).await;
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let goes_on = |item: &Item| matches!(item, Item::Goal(goal) if goal.turns == 2);
    let Item::Goal(goal) = window.item(&Key::Goal(chat), goes_on).await else {
        panic!("not a goal");
    };
    assert_eq!(goal.tokens, Some(1_000));
}

#[tokio::test(start_paused = true)]
async fn a_goal_no_longer_says_that_usage_cannot_be_checked_once_it_can() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let account = AccountId::generate();
    world.set_usage(account, Vec::new());
    world.start_agent(chat, account);
    let mut window = world.window().await;
    set_goal(&mut window, chat, window_limits()).await;
    world.prompts_after(1).await;

    let usage = vec![
        usage_window(Some(SHORT_MS), 10),
        usage_window(Some(WEEK_MS), 10),
    ];
    world.set_usage(account, usage);
    world.finish_turn(chat, "Not yet", Some(100));

    let is_checked = |item: &Item| matches!(item, Item::Goal(goal) if goal.turns == 2 && !goal.has_unknown_short_window && !goal.has_unknown_weekly_window);
    window.item(&Key::Goal(chat), is_checked).await;
}

#[tokio::test(start_paused = true)]
async fn a_request_that_the_server_cannot_read_is_answered_with_an_error() {
    let world = World::new();
    let mut window = world.window().await;
    window.say(r#"{"hello":1}"#).await;
    window.say(r#"{"id":900,"request":{"reboot":{}}}"#).await;

    let refused = window.answer_to(900).await.unwrap_err();

    assert!(refused.starts_with("The Workspaces server is a different version"));
    window.ask(Request::Follow).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn stopping_the_agent_pauses_its_goal() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    set_goal(&mut window, chat, GoalLimits::default()).await;
    world.prompts_after(1).await;

    world.end_turn(chat, "", None, TurnOutcome::Stopped);

    window
        .item(&Key::Goal(chat), has_state(GoalState::Paused))
        .await;
    tokio::time::sleep(5 * MINUTE).await;
    assert_eq!(world.prompts().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_goal_does_not_disturb_a_chat_that_waits_for_a_person() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    world.set_status(chat, Status::Waiting);
    let mut window = world.window().await;

    set_goal(&mut window, chat, GoalLimits::default()).await;

    tokio::time::sleep(5 * MINUTE).await;
    assert!(world.prompts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_workflow_runs_its_steps_in_order_and_asks_in_between() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = world.add_chat(folder.path());
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let steps = json!({ "title": "Release harbour 2.4", "steps": [
        { "key": "notes", "title": "Write the notes", "prompt": "Write the notes" },
        { "key": "ok", "title": "Approve the notes", "after": ["notes"] },
        { "key": "tag", "title": "Tag it", "prompt": "Tag with {{notes}}", "after": ["ok", "notes"] },
    ] });
    let proposed = world.call(chat, "propose_workflow", steps).await.unwrap();
    let id: WorkflowId = proposed
        .split_whitespace()
        .find_map(|word| word.trim_end_matches('.').parse().ok())
        .unwrap();
    let key = Key::Workflow(id);
    window.item(&key, |_| true).await;
    assert!(world.prompts().is_empty());

    window
        .change(What::StartWorkflow { workflow: id })
        .await
        .unwrap();
    let prompts = world.prompts_after(1).await;
    let first = prompts[0].0;
    world.finish_turn(first, "Three webhooks fixed", None);
    let is_asking = |item: &Item| {
        matches!(item, Item::Workflow(workflow)
            if matches!(workflow.steps[1].state, StepState::Running { chat: None, .. }))
    };
    window.item(&key, is_asking).await;
    assert_eq!(world.prompts().len(), 1);

    let approve = What::ApproveStep {
        workflow: id,
        step: "ok".to_owned(),
    };
    window.change(approve).await.unwrap();
    let prompts = world.prompts_after(2).await;
    assert!(prompts[1].1.contains("Tag with Three webhooks fixed"));
    world.finish_turn(prompts[1].0, "Tagged", None);

    let is_done = |item: &Item| matches!(item, Item::Workflow(workflow) if workflow.state == WorkflowState::Done);
    window.item(&key, is_done).await;
    let prompts = world.prompts_after(3).await;
    assert_eq!(prompts[2].0, chat);
    let folders = world.started();
    let wanted = ChatFolder::Chosen(folder.path().display().to_string());
    assert!(folders.iter().all(|start| start.folder == wanted));
}

#[tokio::test(start_paused = true)]
async fn a_workflow_passes_on_an_answer_from_before_the_large_end_of_a_chat() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let steps = json!({ "title": "Release harbour 2.4", "steps": [
        { "key": "notes", "title": "Write the notes", "prompt": "Write the notes" },
        { "key": "tag", "title": "Tag it", "prompt": "Tag with {{notes}}", "after": ["notes"] },
    ] });
    let proposed = world.call(chat, "propose_workflow", steps).await.unwrap();
    let id: WorkflowId = proposed
        .split_whitespace()
        .find_map(|word| word.trim_end_matches('.').parse().ok())
        .unwrap();
    let start = What::StartWorkflow { workflow: id };
    window.change(start).await.unwrap();
    let step = world.prompts_after(1).await[0].0;
    world.stop_server();
    world.say(step, "Three webhooks fixed");
    world.use_tool(step, LARGE);
    world.end_silently(step, None, TurnOutcome::Finished);

    world.start_server(&world.atlas);

    let prompts = world.prompts_after(2).await;
    assert!(prompts[1].1.contains("Tag with Three webhooks fixed"));
}

#[tokio::test(start_paused = true)]
async fn an_agent_starts_workspaces_only_where_its_group_works() {
    let world = World::new();
    let folder = Folder::empty();
    folder.write("inner/one.txt", "one");
    let outside = Folder::empty();
    symlink(outside.path(), folder.path().join("link")).unwrap();
    let chat = world.add_chat(folder.path());

    let start = |folder: String| json!({ "message": "Fix the timer", "folder": folder });
    let own = folder.path().display();
    let refused = [
        outside.path().display().to_string(),
        format!("{own}/link"),
        format!("{own}/../.."),
    ];
    for path in refused {
        let result = world.call(chat, "start_workspace", start(path)).await;
        result.unwrap_err();
    }

    assert!(world.started().is_empty());
    let inner = start(format!("{own}/inner"));
    world.call(chat, "start_workspace", inner).await.unwrap();
    let prompts = world.prompts_after(1).await;
    assert!(prompts[0].1.starts_with("Mycelium Workspaces: the agent"));
    assert_eq!(world.started()[0].group, world.group);
}

/// A workspace that a person started without a folder, and the one that Runtime made.
fn without_folder(world: &World) -> (ChatId, Folder) {
    let folder = Folder::empty();
    let summary = ChatSummary {
        folder: ChatFolder::Throwaway,
        ..world.unheard_chat(folder.path())
    };
    let chat = summary.chat;
    world.add(summary);
    (chat, folder)
}

#[tokio::test(start_paused = true)]
async fn a_workspace_without_a_folder_starts_others_without_one() {
    let world = World::new();
    let (chat, _folder) = without_folder(&world);

    let start = json!({ "message": "Compare the prices" });
    world.call(chat, "start_workspace", start).await.unwrap();
    let started = world.started();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].folder, ChatFolder::Throwaway);
    assert_eq!(started[0].place, PlaceChoice::default());
    let prompts = world.prompts_after(1).await;
    assert!(prompts[0].1.contains("Compare the prices"));

    let again = json!({ "message": "Compare the weights" });
    let next = started[0].chat;
    world.call(next, "start_workspace", again).await.unwrap();
    assert_eq!(world.started()[1].folder, ChatFolder::Throwaway);
}

#[tokio::test(start_paused = true)]
async fn a_workspace_without_a_folder_cannot_name_one_for_looser_rules() {
    let world = World::new();
    let shared = Folder::empty();
    shared.write("inner/one.txt", "one");
    world.add_chat(shared.path());
    let (chat, own) = without_folder(&world);
    own.write("inner/one.txt", "one");

    let named = [
        shared.path().to_owned(),
        shared.path().join("inner"),
        own.path().to_owned(),
        own.path().join("inner"),
    ];
    for folder in named {
        let start = json!({ "message": "Fix the timer", "folder": folder });
        let refused = world.call(chat, "start_workspace", start).await;
        assert!(refused.unwrap_err().contains("Leave out the folder"));
    }

    let steps = json!({ "title": "Compare tablets", "steps": [
        { "key": "prices", "title": "Prices", "prompt": "Compare them", "folder": "inner" },
    ] });
    let refused = world.call(chat, "propose_workflow", steps).await;
    assert!(refused.unwrap_err().contains("Leave out the folder"));
    assert!(world.started().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_steps_of_a_workspace_without_a_folder_have_none_either() {
    let world = World::new();
    let (chat, _folder) = without_folder(&world);
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let steps = json!({ "title": "Compare tablets", "steps": [
        { "key": "prices", "title": "Prices", "prompt": "Compare the prices" },
    ] });
    let proposed = world.call(chat, "propose_workflow", steps).await.unwrap();
    let workflow: WorkflowId = proposed
        .split_whitespace()
        .find_map(|word| word.trim_end_matches('.').parse().ok())
        .unwrap();
    window.item(&Key::Workflow(workflow), |_| true).await;
    let start = What::StartWorkflow { workflow };
    window.change(start).await.unwrap();

    world.prompts_after(1).await;
    assert_eq!(world.started()[0].folder, ChatFolder::Throwaway);
}

#[tokio::test(start_paused = true)]
async fn an_assistant_starts_a_workspace_in_a_folder_of_its_group() {
    let world = World::new();
    let shared = Folder::empty();
    world.add_chat(shared.path());
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let (_, chat) = assistant_with_chat(&world, &mut window).await;

    let start = json!({ "message": "Fix the timer", "folder": shared.path() });
    world.call(chat, "start_workspace", start).await.unwrap();
    let started = world.started().pop().unwrap();
    let wanted = ChatFolder::Chosen(shared.path().display().to_string());
    assert_eq!(started.folder, wanted);
}

/// The chat of an assistant that nobody gave a folder, and the one that Runtime made.
async fn assistant_without_folder(world: &World) -> (ChatId, Folder) {
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let (_, chat) = assistant_with_chat(world, &mut window).await;
    let folder = Folder::empty();
    let summary = ChatSummary {
        chat,
        folder: ChatFolder::Throwaway,
        tags: world.started()[0].tags.clone(),
        ..world.unheard_chat(folder.path())
    };
    world.add(summary);
    (chat, folder)
}

#[tokio::test(start_paused = true)]
async fn an_assistant_without_a_folder_starts_a_workspace_with_a_new_one() {
    let world = World::new();
    let (chat, _own) = assistant_without_folder(&world).await;

    let start = json!({ "message": "Compare the prices" });
    world.call(chat, "start_workspace", start).await.unwrap();

    let started = world.started().pop().unwrap();
    assert_ne!(started.chat, chat);
    assert_eq!(started.folder, ChatFolder::Throwaway);
}

#[tokio::test(start_paused = true)]
async fn nobody_starts_a_workspace_in_the_folder_that_runtime_made_for_another() {
    let world = World::new();
    let (chat, own) = assistant_without_folder(&world).await;
    own.write("inner/one.txt", "one");
    let shared = Folder::empty();
    let other = world.add_chat(shared.path());
    let before = world.started().len();

    for folder in [own.path().to_owned(), own.path().join("inner")] {
        for caller in [chat, other] {
            let start = json!({ "message": "Fix the timer", "folder": folder });
            let refused = world.call(caller, "start_workspace", start).await;
            assert!(refused.unwrap_err().contains("No workspace of this group"));
        }
    }

    let steps = json!({ "title": "Compare tablets", "steps": [
        { "key": "prices", "title": "Prices", "prompt": "Compare them", "folder": "inner" },
    ] });
    let refused = world.call(chat, "propose_workflow", steps).await;
    assert!(refused.unwrap_err().contains("Leave out the folder"));
    assert_eq!(world.started().len(), before);
}

#[tokio::test(start_paused = true)]
async fn a_chat_of_another_app_cannot_use_what_only_workspaces_shows() {
    let world = World::new();
    let chat = ChatId::generate();
    let step = json!({ "key": "notes", "title": "Write the notes", "prompt": "Write the notes" });
    let calls = [
        (
            "set_todos",
            json!({ "todos": [{ "text": "Add the delays", "state": "open" }] }),
        ),
        (
            "flag_for_person",
            json!({ "message": "Approve the release" }),
        ),
        (
            "propose_workflow",
            json!({ "title": "Release harbour 2.4", "steps": [step] }),
        ),
        ("read_todos", json!({})),
        ("get_goal", json!({})),
        ("report_goal", json!({})),
        ("request_secret", json!({})),
        ("write_walkthrough", json!({})),
        ("read_workflow", json!({})),
        ("open_on_desktop", json!({})),
        ("look_at_desktop", json!({})),
        ("use_desktop", json!({})),
        ("list_schedules", json!({})),
        ("add_schedule", json!({})),
        ("remove_own_schedule", json!({})),
    ];

    for (tool, arguments) in calls {
        let result = world.call(chat, tool, arguments).await;
        assert_eq!(
            result.unwrap_err(),
            "This works only in a chat of Mycelium Workspaces, because nothing else shows the \
             result. Tell the person in your answer instead",
            "{tool}"
        );
    }

    let unknown = world.call(chat, "paint_the_harbour", json!({})).await;
    assert_eq!(
        unknown.unwrap_err(),
        "There is no tool paint_the_harbour here"
    );
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    let everything = window.everything().await;
    let is_item = |message: &ToWindow| matches!(message, ToWindow::Item { .. });
    assert!(!everything.iter().any(is_item));
}

#[tokio::test(start_paused = true)]
async fn each_tool_says_which_chats_are_offered_it() {
    let world = World::new();
    let app = AppId::new(APP);
    let mut agent = world.runtime.open_tools(&app, &world.atlas).await;

    let listed = agent.request("tools/list", json!({})).await.unwrap();

    let everywhere = [
        "list_workspaces",
        "read_workspace",
        "send_to_workspace",
        "start_workspace",
    ];
    let of_assistants = [
        "request_secret",
        "list_schedules",
        "add_schedule",
        "remove_own_schedule",
    ];
    for tool in listed["tools"].as_array().unwrap() {
        let name = tool["name"].as_str().unwrap();
        let wanted = if everywhere.contains(&name) {
            json!(null)
        } else if of_assistants.contains(&name) {
            json!([ASSISTANT_TAG, TAG])
        } else {
            json!([TAG])
        };
        assert_eq!(tool["_meta"]["mycelium/only_for"], wanted, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_tool_waits_for_a_chat_that_the_server_has_not_heard_of_yet() {
    let world = World::new();
    let summary = world.unheard_chat(Folder::empty().path());
    let chat = summary.chat;

    let read = world.call(chat, "read_todos", json!({}));
    let heard = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        world.add(summary);
    };
    let (read, ()) = tokio::join!(read, heard);

    assert_eq!(read.unwrap(), "[]");
}

#[tokio::test(start_paused = true)]
async fn a_chat_of_another_app_reaches_the_workspaces_of_its_group() {
    let world = World::new();
    let folder = Folder::empty();
    folder.write("inner/one.txt", "one");
    let outside = Folder::empty();
    let workspace = world.add_chat(folder.path());
    let other = ChatId::generate();

    let listed = world.call(other, "list_workspaces", json!({})).await;
    assert!(listed.unwrap().contains(&workspace.to_string()));
    let named = json!({ "id": workspace });
    world.call(other, "read_workspace", named).await.unwrap();

    let send = json!({ "id": workspace, "message": "The build is green" });
    world.call(other, "send_to_workspace", send).await.unwrap();
    let prompts = world.prompts_after(1).await;
    assert_eq!(
        prompts[0].1,
        "Mycelium Workspaces: a message from the agent of the chat \"Release captain\".\n\n\
         The build is green"
    );

    let without_folder = json!({ "message": "Fix the timer" });
    let refused = world.call(other, "start_workspace", without_folder).await;
    assert_eq!(
        refused.unwrap_err(),
        "This chat is not a workspace. Give the folder of a workspace in your group"
    );
    let start = |folder: String| json!({ "message": "Fix the timer", "folder": folder });
    let elsewhere = start(outside.path().display().to_string());
    let refused = world.call(other, "start_workspace", elsewhere).await;
    refused.unwrap_err();
    assert!(world.started().is_empty());

    let inner = start(format!("{}/inner", folder.path().display()));
    world.call(other, "start_workspace", inner).await.unwrap();
    assert_eq!(world.started()[0].group, world.group);
}

#[tokio::test(start_paused = true)]
async fn an_agent_keeps_a_to_do_list_and_a_walkthrough() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();

    let todos = json!({ "todos": [
        { "text": "Add the delays", "state": "done" },
        { "text": "Write the test", "state": "current" },
    ] });
    world.call(chat, "set_todos", todos).await.unwrap();
    window
        .item(
            &Key::Todos(chat),
            |item| matches!(item, Item::Todos(todos) if todos.len() == 2),
        )
        .await;

    let step = |is_key: bool| {
        json!({
            "title": "Three retries", "text": "With a growing delay", "is_key": is_key,
            "changes": [{ "path": "src/webhooks.rs", "hunks": [0] }],
        })
    };
    let walkthrough = |steps| {
        json!({
            "scope": "uncommitted", "sections": [{ "title": "Retry", "steps": steps }],
        })
    };
    let without_key = walkthrough(json!([step(false)]));
    let refused = world.call(chat, "write_walkthrough", without_key).await;
    assert!(refused.unwrap_err().contains("exactly one"));
    let good = walkthrough(json!([step(true), step(false)]));
    world.call(chat, "write_walkthrough", good).await.unwrap();
    window.item(&Key::Walkthrough(chat), |_| true).await;
}

#[tokio::test(start_paused = true)]
async fn only_an_assistant_can_ask_for_secrets_and_schedules() {
    let world = World::new();
    let chat = world.add_chat(Folder::empty().path());
    let calls = [
        (
            "request_secret",
            json!({ "name": "SITE_TOKEN", "reason": "To publish" }),
        ),
        (
            "add_schedule",
            json!({ "name": "Check", "message": "Check", "repeats": "daily", "time": "09:00" }),
        ),
        ("list_schedules", json!({})),
    ];

    for (tool, arguments) in calls {
        let result = world.call(chat, tool, arguments).await;
        assert_eq!(result.unwrap_err(), "Only an assistant can do this");
    }
}

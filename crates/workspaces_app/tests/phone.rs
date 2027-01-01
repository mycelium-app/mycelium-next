#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, path::Path, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui_kit::{
    BackGestureEvent, BackGesturePhase, Pixels, PlatformInput, Point, Role, ScrollDelta,
    ScrollEvent, ScrollSource, TestAppContext, TouchPhase, point, px,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_client::desktop::Update;
use runtime_protocol::{
    app::ChannelId,
    command::{Command, HarnessState, HarnessSummary},
    desktop::{Command as DesktopCommand, Frame, Request as DesktopRequest, State as Desktop},
    id::{ChatId, GroupId, HarnessId, MachineId, PromptId, RouteId, Tag, Timestamp},
    log::{AcpMessage, AcpSide, ChatCreated, Event, PromptAccepted, PromptQueued, Status},
    mcp::PersonState,
    raw::RawJson,
    settings::{Group, GroupPolicy, Machine, Role as MachineRole, Rule, SettingId},
};
use serde_json::{Value, json};
use support::{NOW, Repositories, World, machine, ready_to_start, server, started, workspace};
use ui_chat::touch;
use uuid::Uuid;
use workspaces_protocol::{
    ASSISTANT_TAG,
    files::Entry,
    git::{
        Branch, ChangedFile, Commit, CommitSummary, FileChange, FileDiff, Hunk, Line, LineKind,
        Repository, Request, Side, StackBranch, State,
    },
    message::{Request as ToServer, TerminalId, ToWindow},
    record::{
        Assistant, AssistantId, Item, Key, Walkthrough, WalkthroughChange, WalkthroughScope,
        WalkthroughSection, WalkthroughStep,
    },
};

const WIDTH: Pixels = px(360.);
/// How much wider "No folder", "atlas" and "No Group" are in the letters of a test, which
/// are all 8.4 px wide, than in the font of the app.
const WIDER_LETTERS: Pixels = px(29.);
const LIST: &str = "Workspaces";
const TITLE: &str = "Retry failed webhooks";
const ROW: &str = "Retry failed webhooks, harbour, 2m";
const TO_LIST: &str = "Back to the workspaces";
const TO_CHAT: &str = "Back to the chat";
const PARTS: &str = "Show side panel";
const VIEW: &str = "The desktop of this chat";
const FILE: &str = "src/webhooks.rs, 18 added, 4 removed";
/// Under the tabs, where nothing scrolls sideways.
const FREE: Point<Pixels> = point(px(180.), px(640.));

fn group(name: &str, icon: &str, colour: &str) -> (GroupId, (SettingId, RawJson)) {
    let id = GroupId::generate();
    let group = Group {
        name: name.to_owned(),
        icon: icon.to_owned(),
        colour: colour.to_owned(),
        machines: [MachineId::new("atlas-id")].into(),
        move_when_offline: false,
        folder_policy: GroupPolicy::Isolated,
        throwaway_policy: GroupPolicy::Isolated,
        routes: Default::default(),
        default_route: None::<RouteId>,
        tools: Default::default(),
        server_rules: Default::default(),
        readers: Default::default(),
    };
    let setting = (SettingId::Group(Some(id)), RawJson::of(&group).unwrap());
    (id, setting)
}

fn changed(path: &str, added: u32, removed: u32) -> ChangedFile {
    ChangedFile {
        path: path.to_owned(),
        old_path: None,
        change: FileChange::Changed,
        added: Some(added),
        removed: Some(removed),
    }
}

fn diff() -> FileDiff {
    let line = |kind, text: &str| Line {
        kind,
        text: text.to_owned(),
        ends_file: false,
    };
    let (kept, removed, added) = (LineKind::Same, LineKind::Removed, LineKind::Added);
    FileDiff {
        path: "src/webhooks.rs".to_owned(),
        old_path: None,
        hunks: vec![Hunk {
            old_start: 11,
            old_lines: 5,
            new_start: 11,
            new_lines: 11,
            lines: vec![
                line(kept, "use crate::hook::Hook;"),
                line(kept, ""),
                line(removed, "pub async fn deliver(hook: &Hook) {"),
                line(removed, "    send(hook).await.ok();"),
                line(removed, "}"),
                line(added, "const DELAYS: [u64; 3] = [1, 4, 16];"),
                line(added, ""),
                line(added, "pub async fn deliver(hook: &Hook) {"),
                line(added, "    for delay in DELAYS {"),
                line(added, "        match send(hook).await {"),
                line(
                    added,
                    "            Err(e) if e.is_temporary() => sleep(secs(delay)).await,",
                ),
                line(added, "            result => return result,"),
                line(added, "        }"),
                line(added, "    }"),
                line(added, "}"),
            ],
        }],
        is_cut: false,
        is_binary: false,
    }
}

fn entry(name: &str, is_folder: bool) -> Entry {
    Entry {
        name: name.to_owned(),
        is_folder,
        changed_at: None,
    }
}

fn assistant(name: &str, icon: &str, colour: &str) -> (Key, Item) {
    let assistant = Assistant {
        name: name.to_owned(),
        icon: icon.to_owned(),
        colour: colour.to_owned(),
        route: None,
        machine: None,
        created_at: Timestamp(NOW - 7 * 24 * 3_600_000),
        new_chat: None,
    };
    (
        Key::Assistant(AssistantId::generate()),
        Item::Assistant(assistant),
    )
}

/// What the boards show: three workspaces and two assistants in three groups.
fn studio() -> (World, ChatId) {
    let mut retry = workspace(TITLE, "/code/harbour", Status::Waiting, 2);
    let mut library = workspace("Update image library", "/code/tidepool", Status::Idle, 40);
    let mut tables = workspace(
        "Rename the billing tables",
        "/code/ledger",
        Status::Working,
        1,
    );
    let chat = retry.chat;
    let work = group("Work", "briefcase", "teal");
    let personal = group("Personal", "house", "purple");
    for summary in [&mut retry, &mut library, &mut tables] {
        summary.machine = Some(MachineId::new("atlas-id"));
        summary.agent = Some(HarnessId::new("claude"));
        summary.group = Some(work.0);
    }

    let captain = assistant("Release captain", "star", "yellow");
    let Key::Assistant(id) = captain.0 else {
        panic!("it is an assistant");
    };
    let mut waiting = workspace("Release captain", "/", Status::Waiting, 5);
    waiting.chat = id.first_chat();
    waiting.group = Some(work.0);
    waiting.tags.insert(Tag::new(ASSISTANT_TAG));

    let mut world = ready_to_start(vec![retry, library, tables, waiting]);
    world.machines.clear();
    world.sign_in();
    world.harnesses = vec![HarnessSummary {
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: false,
        name: "Claude".to_owned(),
        state: HarnessState::Ready,
        takes_images: true,
        models: Vec::new(),
    }];
    let (mut own, setting) = machine("Pixel", false, MachineRole::Viewer);
    own.machine = MachineId::new("phone-id");
    world.machines.push(own);
    world
        .settings
        .push((SettingId::Machine(MachineId::new("phone-id")), setting.1));
    let archivist = assistant("Archivist", "book", "purple");
    world.records = vec![
        (Some(personal.0), archivist.0, archivist.1),
        (Some(work.0), captain.0, captain.1),
    ];
    world.records.push((
        Some(work.0),
        Key::Walkthrough(chat),
        Item::Walkthrough(walkthrough()),
    ));
    let route = world.settings.iter().find_map(|(id, _)| match id {
        SettingId::Route(route) => Some(*route),
        _ => None,
    });
    let groups = [work.1, personal.1].map(|(id, value)| {
        let mut group: Group = value.read().unwrap();
        group.routes = route.into_iter().collect();
        group.default_route = route;
        (id, RawJson::of(&group).unwrap())
    });
    world.settings.extend(groups);
    world.git.state = State::Repository(Repository {
        branch: Some("retry-webhooks".to_owned()),
        upstream: Some("origin/retry-webhooks".to_owned()),
        ahead: 1,
        behind: 0,
        staged: vec![
            changed("src/webhooks.rs", 18, 4),
            changed("src/settings.rs", 6, 0),
        ],
        unstaged: vec![changed("tests/webhooks.rs", 31, 0)],
        last_commit: Some("Add a queue for hooks".to_owned()),
        can_undo: true,
    });
    world.git.diffs = vec![diff()];
    let commit = |id: &str, title: &str, parents: &[&str]| CommitSummary {
        id: id.to_owned(),
        parents: parents.iter().map(|id| (*id).to_owned()).collect(),
        title: title.to_owned(),
        author: "Claude".to_owned(),
        is_own: false,
        at: Timestamp(NOW - 3_600_000),
        refs: vec!["retry-webhooks".to_owned()],
    };
    let on_stack = |name: &str, needs_sync: bool| StackBranch {
        name: name.to_owned(),
        is_current: name == "retry-webhooks",
        is_main: name == "main",
        is_pushed: !needs_sync,
        needs_sync,
    };
    world.git.stack = vec![
        on_stack("retry-webhooks", false),
        on_stack("split-sender", true),
        on_stack("main", false),
    ];
    let branch = |name: &str| Branch {
        name: name.to_owned(),
        is_remote: false,
        is_current: name == "retry-webhooks",
        at: Timestamp(NOW - 3_600_000),
        title: "Add a queue for hooks".to_owned(),
    };
    world.git.branches = vec![
        branch("retry-webhooks"),
        branch("split-sender"),
        branch("main"),
    ];
    world.git.commits = vec![
        commit(
            "a1b2c3d4",
            "Add a queue for hooks that a server did not take",
            &["e5f6a7b8"],
        ),
        commit("e5f6a7b8", "Start harbour", &[]),
    ];
    world.tree = [
        (
            String::new(),
            vec![
                entry("src", true),
                entry("tests", true),
                entry("Cargo.toml", false),
                entry("README.md", false),
            ],
        ),
        (
            "src".to_owned(),
            vec![
                entry("main.rs", false),
                entry("settings.rs", false),
                entry("webhooks.rs", false),
            ],
        ),
        ("tests".to_owned(), vec![entry("webhooks.rs", false)]),
    ]
    .into();
    let code = diff().hunks[0]
        .lines
        .iter()
        .filter(|line| line.kind != LineKind::Removed)
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    world.texts.insert("src/webhooks.rs".to_owned(), code);
    world.artefacts.artefacts = vec![
        artefact("Webhook retries", "markdown", chat),
        artefact("Delivery states", "drawing", chat),
    ];
    world.artefacts.text = "# Webhook retries\n\nA failed webhook is sent three times.".to_owned();
    (world, chat)
}

fn walkthrough() -> Walkthrough {
    let step = |title: &str, path: &str| WalkthroughStep {
        title: title.to_owned(),
        text: "The loop waits longer each time.".to_owned(),
        is_key: false,
        changes: vec![WalkthroughChange {
            path: path.to_owned(),
            hunks: Vec::new(),
        }],
    };
    Walkthrough {
        scope: WalkthroughScope::Uncommitted,
        sections: vec![WalkthroughSection {
            title: "Retrying".to_owned(),
            steps: vec![
                step("Where the delays live", "src/settings.rs"),
                step("Try again on a timeout", "src/webhooks.rs"),
            ],
        }],
        at: Timestamp(NOW - 60_000),
    }
}

fn artefact(title: &str, kind: &str, chat: ChatId) -> artefacts_client::Artefact {
    let artefact = json!({
        "id": Uuid::new_v4(),
        "kind": kind,
        "title": title,
        "latestVersion": 2,
        "mediaType": "text/markdown",
        "size": 20,
        "collectionId": null,
        "groupIds": [],
        "isPublic": false,
        "isStarred": false,
        "hasThumbnail": false,
        "chatId": chat,
        "createdByKind": "agent",
        "editedByName": "Claude",
        "updatedAt": "2026-12-28T21:00:00Z",
    });
    serde_json::from_value(artefact).unwrap()
}

fn open(world: &mut World, cx: &mut TestAppContext) {
    cx.update(|cx| touch::init(MachineId::new("phone-id"), cx));
    world.open(WIDTH, cx);
}

/// The phone with its list.
fn phone(cx: &mut TestAppContext) -> (World, ChatId) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut world, chat) = studio();
    open(&mut world, cx);
    (world, chat)
}

/// The phone with a workspace that waits for an answer.
fn in_chat(cx: &mut TestAppContext) -> (World, ChatId) {
    let (mut world, chat) = phone(cx);
    world.click(ROW, cx);
    talk(&world, chat);
    (world, chat)
}

fn in_parts(cx: &mut TestAppContext) -> (World, ChatId) {
    let (mut world, chat) = in_chat(cx);
    world.click(PARTS, cx);
    (world, chat)
}

fn talk(world: &World, chat: ChatId) {
    let asked = json!([{ "type": "text", "text":
        "Failed webhooks are never retried. Add three retries with a growing delay, and a test." }]);
    let prompt = PromptId::generate();
    let queued = PromptQueued {
        prompt,
        content: RawJson::of(&asked).unwrap(),
    };
    let accepted = PromptAccepted {
        prompt,
        message_id: "m".to_owned(),
    };
    let acp = |from, message: Value| {
        Event::from(AcpMessage {
            from,
            message: RawJson::of(&message).unwrap(),
        })
    };
    let said = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "s",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "messageId": "a",
            "content": { "type": "text", "text":
                "Failed webhooks are now retried after 1, 4 and 16 seconds." }
        }
    } });
    let question = json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/request_permission",
        "params": {
            "sessionId": "s",
            "title": "Allow a connection to crates.io?",
            "subject": {
                "type": "command", "command": "cargo add tokio-retry", "cwd": "/code/harbour"
            },
            "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "always", "name": "Always allow", "kind": "allow_always" },
                { "optionId": "no", "name": "Deny", "kind": "reject_once" }
            ]
        }
    });
    let mut list = world.list.iter();
    let summary = list.find(|summary| summary.chat == chat).unwrap();
    let route = world.settings.iter().find_map(|(id, _)| match id {
        SettingId::Route(route) => Some(*route),
        _ => None,
    });
    let created = ChatCreated {
        group: summary.group,
        folder: summary.folder.clone(),
        tags: summary.tags.clone(),
        route,
        agent: None,
        limits: Default::default(),
    };
    let events = vec![
        Event::from(created),
        Event::from(queued),
        Event::from(accepted),
        acp(AcpSide::Agent, said),
        acp(AcpSide::Runtime, question),
    ];
    world.log(chat, 1, events);
}

/// Returns whether the window took the back gesture, and did not leave it to Android.
fn go_back(world: &mut World, cx: &mut TestAppContext) -> bool {
    let back = |phase| {
        PlatformInput::BackGesture(BackGestureEvent {
            phase,
            ..BackGestureEvent::default()
        })
    };
    world.act(cx, |window, cx| {
        let started = window.dispatch_event(back(BackGesturePhase::Started), cx);
        if started.default_prevented {
            window.dispatch_event(back(BackGesturePhase::Committed), cx);
        }

        started.default_prevented
    })
}

/// Moves a finger sideways by this much, and lets go.
fn swipe(world: &mut World, at: Point<Pixels>, by: f32, cx: &mut TestAppContext) {
    let steps = [
        (TouchPhase::Started, by / 10.),
        (TouchPhase::Moved, by * 0.9),
        (TouchPhase::Ended, 0.),
    ];
    for (touch_phase, by) in steps {
        let scrolled = ScrollEvent {
            position: at,
            delta: ScrollDelta::Pixels(point(px(by), px(0.))),
            touch_phase,
            source: ScrollSource::Touch,
            ..ScrollEvent::default()
        };
        world.act(cx, |window, cx| {
            window.dispatch_event(PlatformInput::Scroll(scrolled), cx);
        });
        cx.executor().advance_clock(Duration::from_millis(100));
    }

    cx.executor().advance_clock(touch::SLIDE);
    world.act(cx, |_, _| {});
}

/// What is not whole inside the window, or too small for a finger.
fn unfit(world: &mut World, cx: &mut TestAppContext) -> Vec<String> {
    let roles = [
        Role::Button,
        Role::Tab,
        Role::CheckBox,
        Role::RadioButton,
        Role::MenuItem,
        Role::ListBoxOption,
        Role::Link,
        Role::Heading,
    ];
    world.act(cx, |window, _| {
        let found = roles.into_iter().flat_map(|role| {
            let found = window.find_all_by_role(role);
            found.into_iter().map(move |found| (role, found))
        });
        let unfit = found.filter(|(role, found)| {
            let bounds = found.bounds();
            let is_inside = bounds.left() >= px(0.) && bounds.right() <= WIDTH;
            let (width, height) = match role {
                Role::Heading => (px(0.), px(0.)),
                _ if SMALLER.contains(&found.label().unwrap_or_default()) => (px(32.), px(44.)),
                _ => (px(48.), px(48.)),
            };
            !is_inside || bounds.size.width < width || bounds.size.height < height
        });
        unfit
            .map(|(role, found)| {
                let bounds = found.bounds();
                let label = found.label().unwrap_or_default().to_owned();
                format!("{role:?} {label:?} {bounds:?}")
            })
            .collect()
    })
}

/// The boards draw these 44 px high or wide: the choice beside Allow, tabs, segments and the keys of the terminal.
const SMALLER: [&str; 18] = [
    "More ways to allow",
    "Git",
    "Files",
    "Terminal",
    "Artefacts",
    "Desktop",
    "Changes",
    "History",
    "Graph",
    "Stack",
    "Escape",
    "Tab",
    "Control",
    "Alt",
    "Left",
    "Up",
    "Down",
    "Right",
];

fn assert_fits(world: &mut World, what: &str, cx: &mut TestAppContext) {
    let unfit = unfit(world, cx);
    assert!(unfit.is_empty(), "{what}: {unfit:#?}");
}

#[gpui_kit::test]
fn it_opens_in_the_list_with_what_the_board_has(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    for label in [
        LIST,
        "Needs you, 2",
        "More",
        "Search titles, folders and branches",
        "Assistants",
        "Needs input",
        ROW,
        "Ready to review",
        "Update image library, tidepool, 40m",
        "Working",
        "Rename the billing tables, ledger, 1m",
        "New workspace",
    ] {
        assert!(world.sees(label, cx), "{label}");
    }

    assert!(!world.sees("Show sidebar", cx));
    assert!(!world.sees("Message", cx), "a workspace is its own page");
    assert_fits(&mut world, "the list", cx);
    assert!(!go_back(&mut world, cx), "Android closes the app");
}

#[gpui_kit::test]
fn a_workspace_is_a_page_and_back_goes_to_the_list(cx: &mut TestAppContext) {
    let (mut world, _) = in_chat(cx);
    assert!(!world.sees(ROW, cx));
    for label in [TITLE, PARTS, "More for this workspace", "Allow"] {
        assert!(world.sees(label, cx), "{label}");
    }

    assert_fits(&mut world, "the chat", cx);
    assert!(go_back(&mut world, cx));
    assert!(world.sees(ROW, cx));

    world.click(ROW, cx);
    world.click(TO_LIST, cx);
    assert!(world.sees(ROW, cx));
}

#[gpui_kit::test]
fn swiping_goes_to_git_then_to_the_other_parts_and_back(cx: &mut TestAppContext) {
    let (mut world, _) = in_chat(cx);
    swipe(&mut world, FREE, -200., cx);
    assert!(world.sees("Staged", cx));
    swipe(&mut world, FREE, -200., cx);
    assert!(world.sees("README.md", cx));
    swipe(&mut world, FREE, 200., cx);
    assert!(world.sees("Staged", cx));
    swipe(&mut world, FREE, 200., cx);
    assert!(world.sees("Allow", cx));
    swipe(&mut world, FREE, 200., cx);
    assert!(world.sees(ROW, cx));
}

#[gpui_kit::test]
fn the_buttons_reach_the_same_pages_as_the_finger(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    assert!(world.sees("Staged", cx));
    world.click("Files", cx);
    assert!(world.sees("README.md", cx));
    world.click(TO_CHAT, cx);
    assert!(world.sees("Allow", cx));
}

#[gpui_kit::test]
fn a_file_is_staged_and_read_with_a_finger(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    assert_fits(&mut world, "Git", cx);
    world.click("Stage tests/webhooks.rs", cx);
    let paths = vec!["tests/webhooks.rs".to_owned()];
    assert!(world.git.asked.contains(&Request::Stage { paths }));

    world.click(FILE, cx);
    assert!(world.sees("Added line 13: const DELAYS: [u64; 3] = [1, 4, 16];", cx));
    assert!(!world.sees("Staged", cx), "the change fills the window");
    assert_fits(&mut world, "a change", cx);
    world.click("Unstage src/webhooks.rs", cx);
    let paths = vec!["src/webhooks.rs".to_owned()];
    assert!(world.git.asked.contains(&Request::Unstage { paths }));

    assert!(go_back(&mut world, cx));
    assert!(world.sees("Commit message", cx));
}

#[gpui_kit::test]
fn wide_code_scrolls_before_the_page_goes(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click(FILE, cx);
    let in_code = point(px(180.), px(200.));
    swipe(&mut world, in_code, -60., cx);
    swipe(&mut world, in_code, 40., cx);
    let shown = Request::Diff {
        path: "src/webhooks.rs".to_owned(),
        side: Side::Staged,
    };
    assert!(world.git.asked.contains(&shown));
    assert!(
        world.sees("Unstage src/webhooks.rs", cx),
        "only the code moved"
    );
}

#[gpui_kit::test]
fn a_commit_is_made_with_a_message(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Commit message", cx);
    world.type_text("Retry three times", cx);
    world.click("Commit", cx);
    let commit = Commit {
        message: "Retry three times".to_owned(),
        amend: false,
        sign_off: false,
        skip_hooks: false,
        push: false,
    };
    assert!(world.git.asked.contains(&Request::Commit(commit)));

    world.click("Commit options", cx);
    for label in ["Stage all", "Commit and push", "Undo the last commit"] {
        assert!(world.sees(label, cx), "{label}");
    }

    assert_fits(&mut world, "the sheet of the commit", cx);
}

#[gpui_kit::test]
fn a_branch_is_chosen_in_a_sheet(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Switch branch, now on retry-webhooks", cx);
    assert!(world.git.asked.contains(&Request::Branches));
    assert_fits(&mut world, "the branches", cx);
    assert!(go_back(&mut world, cx));
    assert!(world.sees("Staged", cx), "back closes only the sheet");
}

#[gpui_kit::test]
fn a_file_is_read_on_its_own_page(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Files", cx);
    world.click("src", cx);
    assert_fits(&mut world, "the files", cx);
    world.click("src/webhooks.rs", cx);
    assert!(world.sees("Line 1: use crate::hook::Hook;", cx));
    assert!(world.sees("Download webhooks.rs", cx));
    assert_fits(&mut world, "a file", cx);
    world.click("Back", cx);
    assert!(world.sees("README.md", cx));
}

#[gpui_kit::test]
fn a_file_goes_to_the_document_that_was_chosen(cx: &mut TestAppContext) {
    let refuse_whole_file = |path: &Path| match fs::read_to_string(path).unwrap().as_str() {
        "All of it" => Err("No space is left".to_owned()),
        _ => Ok(()),
    };
    cx.update(|cx| touch::set_saver(refuse_whole_file, cx));
    let (mut world, _) = in_parts(cx);
    world
        .texts
        .insert("README.md".to_owned(), "All of it".to_owned());
    world.click("Files", cx);
    world.click("README.md", cx);
    world.click("Download README.md", cx);
    let folder = tempfile::tempdir().unwrap();
    cx.simulate_new_path_selection(|_| Some(folder.path().join("README.md")));
    world.settle(cx);
    assert!(world.sees("The file was not downloaded", cx));
}

#[gpui_kit::test]
fn a_phone_follows_the_machine_it_is_connected_through(cx: &mut TestAppContext) {
    let (mut world, _) = studio();
    let (other, setting) = machine("orion", false, MachineRole::Worker);
    world.machines.insert(0, other);
    world.settings.push(setting);
    open(&mut world, cx);
    world.settle(cx);
    let asked = world.asked.iter();
    let followed = asked.filter(|(_, request)| matches!(request, ToServer::Follow));
    let on: Vec<_> = followed.map(|(machine, _)| machine.clone()).collect();
    assert_eq!(on, [Some(MachineId::new("atlas-id"))]);
}

fn typed(world: &World) -> String {
    let typed = world.asked.iter().filter_map(|(_, request)| match request {
        ToServer::Type { bytes, .. } => Some(BASE64.decode(bytes).unwrap()),
        _ => None,
    });
    String::from_utf8(typed.flatten().collect()).unwrap()
}

fn output(world: &World, text: &str) {
    world.say(
        ChannelId(2),
        &ToWindow::Output {
            terminal: TerminalId(1),
            bytes: BASE64.encode(text),
        },
    );
}

#[gpui_kit::test]
fn the_row_of_keys_types_what_a_soft_keyboard_lacks(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Terminal", cx);
    output(&world, "$ ");
    assert_fits(&mut world, "the terminal", cx);
    for key in ["Escape", "Tab", "Left", "Up", "Down", "Right"] {
        world.click(key, cx);
    }

    assert_eq!(typed(&world), "\x1b\t\x1b[D\x1b[A\x1b[B\x1b[C");
}

#[gpui_kit::test]
fn a_held_key_counts_for_the_next_letter_only(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Terminal", cx);
    output(&world, "$ ");
    world.click("$", cx);
    world.click("Control", cx);
    world.type_text("c", cx);
    world.type_text("c", cx);
    world.click("Alt", cx);
    world.type_text("b", cx);
    assert_eq!(typed(&world), "\x03c\x1bb");
}

#[gpui_kit::test]
fn an_artefact_opens_over_the_list_of_them(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    world.click("Artefacts", cx);
    assert!(world.sees("Delivery states, Drawing, 1 hour ago", cx));
    assert_fits(&mut world, "the artefacts of a workspace", cx);
    world.click("Webhook retries, Markdown, 1 hour ago", cx);
    assert!(!world.sees("Delivery states, Drawing, 1 hour ago", cx));
    assert_fits(&mut world, "an artefact", cx);
    assert!(go_back(&mut world, cx));
    assert!(world.sees("Delivery states, Drawing, 1 hour ago", cx));
}

fn show_desktop(world: &mut World, cx: &mut TestAppContext) {
    world.click("Desktop", cx);
    let frame = Frame {
        width: 160,
        height: 100,
        pixels: vec![200; 160 * 100 * 4].into(),
    };
    let desktop = world.desktops.last_mut().unwrap();
    let state = Desktop::Agent;
    let update = Update::State {
        state,
        has_control: false,
    };
    desktop.updates.send(update).unwrap();
    desktop.frames.send(Some(frame)).unwrap();
    world.settle(cx);
}

#[gpui_kit::test]
fn the_desktop_is_taken_over_with_a_wide_button(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    show_desktop(&mut world, cx);
    assert!(world.sees(VIEW, cx));
    assert!(world.sees("Claude is using it", cx));
    assert!(!world.sees("Expand the desktop", cx));
    assert_fits(&mut world, "the desktop", cx);
    world.click("Take over", cx);
    let request = world
        .desktops
        .last_mut()
        .unwrap()
        .requests
        .try_recv()
        .unwrap();
    assert!(matches!(
        request,
        DesktopRequest::Command(DesktopCommand::TakeOver)
    ));
}

#[gpui_kit::test]
fn a_swipe_over_a_desktop_in_use_moves_no_page(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    show_desktop(&mut world, cx);
    world.click("Take over", cx);
    let update = Update::State {
        state: Desktop::TakenOver,
        has_control: true,
    };
    let desktop = world.desktops.last_mut().unwrap();
    desktop.updates.send(update).unwrap();
    world.settle(cx);
    swipe(&mut world, point(px(180.), px(220.)), 200., cx);
    assert!(world.sees("Hand back", cx));
}

#[gpui_kit::test]
fn a_workspace_starts_from_the_list(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    world.click("New workspace", cx);
    assert!(world.sees("Folder: No folder", cx));
    assert_fits(&mut world, "a new workspace", cx);
    world.type_text("Why do the webhook tests fail on Mondays?", cx);
    world.click("Send", cx);
    assert!(started(&world).tags.contains(&Tag::new("workspaces")));
}

#[gpui_kit::test]
fn short_choices_of_a_new_workspace_stand_on_one_row(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    cx.update(|cx| touch::init(MachineId::new("phone-id"), cx));
    let (mut world, _) = studio();
    let width = WIDTH + WIDER_LETTERS;
    world.open(width, cx);
    world.click("New workspace", cx);
    let choices = ["Folder: No folder", "Machine: atlas", "Group: No Group"];
    let [folder, machine, group] = world.act(cx, |window, _| {
        choices.map(|label| window.find_by_label(label).bounds())
    });
    assert_eq!(folder.top(), machine.top());
    assert_eq!(machine.top(), group.top());
    assert!(folder.right() <= machine.left() && machine.right() <= group.left());
    assert!(group.right() <= width, "{group:?}");
}

#[gpui_kit::test]
fn a_folder_is_chosen_in_a_sheet(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut world, _) = studio();
    let tool = world.git_tools(&[("github.com", Rule::Allow)])[0];
    let found = Repositories::Found(vec![
        "https://github.com/studio/harbour",
        "https://github.com/studio/harbour-docs",
    ]);
    world.repositories.insert(tool, found);
    open(&mut world, cx);
    world.click("New workspace", cx);
    world.click("Folder: No folder", cx);
    assert!(world.sees("harbour, /code/harbour", cx));
    assert_fits(&mut world, "the folders", cx);
    world.click("harbour, /code/harbour", cx);
    assert!(world.sees("Folder: harbour", cx));
    assert!(!world.sees("Folders on atlas", cx));
}

#[gpui_kit::test]
fn the_other_pages_open_from_the_list_and_lead_back(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    for (entry, title) in [
        ("Artefacts", "Artefacts"),
        ("History", "History"),
        ("Appearance", "Appearance"),
    ] {
        world.click("More", cx);
        assert_fits(&mut world, "the sheet of the list", cx);
        world.click(entry, cx);
        assert!(world.sees(title, cx) && !world.sees(ROW, cx), "{title}");
        assert_fits(&mut world, title, cx);
        assert!(go_back(&mut world, cx));
        assert!(world.sees(ROW, cx), "{title}");
    }

    world.click("Needs you, 2", cx);
    assert!(!world.sees(ROW, cx));
    assert_fits(&mut world, "what needs you", cx);
    world.click("Back", cx);
    assert!(world.sees(ROW, cx));
}

#[gpui_kit::test]
fn the_list_shows_one_group(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    world.click("More", cx);
    world.click("Group, All groups", cx);
    assert_fits(&mut world, "the groups", cx);
    world.click("Personal", cx);
    assert!(!world.sees(ROW, cx));
}

#[gpui_kit::test]
fn a_press_beside_a_sheet_closes_it(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    world.click("More", cx);
    assert!(world.sees("Group, All groups", cx));
    world.act(cx, |window, cx| {
        let beside = point(px(180.), px(100.));
        window.drag(beside, beside, cx);
    });
    assert!(!world.sees("Group, All groups", cx));
    assert!(world.sees(ROW, cx));
}

fn open_outside_artefacts(change: impl FnOnce(&mut World), cx: &mut TestAppContext) -> World {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (mut world, _) = studio();
    change(&mut world);
    open(&mut world, cx);
    world.click("More", cx);
    world.click("Artefacts", cx);
    world
}

#[gpui_kit::test]
fn a_phone_without_the_right_says_how_to_open_artefacts(cx: &mut TestAppContext) {
    let take_right = |world: &mut World| {
        let phone = SettingId::Machine(MachineId::new("phone-id"));
        let setting = world.settings.iter_mut().find(|(id, _)| *id == phone);
        let (_, value) = setting.unwrap();
        let mut machine: Machine = value.read().unwrap();
        machine.can_change_settings = false;
        *value = RawJson::of(&machine).unwrap();
    };
    let mut world = open_outside_artefacts(take_right, cx);
    assert!(world.sees("Artefacts can't open on this phone", cx));
    assert!(world.sees(
        "It uses your own sign-in. On a computer, open Network in the settings of Mycelium \
         Runtime and let this phone change settings.",
        cx
    ));
    assert!(world.artefacts.opened.is_empty());
    assert_fits(&mut world, "artefacts without the right", cx);

    world.click("Back", cx);
    world.click(ROW, cx);
    world.click(PARTS, cx);
    world.click("Artefacts", cx);
    assert!(world.sees("Artefacts can't open on this phone", cx));
}

#[gpui_kit::test]
fn a_phone_sends_to_a_computer_to_sign_in(cx: &mut TestAppContext) {
    let sign_out = |world: &mut World| {
        world.artefacts.servers = vec![server(PersonState::NotSignedIn)];
    };
    let mut world = open_outside_artefacts(sign_out, cx);
    assert!(world.sees("Sign in to Artefacts", cx));
    assert!(world.sees(
        "You can do that on a computer, in the settings of Mycelium Runtime.",
        cx
    ));
    assert!(!world.sees("Open Runtime's settings", cx));
}

#[gpui_kit::test]
fn a_phone_asks_for_nothing_that_it_does_not_have(cx: &mut TestAppContext) {
    let (mut world, _) = in_chat(cx);
    world.click("More for this workspace", cx);
    for label in ["Open folder", "Open in an editor"] {
        assert!(!world.sees(label, cx), "{label}");
    }

    assert_fits(&mut world, "the sheet of a workspace", cx);
    let is_import = |command: &Command| matches!(command, Command::ImportChats(_));
    assert!(!world.commands.iter().any(is_import));
}

const COMMIT: &str = "Add a queue for hooks that a server did not take, Claude, 1 hour ago";

#[gpui_kit::test]
fn the_other_views_of_git_fit_and_a_commit_has_its_own_page(cx: &mut TestAppContext) {
    let (mut world, _) = in_parts(cx);
    for view in ["History", "Graph", "Stack"] {
        world.click(view, cx);
        assert_fits(&mut world, view, cx);
    }

    world.click("History", cx);
    world.click(COMMIT, cx);
    assert!(!world.sees(COMMIT, cx));
    assert_fits(&mut world, "a commit", cx);
    world.click("Back", cx);
    assert!(world.sees(COMMIT, cx));
}

#[gpui_kit::test]
fn a_walkthrough_is_read_on_its_own_page(cx: &mut TestAppContext) {
    let (mut world, _) = in_chat(cx);
    world.click("More for this workspace", cx);
    world.click("Walk me through it", cx);
    assert!(world.sees("src/settings.rs", cx));
    assert_fits(&mut world, "a walkthrough", cx);
    world.click("Next step", cx);
    world.click("Done", cx);
    assert!(world.sees("Allow", cx));
}

#[gpui_kit::test]
fn the_pages_of_assistants_fit(cx: &mut TestAppContext) {
    let (mut world, _) = phone(cx);
    world.click("Work, Release captain, Needs input", cx);
    world.click(PARTS, cx);
    assert_fits(&mut world, "an assistant", cx);
    world.click(TO_CHAT, cx);
    world.click(TO_LIST, cx);
    world.click("Show all assistants", cx);
    assert_fits(&mut world, "the assistants", cx);
    world.click("New assistant", cx);
    assert_fits(&mut world, "a new assistant", cx);
    assert!(go_back(&mut world, cx));
    assert!(world.sees("New assistant", cx));
    assert!(go_back(&mut world, cx));
    assert!(world.sees(ROW, cx));
}

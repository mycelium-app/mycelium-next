#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command as Program, time::Duration,
};

use artefacts_client::{
    Artefact, Collection, Comment, Connection, Level, Match, Page, Reader, Sharing, Version,
};
use gpui_kit::{
    Pixels, Role, TestAppContext,
    component::WindowExt,
    px,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_protocol::{
    app,
    command::{FromServer, MachineSummary},
    id::{ChatId, GroupId, MachineId, Position, Term, Timestamp},
    log::{AcpMessage, AcpSide, Entry, Event, Status},
    mcp::PersonState,
    person::LONGEST_PART,
    raw::RawJson,
    settings::{Group, GroupPolicy, Machine, Role as MachineRole, SettingId},
};
use serde_json::{Value, from_value, json};
use support::{NOW, Setting, World, machine, server, workspace};
use tempfile::TempDir;
use uuid::Uuid;
use workspaces_protocol::{
    message::{Change, What},
    record::{Item, Key},
};

const WIDE: Pixels = px(1280.);
const NARROW: Pixels = px(360.);

fn read<T: serde::de::DeserializeOwned>(value: Value) -> T {
    from_value(value).unwrap()
}

fn artefact(title: &str, chat: Option<ChatId>, groups: &[Uuid]) -> Artefact {
    read(json!({
        "id": Uuid::new_v4(),
        "kind": "markdown",
        "title": title,
        "latestVersion": 2,
        "mediaType": "text/markdown",
        "size": 20,
        "collectionId": null,
        "groupIds": groups,
        "isPublic": false,
        "isStarred": false,
        "hasThumbnail": false,
        "chatId": chat,
        "createdByKind": "agent",
        "editedByName": "Claude",
        "updatedAt": "2026-12-28T21:00:00Z",
    }))
}

fn collection(name: &str) -> Collection {
    read(json!({
        "id": Uuid::new_v4(), "name": name, "icon": null, "colour": null, "position": 1, "groupIds": [],
    }))
}

fn page(title: &str, collection: Uuid) -> Page {
    read(json!({
        "id": Uuid::new_v4(),
        "collectionId": collection,
        "parentId": null,
        "title": title,
        "position": 1,
        "isPublic": false,
        "isStarred": false,
        "editedByName": "Release captain",
        "editedAt": "2026-12-28T20:00:00Z",
    }))
}

fn connection(id: Option<Uuid>) -> Connection {
    let groups = Vec::new();
    Connection { id, groups }
}

fn comment(body: &str) -> Comment {
    read(json!({
        "id": Uuid::new_v4(),
        "parentId": null,
        "body": body,
        "resolved": false,
        "authorKind": "person",
        "authorName": "Alex",
        "createdAt": "2026-12-28T21:00:00Z",
    }))
}

fn version(number: u32, author: &str, at: &str) -> Version {
    read(json!({
        "version": number, "authorKind": "agent", "authorName": author, "createdAt": at,
    }))
}

fn sharing(group: Uuid, other: Uuid) -> Sharing {
    let group_of =
        |id: Uuid, name: &str| json!({ "id": id, "name": name, "icon": null, "colour": null });
    let work = json!({ "kind": "group", "id": group });
    read(json!({
        "access": [{ "reader": work, "name": "Work", "level": "edit" }],
        "link": {
            "name": "releasing",
            "url": "https://releasing.example.com",
            "isPublic": false,
            "inside": [],
            "privateArtefacts": [],
        },
        "groups": [group_of(group, "Work"), group_of(other, "Home")],
    }))
}

/// The page "Releasing" of the collection "harbour", opened.
fn with_page(width: Pixels, cx: &mut TestAppContext) -> (World, Page) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing.clone()];
    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];
    world.open(width, cx);
    if width == NARROW {
        world.click("Show sidebar", cx);
    }

    press(&mut world, "artefacts", cx);
    world.click("harbour", cx);
    world.click("Releasing", cx);
    (world, releasing)
}

/// Clicks something that has no label of its own in the window.
fn press(world: &mut World, id: &'static str, cx: &mut TestAppContext) {
    world.act(cx, |window, cx| window.click(id, cx));
}

/// An agent called a tool in the chat, and this is what it answered.
fn answer_tool(world: &mut World, chat: ChatId, text: &str, cx: &mut TestAppContext) {
    let update = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
        "sessionId": "s",
        "update": {
            "sessionUpdate": "tool_call_update",
            "toolCallId": "t1",
            "title": "Artefacts",
            "status": "completed",
            "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
        },
    } });
    let event: Event = AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(&update).unwrap(),
    }
    .into();
    let entry = Entry {
        position: Position(1),
        term: Term::FIRST,
        at: Timestamp(NOW),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    };
    world.receive(FromServer::Entries {
        chat,
        entries: vec![entry],
    });
    world.settle(cx);
}

#[gpui_kit::test]
fn a_page_is_found_read_and_starred(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let star = format!("PUT /stars/page/{}", releasing.id);
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing];
    world.artefacts.text = "A release is one tag.".to_owned();
    world.open(WIDE, cx);
    press(&mut world, "artefacts", cx);
    assert!(!world.sees("Releasing", cx));

    world.click("harbour", cx);
    world.click("Releasing", cx);
    assert!(world.sees("Edited 2 hours ago by Release captain", cx));

    world.click("Star", cx);
    assert!(world.sees("Remove star", cx));
    assert_eq!(world.sent(&star), [Value::Null]);

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("Remove star", cx);
    assert!(world.sees("Remove star", cx), "it is taken back");
}

#[gpui_kit::test]
fn a_small_window_shows_the_list_or_one_page(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing];
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    press(&mut world, "artefacts", cx);
    world.click("harbour", cx);
    world.click("Releasing", cx);
    assert!(!world.sees("harbour", cx));

    world.click("Back to the list", cx);
    assert!(world.sees("harbour", cx));
}

#[gpui_kit::test]
fn a_comment_shows_at_once_and_comes_back_when_it_is_refused(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let line = format!("POST /comments/page/{}", releasing.id);
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing];
    world.artefacts.comments = vec![comment("Say when")];
    world.open(WIDE, cx);
    press(&mut world, "artefacts", cx);
    world.click("harbour", cx);
    world.click("Releasing", cx);
    world.click("Comments", cx);
    assert!(world.sees("Alex, 1 hour ago: Say when", cx));

    world.click("Comment", cx);
    world.type_text("At noon", cx);
    world.press("enter", cx);
    assert_eq!(world.sent(&line), [json!({ "body": "At noon" })]);

    world.artefacts.refuses = Some("Try again later".to_owned());
    world.click("Comment", cx);
    world.type_text("Or later", cx);
    world.press("enter", cx);
    assert!(world.sees("The comment was not sent. Try again later", cx));
    assert!(!world.sees("You: Or later", cx));
}

#[gpui_kit::test]
fn the_artefacts_of_a_chat_open_beside_it(cx: &mut TestAppContext) {
    let (group, theirs) = (GroupId::generate(), Uuid::new_v4());
    let mut summary = workspace("Retry failed webhooks", "/srv/harbour", Status::Idle, 5);
    summary.group = Some(group);
    let chat = summary.chat;
    let mut world = World::new(vec![summary]);
    world.sign_in();
    world.settings.push(group_on_atlas(group));
    let external_id = group.to_string();
    let group_id = Some(theirs);
    let matched = Match {
        external_id,
        group_id,
    };
    world.artefacts.connections = vec![Connection {
        id: Some(Uuid::new_v4()),
        groups: vec![matched],
    }];
    world.artefacts.artefacts = vec![
        artefact("Retry plan", Some(chat), &[theirs]),
        artefact("Prices", None, &[theirs]),
        artefact("Of another group", None, &[]),
    ];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);
    press(&mut world, "Artefacts", cx);
    assert!(world.sees("Made in this chat", cx));
    assert!(world.sees("Prices, Markdown, 1 hour ago", cx));
    assert!(!world.sees("Of another group, Markdown, 1 hour ago", cx));

    world.click("Retry plan, Markdown, 1 hour ago", cx);
    assert!(world.sees("Open in Artefacts", cx));
    world.click("Back to the side panel", cx);
    assert!(world.sees("Made in this chat", cx));
}

#[gpui_kit::test]
fn an_artefact_that_a_tool_made_is_linked_in_the_chat(cx: &mut TestAppContext) {
    let summary = workspace("Retry failed webhooks", "/srv/harbour", Status::Idle, 5);
    let chat = summary.chat;
    let made = artefact("Retry plan", Some(chat), &[]);
    let said = format!(
        "Created markdown \"Retry plan\" (artefact {}, version 1).",
        made.id
    );
    let mut world = World::new(vec![summary]);
    world.sign_in();
    world.artefacts.artefacts = vec![made];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);
    answer_tool(&mut world, chat, &said, cx);

    world.click("Retry plan, Markdown", cx);

    assert!(world.sees("Open in Artefacts", cx));
}

#[gpui_kit::test]
fn an_agent_gets_the_access_that_the_person_allows(cx: &mut TestAppContext) {
    let summary = workspace("Add the new prices", "/srv/ledger", Status::Idle, 5);
    let (chat, request) = (summary.chat, Uuid::new_v4());
    let mut world = World::new(vec![summary]);
    world.sign_in();
    world.artefacts.access_requests = vec![read(json!({
        "id": request,
        "target": { "kind": "page", "id": Uuid::new_v4(), "title": "Invoice list" },
        "reader": { "kind": "group", "id": Uuid::new_v4() },
        "readerName": "Work",
        "level": "edit",
        "reason": "To add the prices",
    }))];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);
    assert!(!world.sees("Let Work edit Invoice list?", cx));
    let said = format!("Asked. A person answers it in Artefacts (request {request}).");
    answer_tool(&mut world, chat, &said, cx);
    assert!(world.sees("Let Work edit Invoice list?", cx));

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("Deny", cx);
    assert!(world.sees("Let Work edit Invoice list?", cx));

    world.artefacts.refuses = None;
    world.click("Let Work edit", cx);
    assert!(!world.sees("Let Work edit Invoice list?", cx));
    let sent = world.sent(&format!("POST /access-requests/{request}/decision"));
    let allowed = json!({ "decision": "allow", "level": "edit" });
    assert_eq!(sent.last(), Some(&allowed));
}

#[gpui_kit::test]
fn something_new_opens_in_the_collection_that_shows(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let screens = artefact("Untitled", None, &[]);
    world.artefacts.artefacts = vec![screens];

    world.click("New page or artefact", cx);
    world.click("Design", cx);
    assert!(world.sees("More for this artefact", cx));
    let new = json!({
        "kind": "design",
        "title": "Untitled",
        "collectionId": releasing.collection_id,
    });
    assert_eq!(world.sent("POST /artefacts"), [new]);

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("New page or artefact", cx);
    world.click("Design", cx);
    assert!(world.sees("More for this artefact", cx), "it is as before");
}

#[gpui_kit::test]
fn a_file_is_uploaded_in_parts_and_opens(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let prices = artefact("prices.pdf", None, &[]);
    world.artefacts.artefacts = vec![prices];
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("prices.pdf");
    let bytes = vec![7; 2 * LONGEST_PART + 1];
    fs::write(&file, &bytes).unwrap();

    world.click("New page or artefact", cx);
    world.click("Upload a file", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file]));
    world.settle(cx);

    let line = format!(
        "POST /artefacts/upload?title=prices.pdf&collectionId={}&mediaType=application%2Fpdf",
        releasing.collection_id
    );
    assert_eq!(world.artefacts.parts, [LONGEST_PART, LONGEST_PART, 1]);
    assert!(world.artefacts.asked.contains(&(line, bytes)));
    assert!(world.sees("More for this artefact", cx));
}

#[gpui_kit::test]
fn a_new_page_asks_for_its_collection_when_none_shows(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let place = json!({ "collectionId": harbour.id, "parentId": null });
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing];
    world.open(WIDE, cx);
    press(&mut world, "artefacts", cx);

    world.click("New page or artefact", cx);
    world.click("Page", cx);
    assert!(world.sees("Collection: harbour", cx));
    world.click("Create", cx);

    assert_eq!(world.sent("POST /pages"), [place]);
    assert!(world.sees("More for this page", cx));
}

#[gpui_kit::test]
fn a_page_is_renamed_and_deleted_unless_it_is_refused(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let path = format!("/pages/{}", releasing.id);

    world.click("More for this page", cx);
    world.click("Rename", cx);
    world.press("ctrl-a", cx);
    world.type_text("Releasing a version", cx);
    world.press("enter", cx);
    let rename = json!({ "title": "Releasing a version" });
    assert_eq!(world.sent(&format!("PATCH {path}")), [rename]);
    assert!(world.sees("Releasing a version", cx));

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("More for this page", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);
    assert_eq!(world.sent(&format!("DELETE {path}")), [Value::Null]);
    assert!(
        world.sees("Releasing a version", cx),
        "it is back in the list"
    );
}

#[gpui_kit::test]
fn the_rename_dialog_is_named_by_its_title(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.click("More for this page", cx);

    world.click("Rename", cx);

    world.act(cx, |window, _| {
        let named = window.find_all_by_label("Rename");
        assert!(named.iter().any(|it| it.role() == Some(Role::Dialog)));
    });
}

#[gpui_kit::test]
fn an_older_version_shows_and_is_restored(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let older = format!("/pages/{}/versions/1", releasing.id);
    world.artefacts.versions = vec![
        version(2, "Release captain", "2026-12-28T20:00:00Z"),
        version(1, "Claude", "2026-12-28T19:00:00Z"),
    ];

    press(&mut world, "versions", cx);
    assert!(!world.sees("Restore this version", cx), "the newest shows");
    world.click("Version 1, 3 hours ago, Claude", cx);
    assert_eq!(world.sent(&format!("GET {older}")), [Value::Null]);

    world.click("Restore this version", cx);
    assert_eq!(world.sent(&format!("POST {older}/restore")), [Value::Null]);
    assert!(!world.sees("Version 1, 3 hours ago, Claude", cx));
}

#[gpui_kit::test]
fn a_page_is_shared_with_a_group_and_made_public(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let page = releasing.id;
    let (work, home) = (Uuid::new_v4(), Uuid::new_v4());
    let known = sharing(work, home);
    world.artefacts.sharing = Some(known.clone());

    world.click("Share", cx);
    assert!(world.sees("Access for Work: Can edit", cx));

    let mut shared = known.clone();
    shared.access.push(artefacts_client::Access {
        reader: Reader::Group(home),
        name: "Home".to_owned(),
        level: Level::View,
    });
    world.artefacts.sharing = Some(shared.clone());
    world.click("Access: Add a group", cx);
    world.click("Home", cx);
    let share = format!("PUT /access/page/{page}/group/{home}");
    assert_eq!(world.sent(&share), [json!({ "level": "view" })]);
    assert!(world.sees("Access for Home: Can view", cx));

    shared.link.is_public = true;
    world.artefacts.sharing = Some(shared);
    world.click("Public link", cx);
    let publish = format!("PUT /addresses/page/{page}");
    assert_eq!(world.sent(&publish), [json!({ "isPublic": true })]);
    assert!(world.sees("Copy the public link", cx));
}

#[gpui_kit::test]
fn a_share_dialog_is_named_by_its_title(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.artefacts.sharing = Some(sharing(Uuid::new_v4(), Uuid::new_v4()));
    world.click("Share", cx);

    let told = world.heard(cx);
    let names: Vec<_> = told
        .values()
        .filter(|node| node["role"] == "Dialog")
        .map(|node| node["label"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(names, ["Share Releasing"]);
}

#[gpui_kit::test]
fn a_question_about_deleting_starts_on_cancel(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.click("More for this page", cx);
    world.click("Delete", cx);

    let is_on_cancel = world.act(cx, |window, _| {
        let cancel = window.find_all_by_label("Cancel");
        cancel.iter().any(|found| found.focused() == Some(true))
    });
    assert!(is_on_cancel);

    world.press("enter", cx);
    let is_open = world.act(cx, |window, cx| window.has_active_dialog(cx));
    assert!(!is_open, "the question is closed");
    let mut asked = world
        .artefacts
        .asked
        .iter()
        .map(|(asked, _)| asked.as_str());
    assert!(!asked.any(|asked| asked.starts_with("DELETE")));
}

#[gpui_kit::test]
fn an_address_that_is_taken_can_be_changed_again(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let mut known = sharing(Uuid::new_v4(), Uuid::new_v4());
    known.link.is_public = true;
    world.artefacts.sharing = Some(known);
    world.click("Share", cx);

    world.artefacts.refuses = Some("This address is taken".to_owned());
    world.click("Change the address", cx);
    world.press("ctrl-a", cx);
    world.type_text("Releasing-now", cx);
    world.press("enter", cx);

    let line = format!("PUT /addresses/page/{}", releasing.id);
    assert_eq!(world.sent(&line), [json!({ "name": "releasing-now" })]);
    assert!(world.sees("This address is taken", cx));
    assert!(world.sees("Address", cx), "it can be written again");
}

#[gpui_kit::test]
fn a_small_window_has_the_history_in_the_menu(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(NARROW, cx);
    world.artefacts.versions = vec![version(1, "Claude", "2026-12-28T19:00:00Z")];
    assert!(!world.sees("Star", cx));

    world.click("More for this page", cx);
    world.act(cx, |window, cx| {
        let entries = window.find_all_by_role(Role::MenuItem);
        let mut entries = entries.into_iter();
        let history = entries.find(|entry| entry.label() == Some("History"));
        let place = history.unwrap().bounds().center();
        window.drag(place, place, cx);
    });

    assert!(world.sees("Version 1, 3 hours ago, Claude", cx));
}

fn group_on_atlas(group: GroupId) -> Setting {
    let value = Group {
        name: "Work".to_owned(),
        icon: "briefcase".to_owned(),
        colour: "blue".to_owned(),
        machines: [MachineId::new("atlas-id")].into(),
        move_when_offline: false,
        folder_policy: GroupPolicy::Isolated,
        throwaway_policy: GroupPolicy::Isolated,
        routes: Default::default(),
        default_route: None,
        tools: Default::default(),
        server_rules: Default::default(),
        readers: Default::default(),
    };
    (SettingId::Group(Some(group)), RawJson::of(&value).unwrap())
}

/// A machine that may not change settings.
fn without_the_right(name: &str, is_this_machine: bool) -> (MachineSummary, Setting) {
    let (summary, (id, value)) = machine(name, is_this_machine, MachineRole::Worker);
    let mut value: Machine = value.read().unwrap();
    value.can_change_settings = false;
    (summary, (id, RawJson::of(&value).unwrap()))
}

fn offline(name: &str) -> (MachineSummary, Setting) {
    let (mut summary, setting) = machine(name, false, MachineRole::Worker);
    summary.is_online = false;
    (summary, setting)
}

/// Has the app that changes settings write down what it was started with.
fn record_settings(world: &mut World) -> (TempDir, PathBuf) {
    let folder = tempfile::tempdir().unwrap();
    let (said, app) = (folder.path().join("said"), folder.path().join("settings"));
    let made = Program::new("mkfifo").arg(&said).status().unwrap();
    assert!(made.success());
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", said.display());
    fs::write(&app, script).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();
    world.settings_program = app;
    (folder, said)
}

fn open_artefacts(world: &mut World, cx: &mut TestAppContext) {
    world.open(WIDE, cx);
    press(world, "artefacts", cx);
}

#[gpui_kit::test]
fn without_a_server_the_person_is_sent_to_add_one(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.add_machine(machine("atlas", true, MachineRole::ControlPlane));
    let (_folder, said) = record_settings(&mut world);
    open_artefacts(&mut world, cx);
    assert!(world.sees("Add Artefacts to Mycelium Runtime", cx));

    world.click("Open Runtime's settings", cx);

    assert_eq!(fs::read_to_string(said).unwrap(), "mcp\n");
}

#[gpui_kit::test]
fn a_server_is_added_on_a_machine_that_can_change_settings(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.add_machine(without_the_right("willow", true));
    world.add_machine(machine("orion", false, MachineRole::ControlPlane));
    open_artefacts(&mut world, cx);

    assert!(world.sees("Add Artefacts to Mycelium Runtime", cx));
    assert!(world.sees("You can do that on orion, which can change settings.", cx));
    assert!(!world.sees("Open Runtime's settings", cx));
}

#[gpui_kit::test]
fn a_server_is_added_later_when_no_such_machine_is_online(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.add_machine(without_the_right("willow", true));
    world.add_machine(offline("orion"));
    open_artefacts(&mut world, cx);

    assert!(world.sees("You can do that on a machine that can change settings.", cx));
}

#[gpui_kit::test]
fn a_machine_without_the_right_offers_the_browser(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.add_machine(without_the_right("willow", true));
    world.add_machine(machine("orion", false, MachineRole::ControlPlane));
    world.artefacts.servers = vec![server(PersonState::SignedIn)];
    open_artefacts(&mut world, cx);
    assert!(world.sees("Artefacts opens on orion", cx));
    assert!(world.sees(
        "Only machines that can change settings use your sign-in.",
        cx
    ));

    world.click("Open in the browser", cx);

    let opened = cx.opened_url();
    assert_eq!(opened.as_deref(), Some("https://artefacts.example.com"));
    assert!(world.artefacts.opened.is_empty());
}

#[gpui_kit::test]
fn a_machine_without_the_right_says_when_none_can_be_reached(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.add_machine(without_the_right("willow", true));
    world.add_machine(offline("orion"));
    world.artefacts.servers = vec![server(PersonState::SignedIn)];
    open_artefacts(&mut world, cx);

    assert!(world.sees("Artefacts can't open here", cx));
    assert!(world.sees("Open in the browser", cx));
}

#[gpui_kit::test]
fn taking_the_right_away_closes_the_channel(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.settings.clear();
    world.settings.push(without_the_right("atlas", true).1);

    world.receive(FromServer::NetworkChanged);
    world.settle(cx);

    assert!(world.sees("Artefacts can't open here", cx));
    let opened: Vec<_> = world.artefacts.opened.iter().map(|(id, _)| *id).collect();
    assert_eq!(world.artefacts.closed, opened);
}

#[gpui_kit::test]
fn a_sign_in_that_expired_is_made_again_in_the_settings(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    let expired = server(PersonState::Expired);
    let id = expired.server;
    world.artefacts.servers = vec![expired];
    let (_folder, said) = record_settings(&mut world);
    open_artefacts(&mut world, cx);
    assert!(world.sees("Sign in to Artefacts", cx));
    assert!(world.sees("Artefacts was disconnected.", cx));

    world.click("Open Runtime's settings", cx);

    assert_eq!(fs::read_to_string(said).unwrap(), format!("mcp\n{id}\n"));
}

#[gpui_kit::test]
fn a_person_with_an_old_sign_in_is_asked_to_sign_in_once_more(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.servers = vec![server(PersonState::NotSignedIn)];
    let key = Key::Artefacts(MachineId::new("atlas-id"));
    world.records = vec![(None, key, Item::HadArtefactsSignIn)];
    open_artefacts(&mut world, cx);

    assert!(world.sees("Sign in to Artefacts once more", cx));
    let why = "Mycelium Runtime now keeps one sign-in for all your machines.";
    assert!(world.sees(why, cx));
    assert!(world.sees("Open Runtime's settings", cx));
}

#[gpui_kit::test]
fn a_person_who_never_signed_in_is_asked_to(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.servers = vec![server(PersonState::NotSignedIn)];
    open_artefacts(&mut world, cx);

    assert!(world.sees("Sign in to Artefacts", cx));
    assert!(world.sees("Open Runtime's settings", cx));
    assert!(!world.sees("Artefacts was disconnected.", cx));
}

#[gpui_kit::test]
fn the_mark_of_an_old_sign_in_goes_once_the_person_signed_in(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    let machine = MachineId::new("atlas-id");
    let key = Key::Artefacts(machine.clone());
    world.records = vec![(None, key, Item::HadArtefactsSignIn)];
    open_artefacts(&mut world, cx);

    let what = What::ForgetArtefactsSignIn { machine };
    assert!(world.changes().contains(&Change { group: None, what }));
}

#[gpui_kit::test]
fn a_closed_channel_is_opened_again_and_everything_is_read_again(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    let channel = world.artefacts.opened[0].0;
    let reason = None;

    world.receive(FromServer::App(app::Event::ChannelClosed {
        channel,
        reason,
    }));
    world.settle(cx);
    assert!(!world.sees("Releasing", cx));

    world.artefacts.pages[0].title = "Releasing a version".to_owned();
    cx.executor().advance_clock(Duration::from_secs(1));
    world.settle(cx);

    assert_eq!(world.artefacts.opened.len(), 2);
    assert!(world.sees("Releasing a version", cx));
}

#[gpui_kit::test]
fn a_person_who_is_signed_out_while_reading_is_told(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    let channel = world.artefacts.opened[0].0;
    for server in &mut world.artefacts.servers {
        server.person.as_mut().unwrap().state = PersonState::Expired;
    }

    let reason = None;
    world.receive(FromServer::App(app::Event::ChannelClosed {
        channel,
        reason,
    }));
    world.settle(cx);

    assert!(world.sees("Artefacts was disconnected.", cx));
}

#[gpui_kit::test]
fn a_change_that_artefacts_tells_of_is_read(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.artefacts.pages[0].title = "Releasing a version".to_owned();

    world.change_artefacts(cx);

    assert!(world.sees("Releasing a version", cx));
}

#[gpui_kit::test]
fn of_several_servers_the_first_by_name_is_named(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    let (orion, willow) = (server(PersonState::Expired), server(PersonState::Expired));
    world.name_server(orion.server, "Orion");
    world.name_server(willow.server, "Willow");
    let id = orion.server;
    world.artefacts.servers = vec![willow, orion];
    let (_folder, said) = record_settings(&mut world);
    open_artefacts(&mut world, cx);
    assert!(world.sees("Sign in to Orion", cx));

    world.click("Open Runtime's settings", cx);

    assert_eq!(fs::read_to_string(said).unwrap(), format!("mcp\n{id}\n"));
}

#[gpui_kit::test]
fn of_several_servers_one_that_is_signed_in_is_used(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    let orion = server(PersonState::NotSignedIn);
    let willow = server(PersonState::SignedIn);
    world.name_server(orion.server, "Orion");
    world.name_server(willow.server, "Willow");
    let id = willow.server;
    world.artefacts.servers = vec![orion, willow];
    open_artefacts(&mut world, cx);

    let used: Vec<_> = world.artefacts.opened.iter().map(|(_, id)| *id).collect();
    assert_eq!(used, [id]);
}

#[gpui_kit::test]
fn nothing_of_one_person_shows_after_another_one_signed_in(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    let (work, home) = (Uuid::new_v4(), Uuid::new_v4());
    world.artefacts.sharing = Some(sharing(work, home));
    world.click("Share", cx);
    assert!(world.sees("Access for Work: Can edit", cx));
    let channel = world.artefacts.opened[0].0;
    world.artefacts.pages = vec![page("Prices", world.artefacts.collections[0].id)];

    world.receive(FromServer::App(app::Event::ChannelClosed {
        channel,
        reason: None,
    }));
    world.settle(cx);
    assert!(!world.sees("Access for Work: Can edit", cx));
    assert!(!world.sees("Releasing", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    world.settle(cx);
    assert!(world.sees("Prices", cx));
    assert!(!world.sees("Releasing", cx));
}

#[gpui_kit::test]
fn a_reading_that_failed_is_tried_again(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.sign_in();
    let harbour = collection("harbour");
    world.artefacts.collections = vec![harbour];
    world.artefacts.is_out_of_order = true;
    open_artefacts(&mut world, cx);
    assert!(world.sees("Artefacts is out of order", cx));

    world.artefacts.is_out_of_order = false;
    cx.executor().advance_clock(Duration::from_secs(1));
    world.settle(cx);

    assert!(world.sees("harbour", cx));
}

#[gpui_kit::test]
fn a_channel_that_keeps_closing_is_opened_less_and_less_often(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    for wait in [1, 2, 4] {
        let opened = world.artefacts.opened.len();
        let channel = world.artefacts.opened[opened - 1].0;
        let reason = None;
        world.receive(FromServer::App(app::Event::ChannelClosed {
            channel,
            reason,
        }));
        world.settle(cx);

        cx.executor()
            .advance_clock(Duration::from_millis(wait * 1000 - 1));
        world.settle(cx);
        assert_eq!(world.artefacts.opened.len(), opened);

        cx.executor().advance_clock(Duration::from_millis(1));
        world.settle(cx);
        assert_eq!(world.artefacts.opened.len(), opened + 1);
    }
}

/// The channel closes, and is open and read again after its wait.
fn interrupt(world: &mut World, cx: &mut TestAppContext) {
    let channel = world.artefacts.opened.last().unwrap().0;
    let reason = None;
    world.receive(FromServer::App(app::Event::ChannelClosed {
        channel,
        reason,
    }));
    world.settle(cx);
    cx.executor().advance_clock(Duration::from_secs(2));
    world.settle(cx);
}

/// A closed dialog is drawn until its animation is over.
fn wait_for_dialogs_to_go(world: &mut World, cx: &mut TestAppContext) {
    world.act(cx, |_, _| ());
    cx.executor().advance_clock(Duration::from_secs(1));
    world.act(cx, |_, _| ());
}

/// Types a comment, and sends what is in the field after an interruption.
fn comments_sent_after(
    connections: Option<Vec<Connection>>,
    cx: &mut TestAppContext,
) -> Vec<Value> {
    let (mut world, releasing) = with_page(WIDE, cx);
    world.click("Comments", cx);
    world.click("Comment", cx);
    world.type_text("At noon", cx);
    if let Some(connections) = connections {
        world.artefacts.connections = connections;
    }

    interrupt(&mut world, cx);
    world.click("Comment", cx);
    world.press("enter", cx);
    world.sent(&format!("POST /comments/page/{}", releasing.id))
}

#[gpui_kit::test]
fn a_comment_that_is_being_typed_stays_over_an_interruption(cx: &mut TestAppContext) {
    let sent = comments_sent_after(None, cx);
    assert_eq!(sent, [json!({ "body": "At noon" })]);
}

#[gpui_kit::test]
fn a_comment_that_is_being_typed_goes_when_another_person_signs_in(cx: &mut TestAppContext) {
    let another = vec![connection(Some(Uuid::new_v4()))];
    assert!(comments_sent_after(Some(another), cx).is_empty());
}

#[gpui_kit::test]
fn a_comment_that_is_being_typed_goes_if_nobody_can_say_whose_it_is(cx: &mut TestAppContext) {
    let unnamed = vec![connection(None)];
    assert!(comments_sent_after(Some(unnamed), cx).is_empty());
}

#[gpui_kit::test]
fn a_new_title_stays_over_an_interruption_and_goes_for_another_person(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let rename = format!("PATCH /pages/{}", releasing.id);
    world.click("More for this page", cx);
    world.click("Rename", cx);
    world.press("ctrl-a", cx);
    world.type_text("Releasing a version", cx);
    interrupt(&mut world, cx);
    world.press("enter", cx);
    let title = json!({ "title": "Releasing a version" });
    assert_eq!(world.sent(&rename), [title]);

    wait_for_dialogs_to_go(&mut world, cx);
    assert!(!world.sees("Title", cx));
    world.click("More for this page", cx);
    world.click("Rename", cx);
    assert!(world.sees("Title", cx));
    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];
    interrupt(&mut world, cx);
    wait_for_dialogs_to_go(&mut world, cx);
    assert!(!world.sees("Title", cx));
}

#[gpui_kit::test]
fn a_search_stays_over_an_interruption_and_goes_for_another_person(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    let found = "Retry plan, Markdown, 1 hour ago";
    world.artefacts.artefacts = vec![artefact("Retry plan", None, &[])];
    world.change_artefacts(cx);
    world.click("Search artefacts and pages", cx);
    world.type_text("plan", cx);
    assert!(world.sees(found, cx));
    world.press("ctrl-a", cx);
    world.type_text("Prices", cx);
    assert!(!world.sees(found, cx));

    interrupt(&mut world, cx);
    assert!(!world.sees(found, cx));

    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];
    interrupt(&mut world, cx);
    assert!(world.sees(found, cx));
}

#[gpui_kit::test]
fn what_failed_is_tried_again_only_for_the_same_person(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let delete = format!("DELETE /pages/{}", releasing.id);
    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("More for this page", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);

    interrupt(&mut world, cx);
    world.click("Try again", cx);
    assert_eq!(world.sent(&delete).len(), 2);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(world.sees("Try again", cx));

    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];
    interrupt(&mut world, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!world.sees("Try again", cx));
    assert_eq!(world.sent(&delete).len(), 2);
}

#[gpui_kit::test]
fn what_failed_cannot_be_tried_again_once_nobody_is_signed_in(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("More for this page", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(world.sees("Try again", cx));

    for server in &mut world.artefacts.servers {
        server.person.as_mut().unwrap().state = PersonState::NotSignedIn;
    }

    interrupt(&mut world, cx);
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(!world.sees("Try again", cx));
}

#[gpui_kit::test]
fn nothing_is_sent_before_a_reading_has_shown_who_is_signed_in(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let rename = format!("PATCH /pages/{}", releasing.id);
    world.click("More for this page", cx);
    world.click("Rename", cx);
    world.press("ctrl-a", cx);
    world.type_text("Releasing a version", cx);
    world.artefacts.is_out_of_order = true;
    interrupt(&mut world, cx);

    world.press("enter", cx);
    assert!(world.sent(&rename).is_empty());
}

/// Makes a page, and the channel closes together with the answer.
fn make_page_and_close(cx: &mut TestAppContext) -> World {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let mut world = World::new(Vec::new());
    world.sign_in();
    world.artefacts.collections = vec![harbour];
    world.artefacts.pages = vec![releasing];
    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];
    world.artefacts.closes_after_change = true;
    open_artefacts(&mut world, cx);
    world.click("New page or artefact", cx);
    world.click("Page", cx);
    world.click("Create", cx);
    assert_eq!(world.sent("POST /pages").len(), 1);
    world
}

#[gpui_kit::test]
fn a_new_page_opens_after_an_interruption(cx: &mut TestAppContext) {
    let mut world = make_page_and_close(cx);
    assert!(!world.sees("More for this page", cx));

    cx.executor().advance_clock(Duration::from_secs(2));
    world.settle(cx);

    assert!(world.sees("More for this page", cx));
}

#[gpui_kit::test]
fn a_new_page_does_not_open_for_another_person(cx: &mut TestAppContext) {
    let mut world = make_page_and_close(cx);
    world.artefacts.connections = vec![connection(Some(Uuid::new_v4()))];

    cx.executor().advance_clock(Duration::from_secs(2));
    world.settle(cx);

    assert!(!world.sees("More for this page", cx));
    world.click("harbour", cx);
    assert!(world.sees("Releasing", cx));
    assert!(!world.sees("More for this page", cx));
}

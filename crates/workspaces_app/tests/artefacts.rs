#![allow(clippy::unwrap_used)]

mod support;

use artefacts_client::{
    Artefact, Collection, Comment, Kind, Level, Page, Place, Reader, Sharing, Target, Version,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use gpui_kit::{
    Pixels, Role, TestAppContext, px,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_protocol::{
    command::FromServer,
    id::{ChatId, GroupId, Position, Term, Timestamp},
    log::{AcpMessage, AcpSide, Entry, Event, Status},
    raw::RawJson,
};
use serde_json::{Value, from_value, json};
use support::{NOW, World, workspace};
use uuid::Uuid;
use workspaces_protocol::artefacts::{Connected, Request, UPLOAD_PART};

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
    world.artefacts.connected = Some(connected(vec![harbour]));
    world.artefacts.pages = vec![releasing.clone()];
    world.open(width, cx);
    press(&mut world, "artefacts", cx);
    world.click("harbour", cx);
    world.click("Releasing", cx);
    (world, releasing)
}

fn connected(collections: Vec<Collection>) -> Connected {
    Connected {
        address: "artefacts.example.com".parse().unwrap(),
        collections,
        access_requests: Vec::new(),
        groups: Vec::new(),
    }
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
fn artefacts_ask_for_an_address_that_can_be_used(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world.open(WIDE, cx);
    press(&mut world, "artefacts", cx);
    assert!(world.sees("Connect Artefacts", cx));

    world.click("Connect", cx);
    assert!(world.sees("Enter an address such as artefacts.example.com", cx));

    world.click("Address", cx);
    world.type_text("http://artefacts.example.com", cx);
    world.click("Connect", cx);
    assert!(world.sees("The address must start with https://", cx));
    let is_connect = |request: &Request| matches!(request, Request::Connect { .. });
    assert!(!world.artefacts.asked.iter().any(is_connect));
}

#[gpui_kit::test]
fn a_page_is_found_read_and_starred(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let target = Target::Page(releasing.id);
    let mut world = World::new(Vec::new());
    world.artefacts.connected = Some(connected(vec![harbour]));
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
    let star = Request::Star {
        target,
        is_starred: true,
    };
    assert!(world.artefacts.asked.contains(&star));

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("Remove star", cx);
    assert!(world.sees("Remove star", cx), "it is taken back");
}

#[gpui_kit::test]
fn a_small_window_shows_the_list_or_one_page(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let mut world = World::new(Vec::new());
    world.artefacts.connected = Some(connected(vec![harbour]));
    world.artefacts.pages = vec![releasing];
    world.open(NARROW, cx);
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
    let target = Target::Page(releasing.id);
    let mut world = World::new(Vec::new());
    world.artefacts.connected = Some(connected(vec![harbour]));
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
    let sent = Request::Comment {
        target,
        body: "At noon".to_owned(),
    };
    assert!(world.artefacts.asked.contains(&sent));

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
    world.artefacts.connected = Some(Connected {
        groups: vec![(group, theirs)],
        ..connected(Vec::new())
    });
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
    world.artefacts.connected = Some(connected(Vec::new()));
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
    let mut state = connected(Vec::new());
    state.access_requests = vec![read(json!({
        "id": request,
        "target": { "kind": "page", "id": Uuid::new_v4(), "title": "Invoice list" },
        "reader": { "kind": "group", "id": Uuid::new_v4() },
        "readerName": "Work",
        "level": "edit",
        "reason": "To add the prices",
    }))];
    world.artefacts.connected = Some(state);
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
    let allowed = Some(Level::Edit);
    assert_eq!(
        world.artefacts.asked.last(),
        Some(&Request::Decide { request, allowed })
    );
}

#[gpui_kit::test]
fn something_new_opens_in_the_collection_that_shows(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let screens = artefact("Untitled", None, &[]);
    world.artefacts.artefacts = vec![screens];

    world.click("New page or artefact", cx);
    world.click("Design", cx);
    assert!(world.sees("More for this artefact", cx));
    let new = Request::NewArtefact {
        kind: Kind::Design,
        title: "Untitled".to_owned(),
        collection: Some(releasing.collection_id),
    };
    assert!(world.artefacts.asked.contains(&new));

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
    std::fs::write(&file, vec![7; UPLOAD_PART + 1]).unwrap();

    world.click("New page or artefact", cx);
    world.click("Upload a file", cx);
    cx.simulate_path_prompt_response(|_| Some(vec![file]));
    world.settle(cx);

    let mut parts = Vec::new();
    let mut uploads = Vec::new();
    for request in &world.artefacts.asked {
        match request {
            Request::UploadPart { bytes, .. } => parts.push(STANDARD.decode(bytes).unwrap().len()),
            Request::Upload {
                name, collection, ..
            } => uploads.push((name.as_str(), *collection)),
            _ => {}
        }
    }

    assert_eq!(parts, [UPLOAD_PART, 1]);
    assert_eq!(uploads, [("prices.pdf", Some(releasing.collection_id))]);
    assert!(world.sees("More for this artefact", cx));
}

#[gpui_kit::test]
fn a_new_page_asks_for_its_collection_when_none_shows(cx: &mut TestAppContext) {
    let harbour = collection("harbour");
    let releasing = page("Releasing", harbour.id);
    let place = Place {
        collection_id: harbour.id,
        parent_id: None,
    };
    let mut world = World::new(Vec::new());
    world.artefacts.connected = Some(connected(vec![harbour]));
    world.artefacts.pages = vec![releasing];
    world.open(WIDE, cx);
    press(&mut world, "artefacts", cx);

    world.click("New page or artefact", cx);
    world.click("Page", cx);
    assert!(world.sees("Collection: harbour", cx));
    world.click("Create", cx);

    assert!(world.artefacts.asked.contains(&Request::NewPage(place)));
    assert!(world.sees("More for this page", cx));
}

#[gpui_kit::test]
fn a_page_is_renamed_and_deleted_unless_it_is_refused(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let target = Target::Page(releasing.id);

    world.click("More for this page", cx);
    world.click("Rename", cx);
    world.press("ctrl-a", cx);
    world.type_text("Releasing a version", cx);
    world.press("enter", cx);
    let rename = Request::Rename {
        target,
        title: "Releasing a version".to_owned(),
    };
    assert!(world.artefacts.asked.contains(&rename));
    assert!(world.sees("Releasing a version", cx));

    world.artefacts.refuses = Some("Artefacts cannot be reached".to_owned());
    world.click("More for this page", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);
    assert!(world.artefacts.asked.contains(&Request::Delete(target)));
    assert!(
        world.sees("Releasing a version", cx),
        "it is back in the list"
    );
}

#[gpui_kit::test]
fn the_content_of_the_rename_dialog_is_a_group_named_after_it(cx: &mut TestAppContext) {
    let (mut world, _) = with_page(WIDE, cx);
    world.click("More for this page", cx);

    world.click("Rename", cx);

    world.act(cx, |window, _| {
        let named = window.find_all_by_label("Rename");
        assert!(named.iter().any(|it| it.role() == Some(Role::Group)));
    });
}

#[gpui_kit::test]
fn an_older_version_shows_and_is_restored(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let target = Target::Page(releasing.id);
    world.artefacts.versions = vec![
        version(2, "Release captain", "2026-12-28T20:00:00Z"),
        version(1, "Claude", "2026-12-28T19:00:00Z"),
    ];

    press(&mut world, "versions", cx);
    assert!(!world.sees("Restore this version", cx), "the newest shows");
    world.click("Version 1, 3 hours ago, Claude", cx);
    let older = artefacts_client::Content::PageVersion {
        page: releasing.id,
        version: 1,
    };
    assert!(world.artefacts.asked.contains(&Request::Show(older)));

    world.click("Restore this version", cx);
    let restore = Request::Restore { target, version: 1 };
    assert!(world.artefacts.asked.contains(&restore));
    assert!(!world.sees("Version 1, 3 hours ago, Claude", cx));
}

#[gpui_kit::test]
fn a_page_is_shared_with_a_group_and_made_public(cx: &mut TestAppContext) {
    let (mut world, releasing) = with_page(WIDE, cx);
    let target = Target::Page(releasing.id);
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
    let share = Request::Share {
        target,
        reader: Reader::Group(home),
        level: Some(Level::View),
    };
    assert!(world.artefacts.asked.contains(&share));
    assert!(world.sees("Access for Home: Can view", cx));

    shared.link.is_public = true;
    world.artefacts.sharing = Some(shared);
    world.click("Public link", cx);
    let is_public = true;
    let publish = Request::Publish { target, is_public };
    assert!(world.artefacts.asked.contains(&publish));
    assert!(world.sees("Copy the public link", cx));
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

    let name = Request::NameLink {
        target: Target::Page(releasing.id),
        name: "releasing-now".to_owned(),
    };
    assert!(world.artefacts.asked.contains(&name));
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

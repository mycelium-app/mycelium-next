#![allow(clippy::unwrap_used)]

mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::{collections::BTreeMap, fs, os::unix::fs::symlink};

use runtime_client::app::{FromMycelium, testing::group};
use runtime_protocol::{mycelium::Reading, settings::Role};
use serde_json::{Value, json};
use support::Folder;
use workspaces_protocol::{
    import::{Answer, Choice, Found, Outcome},
    message::{AssistantLook, Reply, Request, What},
    record::{Item, Key, Project, Secret},
};
use world::{Window, World};

const PLANNER: &str = "11111111-1111-4111-8111-111111111111";
const MORNING: &str = "22222222-2222-4222-8222-222222222222";
const HARBOUR: &str = "33333333-3333-4333-8333-333333333333";
const GARDEN: &str = "44444444-4444-4444-8444-444444444444";

fn assistant(group: Option<String>, files: &[&str]) -> Value {
    let files = files.iter().map(|path| json!({ "path": path }));
    json!({
        "id": PLANNER, "name": "Planner", "description": null, "group_id": group,
        "icon": "home", "colour": "amber", "picture": null, "archived_at": null,
        "keeps_todos": false, "instructions": "Plan the week.", "secrets": ["SITE_TOKEN"],
        "files": files.collect::<Vec<_>>(), "actions": [],
    })
}

fn schedule() -> Value {
    json!({
        "id": MORNING, "prompt": "Plan the day", "cron": "0 9 * * *", "time_zone": "UTC",
        "assistant_id": PLANNER, "action_id": null, "model": null,
    })
}

fn project(group: Option<String>, checkouts: &[(&str, &str)]) -> Value {
    let checkouts = checkouts
        .iter()
        .map(|(machine, path)| json!({ "machine_id": machine, "path": path }));
    json!({
        "id": HARBOUR, "name": "Harbour", "group_id": group, "archived_at": null,
        "checkouts": checkouts.collect::<Vec<_>>(),
    })
}

/// `machines` are here under the same names.
fn setup(machines: &[&str], assistants: Vec<Value>, projects: Vec<Value>) -> Value {
    let machines = machines
        .iter()
        .map(|name| json!({ "id": name, "name": name, "runtime_machine": name }));
    json!({
        "machines": machines.collect::<Vec<_>>(), "assistants": assistants,
        "schedules": [schedule()], "projects": projects,
    })
}

/// A file that is not among `files` cannot be read.
fn sign_in(world: &World, setup: &Value, files: BTreeMap<String, Vec<u8>>) {
    let setup = setup.to_string().into_bytes();
    world
        .runtime
        .answer_mycelium_with(move |reading| match reading {
            Reading::AssistantFile { path, .. } => {
                let file = files.get(path).cloned();
                file.map_or(FromMycelium::SignedOut, FromMycelium::Gave)
            }
            _ => FromMycelium::Gave(setup.clone()),
        });
}

fn planner() -> Choice {
    Choice {
        assistants: [PLANNER.parse().unwrap()].into(),
        ..Choice::default()
    }
}

fn harbour() -> Choice {
    Choice {
        projects: [HARBOUR.parse().unwrap()].into(),
        ..Choice::default()
    }
}

async fn find(window: &mut Window) -> Found {
    match window.ask(Request::FindToImport).await.unwrap() {
        Reply::Import(Answer::Found(found)) => found,
        other => panic!("not found: {other:?}"),
    }
}

async fn import(window: &mut Window, choice: Choice) -> Outcome {
    match window.ask(Request::Import(choice)).await.unwrap() {
        Reply::Import(Answer::Imported(outcome)) => outcome,
        other => panic!("not imported: {other:?}"),
    }
}

/// A window that hears of every record.
async fn follower(world: &World) -> Window {
    let mut window = world.window().await;
    window.ask(Request::Follow).await.unwrap();
    window
}

#[tokio::test(start_paused = true)]
async fn a_person_signs_in_to_a_mycelium_that_is_new_enough_first() {
    let world = World::new();
    let mut window = world.window().await;
    let reply = window.ask(Request::FindToImport).await.unwrap();
    assert_eq!(reply, Reply::Import(Answer::SignedOut));

    world.runtime.answer_mycelium_with(|_| FromMycelium::TooOld);
    let reply = window.ask(Request::Import(planner())).await.unwrap();
    assert_eq!(reply, Reply::Import(Answer::MyceliumIsTooOld));
}

#[tokio::test(start_paused = true)]
async fn an_assistant_comes_with_its_records_and_files_and_no_agent_runs() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = PLANNER.parse().unwrap();
    world.runtime.set_folder(chat, &world.atlas, folder.path());
    let long = vec![7; 2_500];
    let files = BTreeMap::from([
        ("notes/2026/week.md".to_owned(), b"Monday".to_vec()),
        ("picture.png".to_owned(), long.clone()),
    ]);
    let known = assistant(
        Some(GARDEN.to_owned()),
        &["notes/2026/week.md", "picture.png"],
    );
    sign_in(&world, &setup(&[], vec![known], vec![]), files);
    let mut window = follower(&world).await;

    let found = find(&mut window).await;
    assert_eq!(
        (found.assistants[0].files, found.assistants[0].schedules),
        (2, 1)
    );
    assert!(!found.assistants[0].is_here);

    let outcome = import(&mut window, planner()).await;
    assert_eq!(outcome.imported, 1);
    assert_eq!(
        outcome.notes[0].notes,
        ["1 schedule is paused", "Type in 1 secret again"]
    );
    let week = fs::read(folder.path().join("notes/2026/week.md")).unwrap();
    assert_eq!(week, b"Monday");
    assert_eq!(fs::read(folder.path().join("picture.png")).unwrap(), long);
    assert_eq!(world.prompts(), [], "no agent runs");

    let id = PLANNER.parse().unwrap();
    let key = Key::Secret(id, "SITE_TOKEN".to_owned());
    let is_wanted = |item: &Item| matches!(item, Item::Secret(Secret::Wanted { .. }));
    let mut later = follower(&world).await;
    later.item(&key, is_wanted).await;
    let key = Key::Schedule(id, MORNING.parse().unwrap());
    let is_paused = |item: &Item| matches!(item, Item::Schedule(it) if it.is_paused);
    let mut later = follower(&world).await;
    later.item(&key, is_paused).await;
    assert!(find(&mut window).await.assistants[0].is_here);
}

#[tokio::test(start_paused = true)]
async fn an_assistant_that_is_here_stays_as_it_is_and_gets_only_missing_files() {
    let world = World::new();
    let folder = Folder::empty();
    let chat = PLANNER.parse().unwrap();
    world.runtime.set_folder(chat, &world.atlas, folder.path());
    fs::write(folder.path().join("mine.md"), "Mine").unwrap();
    let files = ["mine.md", "new.md"].map(|path| (path.to_owned(), b"Theirs".to_vec()));
    let known = assistant(Some(GARDEN.to_owned()), &["mine.md", "new.md"]);
    let setup = setup(&[], vec![known], vec![]);
    sign_in(&world, &setup, files.into());
    let mut window = follower(&world).await;
    let look = AssistantLook {
        name: "My planner".to_owned(),
        icon: "star".to_owned(),
        colour: "red".to_owned(),
        route: None,
        machine: None,
    };
    let assistant = PLANNER.parse().unwrap();
    let save = What::SaveAssistant { assistant, look };
    window.change(save).await.unwrap();
    window.item(&Key::Assistant(assistant), |_| true).await;

    let outcome = import(&mut window, planner()).await;

    assert_eq!(
        outcome.notes[0].notes,
        ["It was here already, and stays as it is"]
    );
    let read = |name| fs::read_to_string(folder.path().join(name)).unwrap();
    assert_eq!(
        (read("mine.md"), read("new.md")),
        ("Mine".into(), "Theirs".into())
    );
    let mut later = follower(&world).await;
    let is_mine = |item: &Item| matches!(item, Item::Assistant(it) if it.name == "My planner");
    later.item(&Key::Assistant(assistant), is_mine).await;
}

#[tokio::test(start_paused = true)]
async fn a_file_is_never_written_through_a_link() {
    let world = World::new();
    let (folder, outside) = (Folder::empty(), Folder::empty());
    let chat = PLANNER.parse().unwrap();
    world.runtime.set_folder(chat, &world.atlas, folder.path());
    symlink(outside.path(), folder.path().join("notes")).unwrap();
    let files = [("notes/week.md".to_owned(), b"Monday".to_vec())];
    let known = assistant(None, &["notes/week.md", "gone.md"]);
    let known = setup(&[], vec![known], vec![]);
    world.runtime.set_group(None, group("", [&world.atlas]));
    sign_in(&world, &known, files.into());
    let mut window = world.window().await;

    let outcome = import(&mut window, planner()).await;

    assert_eq!(outcome.imported, 1);
    let notes = &outcome.notes[0].notes;
    let left_out = "Left out 2 files, the first is notes/week.md: ";
    assert!(notes.last().unwrap().starts_with(left_out), "{notes:?}");
    assert!(!outside.path().join("week.md").exists());
}

#[tokio::test(start_paused = true)]
async fn a_project_comes_with_the_folders_that_can_be_opened() {
    let world = World::new();
    let orion = world.runtime.add_machine("orion", Role::Worker);
    world.runtime.set_in_network(&orion, false);
    let folder = Folder::empty();
    let here = folder.path().to_str().unwrap();
    let group = world.group.unwrap().to_string();
    let known = project(
        Some(group),
        &[(world.atlas.as_str(), here), (orion.as_str(), "/work")],
    );
    let known = setup(&[world.atlas.as_str(), orion.as_str()], vec![], vec![known]);
    sign_in(&world, &known, BTreeMap::new());
    let mut window = follower(&world).await;
    assert_eq!(find(&mut window).await.projects[0].machines.len(), 2);

    let outcome = import(&mut window, harbour()).await;

    assert_eq!(outcome.imported, 1);
    let name = orion.as_str();
    assert_eq!(
        outcome.notes[0].notes,
        [format!("Left out the folder on {name}, which is offline")]
    );
    let key = Key::Project(HARBOUR.parse().unwrap());
    let expected = Project {
        name: "Harbour".to_owned(),
        folders: [(world.atlas.clone(), here.to_owned())].into(),
    };
    let item = window.item(&key, |_| true).await;
    assert_eq!(item, Item::Project(expected));
}

#[tokio::test(start_paused = true)]
async fn a_project_without_any_folder_here_is_not_imported() {
    let world = World::new();
    let atlas = world.atlas.as_str();
    let known = project(None, &[(atlas, "/nowhere/at/all")]);
    sign_in(
        &world,
        &setup(&[atlas], vec![], vec![known]),
        BTreeMap::new(),
    );
    let mut window = follower(&world).await;

    let outcome = import(&mut window, harbour()).await;

    assert_eq!(outcome.imported, 0);
    let expected = format!(
        "Not imported: Left out the folder on {atlas}, where /nowhere/at/all cannot be opened"
    );
    assert_eq!(outcome.notes[0].notes, [expected]);
}

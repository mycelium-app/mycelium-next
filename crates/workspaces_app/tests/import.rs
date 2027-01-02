#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeMap;

use gpui_kit::{Pixels, TestAppContext, px, test::TestQueryExt};
use runtime_protocol::{
    account::SignInPage,
    command::Command,
    import::{Request as RuntimeRequest, SignIn},
    mcp::Secret,
    settings::Role,
};
use support::{World, machine};
use workspaces_protocol::{
    import::{Answer, Choice, Found, FoundAssistant, FoundProject, Noted, Of, Outcome},
    message::Request,
    record::{AssistantId, Item, Key, Project, ProjectId},
};

const WIDE: Pixels = px(1280.);
const NARROW: Pixels = px(360.);
const CLOCK: std::time::Duration = std::time::Duration::from_secs(2);

fn signed_in() -> SignIn {
    SignIn::SignedIn {
        address: "https://mycelium.example.com".to_owned(),
    }
}

fn assistant(name: &str, is_here: bool) -> FoundAssistant {
    FoundAssistant {
        id: AssistantId::generate(),
        name: name.to_owned(),
        icon: "star".to_owned(),
        colour: "yellow".to_owned(),
        files: 14,
        schedules: 2,
        is_here,
    }
}

fn project(name: &str, machines: &[&str]) -> FoundProject {
    FoundProject {
        id: ProjectId::generate(),
        name: name.to_owned(),
        group: None,
        machines: machines.iter().map(|name| (*name).to_owned()).collect(),
        is_here: false,
    }
}

fn found() -> Found {
    Found {
        assistants: vec![
            assistant("Release captain", false),
            assistant("Archivist", true),
        ],
        projects: vec![
            project("harbour", &["atlas", "orion"]),
            project("tidepool", &[]),
        ],
    }
}

fn world(answers: impl IntoIterator<Item = Answer>) -> World {
    let mut world = World::new(Vec::new());
    world.add_machine(machine("atlas", true, Role::ControlPlane));
    world.sign_ins = [signed_in()].into();
    world.imports = answers.into_iter().map(Ok).collect();
    world
}

fn open(world: &mut World, width: Pixels, cx: &mut TestAppContext) {
    world.open(width, cx);
    if width == NARROW {
        world.click("Show sidebar", cx);
    }

    world.click("Import from Mycelium", cx);
}

/// The choices that the window sent, oldest first.
fn chosen(world: &World) -> Vec<Choice> {
    let asked = world.asked.iter().filter_map(|(_, request)| match request {
        Request::Import(choice) => Some(choice.clone()),
        _ => None,
    });
    asked.collect()
}

#[gpui_kit::test]
fn everything_new_is_chosen_and_the_result_says_what_needs_the_person(cx: &mut TestAppContext) {
    let found = found();
    let outcome = Outcome {
        imported: 2,
        notes: vec![Noted {
            of: Of::Assistant {
                icon: "star".to_owned(),
                colour: "yellow".to_owned(),
            },
            name: "Release captain".to_owned(),
            notes: vec![
                "2 schedules are paused".to_owned(),
                "Type in 1 secret again".to_owned(),
            ],
        }],
        left_out: vec!["Left out 1 archived assistant".to_owned()],
    };
    let mut world = world([Answer::Found(found.clone()), Answer::Imported(outcome)]);
    open(&mut world, WIDE, cx);
    assert!(world.sees("From: Mycelium, mycelium.example.com", cx));

    world.click("Import 2", cx);

    let expected = Choice {
        assistants: [found.assistants[0].id].into(),
        projects: [found.projects[0].id].into(),
    };
    assert_eq!(chosen(&world), [expected]);
    let said = "Release captain: 2 schedules are paused. Type in 1 secret again.";
    assert!(world.sees(said, cx));
    assert!(world.sees("Left out 1 archived assistant", cx));

    world.click("Done", cx);
    assert!(!world.sees("Done", cx));
}

#[gpui_kit::test]
fn a_person_chooses_and_something_without_a_folder_here_cannot_be_chosen(cx: &mut TestAppContext) {
    let found = found();
    let mut world = world([Answer::Found(found.clone())]);
    open(&mut world, WIDE, cx);
    world.click("tidepool", cx);
    world.click("Archivist", cx);
    world.click("harbour", cx);
    world.click("Import 2", cx);
    let expected = Choice {
        assistants: found.assistants.iter().map(|found| found.id).collect(),
        projects: [].into(),
    };
    assert_eq!(chosen(&world), [expected]);
}

#[gpui_kit::test]
fn nothing_is_sent_before_something_is_chosen(cx: &mut TestAppContext) {
    let mut world = world([Answer::Found(found())]);
    open(&mut world, WIDE, cx);
    world.click("Release captain", cx);
    world.click("harbour", cx);
    world.click("Import", cx);
    assert!(world.sees("Choose at least one assistant or project", cx));
    assert_eq!(chosen(&world), []);
}

#[gpui_kit::test]
fn a_person_signs_in_first_and_goes_on_without_another_click(cx: &mut TestAppContext) {
    let page = SignInPage {
        address: Secret::new("https://mycelium.example.com/device"),
        code: Some(Secret::new("KLMN-2345")),
        gives_code: false,
    };
    let mut world = world([Answer::Found(found())]);
    world.sign_ins = [SignIn::SignedOut, SignIn::Waiting(page), signed_in()].into();
    open(&mut world, WIDE, cx);
    world.click("Sign in", cx);
    assert!(world.sees("Enter the address of Mycelium", cx));

    world.click("Address", cx);
    world.type_text("https://mycelium.example.com", cx);
    world.click("Sign in", cx);
    assert!(world.sees("KLMN-2345", cx));
    let asked = world.commands.iter().any(|command| {
        matches!(command, Command::ImportChats(RuntimeRequest::SignIn { address })
            if address == "https://mycelium.example.com")
    });
    assert!(asked);

    cx.background_executor.advance_clock(CLOCK);
    world.settle(cx);
    assert!(world.sees("Import 2", cx));
}

#[gpui_kit::test]
fn an_old_mycelium_has_to_be_updated(cx: &mut TestAppContext) {
    let mut world = world([Answer::MyceliumIsTooOld]);
    open(&mut world, WIDE, cx);
    world.sign_ins = [SignIn::SignedOut].into();
    let old = "This Mycelium has to be updated before it can be imported from. Then sign in again";
    assert!(world.sees(old, cx));

    world.click("Sign in again", cx);
    assert!(world.sees("Address", cx));
}

#[gpui_kit::test]
fn a_refused_import_keeps_what_was_chosen(cx: &mut TestAppContext) {
    let mut world = world([Answer::Found(found())]);
    let refusal = "Mycelium cannot be reached".to_owned();
    world.imports.push_back(Err(refusal.clone()));
    open(&mut world, WIDE, cx);
    world.click("Archivist", cx);
    world.click("Import 3", cx);
    assert!(world.sees(&refusal, cx));
    assert!(world.sees("Import 3", cx));
}

#[gpui_kit::test]
fn nothing_is_cut_off_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut world = world([Answer::Found(found())]);
    open(&mut world, NARROW, cx);
    let labels = [
        "From: Mycelium, mycelium.example.com",
        "Release captain",
        "tidepool",
        "Cancel",
        "Import 2",
    ];
    assert_eq!(world.cut_off(&labels, NARROW, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_new_workspace_can_start_in_the_folder_of_a_project(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    let (atlas, setting) = machine("atlas", true, Role::ControlPlane);
    let project = Project {
        name: "harbour".to_owned(),
        folders: BTreeMap::from([(atlas.machine.clone(), "/work/harbour".to_owned())]),
    };
    world.add_machine((atlas, setting));
    let key = Key::Project(ProjectId::generate());
    world.records.push((None, key, Item::Project(project)));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    world.click("harbour, /work/harbour", cx);
    assert!(world.sees("Folder: harbour", cx));
}

#[gpui_kit::test]
fn a_note_has_room_in_a_narrow_window(cx: &mut TestAppContext) {
    let outcome = Outcome {
        imported: 1,
        notes: vec![Noted {
            of: Of::Project { group: None },
            name: "harbour".to_owned(),
            notes: vec!["Left out the folder on orion, which is offline".to_owned()],
        }],
        left_out: Vec::new(),
    };
    let mut world = world([Answer::Found(found()), Answer::Imported(outcome)]);
    open(&mut world, NARROW, cx);
    world.click("Import 2", cx);
    let label = "harbour: Left out the folder on orion, which is offline";
    let width = world.act(cx, |window, _| {
        window.find_by_label(label).bounds().size.width
    });
    assert!(width > px(200.), "{width}");
}

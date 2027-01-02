#![allow(clippy::unwrap_used)]

mod support;

use std::fs;

use gpui_kit::{
    Pixels, PlatformInput, ScrollDelta, ScrollEvent, TestAppContext, point, px, test::TestQueryExt,
};
use runtime_protocol::{log::Status, settings::Role};
use support::{World, machine, record_settings, workspace};

const WIDE: Pixels = px(1280.);
const NARROW: Pixels = px(360.);
const GROUPS: &str = "Groups: All groups";
/// The entries for pages, each with the title of its page.
const TITLES: [(&str, &str); 4] = [
    ("Needs you", "Needs you"),
    ("Artefacts", "All artefacts"),
    ("History", "History"),
    ("New assistant", "New assistant"),
];

fn world(workspaces: u64) -> World {
    let list = (0..workspaces).map(|number| {
        let title = format!("Workspace {number}");
        workspace(&title, "/code/harbour", Status::Working, number + 1)
    });
    let mut world = World::new(list.collect());
    world.add_machine(machine("atlas", true, Role::ControlPlane));
    world.sign_in();
    world
}

/// How often this stands in the window.
fn count(world: &mut World, label: &str, cx: &mut TestAppContext) -> usize {
    world.act(cx, |window, _| window.find_all_by_label(label).len())
}

fn has_title(world: &mut World, title: &str, cx: &mut TestAppContext) -> bool {
    let told = world.heard(cx);
    told.values()
        .any(|node| node["role"] == "Heading" && node["label"] == title)
}

#[gpui_kit::test]
fn every_page_opens_from_the_sidebar_which_stays(cx: &mut TestAppContext) {
    let mut world = world(1);
    world.open(WIDE, cx);
    for (entry, title) in TITLES {
        world.click(entry, cx);
        assert!(has_title(&mut world, title, cx), "{title}");
        assert!(world.sees(GROUPS, cx), "{title}");
    }

    world.click("Workspace 0, harbour, 1m", cx);
    assert!(world.sees("More for this workspace", cx));
}

#[gpui_kit::test]
fn the_sidebar_hides_and_comes_back_on_every_page(cx: &mut TestAppContext) {
    let mut world = world(1);
    world.open(WIDE, cx);
    for page in [None].into_iter().chain(TITLES.map(Some)) {
        if let Some((entry, _)) = page {
            world.click(entry, cx);
        }

        assert!(!world.sees("Show sidebar", cx), "{page:?}");
        world.click("Hide sidebar", cx);
        assert!(!world.sees(GROUPS, cx), "{page:?}");
        assert_eq!(count(&mut world, "Show sidebar", cx), 1, "{page:?}");

        world.click("Show sidebar", cx);
        assert!(world.sees(GROUPS, cx), "{page:?}");
        world.press("ctrl-b", cx);
        assert!(!world.sees(GROUPS, cx), "{page:?}");
        world.press("ctrl-b", cx);
    }
}

#[gpui_kit::test]
fn a_narrow_window_shows_the_sidebar_or_a_page(cx: &mut TestAppContext) {
    let mut world = world(1);
    world.open(NARROW, cx);
    for (entry, title) in TITLES {
        assert_eq!(world.cut_off(&["Show sidebar"], NARROW, cx), [""; 0]);
        assert_eq!(count(&mut world, "Show sidebar", cx), 1, "before {title}");
        world.click("Show sidebar", cx);
        let whole = ["Hide sidebar", "New workspace", "Import from Mycelium"];
        assert_eq!(world.cut_off(&whole, NARROW, cx), [""; 0]);

        world.click(entry, cx);
        assert!(!world.sees(GROUPS, cx), "{title}");
    }

    world.click("Show sidebar", cx);
    world.click("Workspace 0, harbour, 1m", cx);
    world.click("Show side panel", cx);
    assert!(
        !world.sees("Show sidebar", cx),
        "the side panel has its own way back"
    );
    world.click("Close side panel", cx);
    assert_eq!(count(&mut world, "Show sidebar", cx), 1);
}

#[gpui_kit::test]
fn a_hidden_sidebar_has_one_button_beside_the_side_panel(cx: &mut TestAppContext) {
    let mut world = world(1);
    world.open(WIDE, cx);
    world.click("Workspace 0, harbour, 1m", cx);
    world.click("Hide sidebar", cx);

    assert!(world.sees("Close side panel", cx));
    assert_eq!(count(&mut world, "Show sidebar", cx), 1);
}

#[gpui_kit::test]
fn runtime_settings_open_with_one_click(cx: &mut TestAppContext) {
    let mut world = world(0);
    let (_folder, said) = record_settings(&mut world);
    world.open(WIDE, cx);
    world.click("Runtime settings", cx);

    assert_eq!(fs::read_to_string(said).unwrap(), "accounts\n");
}

#[gpui_kit::test]
fn the_last_workspace_scrolls_up_to_what_stays_at_the_bottom(cx: &mut TestAppContext) {
    let mut world = world(40);
    world.open(WIDE, cx);
    let last = "Workspace 39, harbour, 40m";
    let (foot, place) = world.act(cx, |window, _| {
        let foot = window.find_by_label("Appearance").bounds();
        let end = window.find_by_label("Import from Mycelium").bounds();
        assert!(end.bottom() <= px(800.));
        assert!(window.find_by_label(last).bounds().top() > foot.top());
        (foot.top(), point(px(150.), px(400.)))
    });

    world.act(cx, |window, cx| {
        let scrolled = ScrollEvent {
            position: place,
            delta: ScrollDelta::Pixels(point(px(0.), px(-9_000.))),
            ..ScrollEvent::default()
        };
        window.dispatch_event(PlatformInput::Scroll(scrolled), cx);
    });

    world.act(cx, |window, _| {
        assert!(window.find_by_label(last).bounds().bottom() <= foot);
        assert_eq!(window.find_by_label("Appearance").bounds().top(), foot);
    });
}

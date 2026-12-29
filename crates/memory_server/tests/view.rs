//! What a window is sent.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;

use memory_protocol::{
    access::Level,
    memory::Place,
    message::{Everything, Request},
};
use memory_server::view::{View, visible};
use serde_json::json;
use support::World;

/// Applies every part, and returns how many there were.
fn catch_up(view: &mut View, window: &mut Everything, visible: &Everything) -> usize {
    let mut parts = 0;
    while let Some(update) = view.next(visible) {
        assert!(serde_json::to_string(&update).unwrap().len() < 1024 * 1024);
        window.apply(update);
        parts += 1;
    }

    parts
}

#[test]
fn a_window_sees_only_the_places_of_its_machine() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.set_access(Some(home), Place::EveryGroup, Level::ReadAndAdd);
    let shared = world.add(Place::EveryGroup, "atlas is slow.");
    let ours = world.add(Place::Group(work), "The port is 4100.");
    let hidden = world.add(Place::Group(home), "Water the beans.");
    let report = json!({
        "first": { "id": shared.to_string(), "label": "slow" },
        "second": { "id": hidden.to_string(), "label": "beans" },
    });
    world.call(Some(home), "report_disagreement", report);
    let forget = json!({ "ids": [hidden.to_string()], "about": "beans", "reason": "winter" });

    let places = BTreeSet::from([Place::EveryGroup, Place::Group(work)]);
    let before = visible(&world.everything, &places);
    world.call(Some(home), "forget_memories", forget);
    let after = visible(&world.everything, &places);

    let seen: Vec<_> = after.memories.keys().copied().collect();
    assert_eq!(seen, [shared, ours]);
    assert!(before.questions.is_empty());
    assert!(after.tidied.is_empty());
}

#[test]
fn a_window_follows_every_change_and_loses_what_its_machine_may_no_longer_see() {
    let mut world = World::new();
    let work = Place::Group(world.work);
    let id = world.add(work, "The port is 4100.");
    world.add(Place::EveryGroup, "atlas is slow.");
    let all = BTreeSet::from([Place::EveryGroup, work]);
    let (mut view, mut window) = (View::default(), Everything::default());
    catch_up(&mut view, &mut window, &visible(&world.everything, &all));
    assert_eq!(window, world.everything);

    world.person(Request::Forget { ids: vec![id] }).unwrap();
    catch_up(&mut view, &mut window, &visible(&world.everything, &all));
    assert_eq!(window, world.everything);

    let fewer = visible(&world.everything, &BTreeSet::from([Place::EveryGroup]));
    catch_up(&mut view, &mut window, &fewer);
    assert_eq!(window, fewer);
    assert!(!window.memories.contains_key(&id));
}

#[test]
fn many_memories_arrive_in_parts_that_runtime_takes() {
    let mut world = World::new();
    for number in 0..400 {
        let text = format!("{number} {}", "long ".repeat(700));
        world.add(Place::EveryGroup, &text);
    }

    let (mut view, mut window) = (View::default(), Everything::default());
    let parts = catch_up(&mut view, &mut window, &world.everything);

    assert!(parts > 1);
    assert_eq!(window, world.everything);
}

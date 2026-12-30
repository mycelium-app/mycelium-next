//! What a window is sent.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;

use memory_protocol::{
    access::Level,
    memory::Place,
    message::{Everything, Request},
};
use memory_server::view::{Copies, View, copies, rules, visible};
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

#[test]
fn rules_say_what_the_access_says_for_every_group_place_and_level() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    let places = [Place::EveryGroup, Place::Group(work), Place::Group(home)];
    let groups = [Some(work), Some(home), None];
    let levels = [
        Level::NoAccess,
        Level::AskFirst,
        Level::Read,
        Level::ReadAndAdd,
    ];
    for level in levels {
        for group in groups {
            for place in places {
                world.set_access(group, place, level);
                let access = &world.everything.access;

                let here = BTreeSet::from(places);
                let rules = rules(Some(access), &world.groups, &here);

                for rule in &rules.agents {
                    for place in places {
                        let level = access.level(rule.group, place);
                        assert_eq!(rule.read.contains(&place), level >= Level::Read);
                        assert_eq!(rule.ask.contains(&place), level == Level::AskFirst);
                        assert_eq!(rule.add.contains(&place), level == Level::ReadAndAdd);
                    }
                }

                assert_eq!(rules.agents.len(), groups.len());
            }
        }
    }
}

#[test]
fn an_app_gets_nothing_of_a_group_that_the_machine_may_not_use() {
    let mut world = World::new();
    let (work, home) = (world.work, world.home);
    world.add(Place::Group(home), "Water the beans.");
    let here = BTreeSet::from([Place::EveryGroup, Place::Group(work)]);

    let rules = rules(Some(&world.everything.access), &world.groups, &here);
    let copies = copies(&world.everything, &here);

    assert!(copies.is_empty());
    let hidden = Place::Group(home);
    for rule in rules.agents {
        let mut all = rule.read.iter().chain(&rule.ask).chain(&rule.add);
        assert!(all.all(|place| *place != hidden));
    }
}

#[test]
fn an_app_is_sent_nothing_for_a_change_that_its_copy_does_not_show() {
    let mut world = World::new();
    let work = world.work;
    world.add(Place::Group(work), "The port is 4100.");
    let here = BTreeSet::from([Place::EveryGroup, Place::Group(work)]);
    let mut sent = Copies::default();
    let next = |sent: &mut Copies, world: &World| {
        let rules = rules(Some(&world.everything.access), &world.groups, &here);
        sent.next(rules, &copies(&world.everything, &here))
    };
    while next(&mut sent, &world).is_some() {}

    world.call(Some(work), "recall", json!({ "query": "port" }));

    assert_eq!(next(&mut sent, &world), None);
}

#[test]
fn without_knowing_the_access_no_group_may_do_anything() {
    let world = World::new();
    let here = BTreeSet::from([Place::EveryGroup, Place::Group(world.work)]);

    let rules = rules(None, &world.groups, &here);

    for rule in rules.agents {
        assert!(rule.read.is_empty() && rule.ask.is_empty() && rule.add.is_empty());
    }
}

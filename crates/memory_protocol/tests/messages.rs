#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use memory_protocol::{
    access::{Access, Level},
    memory::{By, Filed, Learned, Memory, MemoryId, Place, Used},
    message::{Everything, Update},
};
use runtime_protocol::id::{GroupId, Timestamp};

fn memory(text: &str) -> Memory {
    Memory {
        id: MemoryId::generate(),
        text: text.to_owned(),
        filed: Filed {
            place: Place::Group(GroupId::generate()),
            subject: "harbour".to_owned(),
            heading: "Testing".to_owned(),
        },
        learned: Learned {
            at: Timestamp(1),
            by: By::Person,
            said_by_person: false,
        },
        checked: None,
        used: Used::default(),
        changes: Vec::new(),
        forgotten: None,
        imported: None,
        imported_text_from: None,
    }
}

#[test]
fn an_update_adds_replaces_and_removes_and_leaves_the_rest() {
    let (kept, mut edited, gone) = (memory("kept"), memory("before"), memory("gone"));
    let added = memory("added");
    let all = [&kept, &edited, &gone].map(|memory| (memory.id, memory.clone()));
    let mut everything = Everything {
        memories: all.into(),
        ..Everything::default()
    };

    edited.text = "after".to_owned();
    everything.apply(Update {
        memories: BTreeMap::from([
            (edited.id, Some(edited.clone())),
            (gone.id, None),
            (added.id, Some(added.clone())),
        ]),
        ..Update::default()
    });

    let left = [kept, edited, added].map(|memory| (memory.id, memory));
    assert_eq!(everything.memories, BTreeMap::from(left));
}

#[test]
fn everything_survives_being_sent() {
    let memory = memory("Uploads over 40 MB are split into parts.");
    let Place::Group(group) = memory.filed.place else {
        panic!("it has a group");
    };
    let mut access = Access::default();
    access.set(None, Place::Group(group), Level::Read);
    let everything = Everything {
        memories: BTreeMap::from([(memory.id, memory)]),
        access,
        ..Everything::default()
    };

    let sent = serde_json::to_string(&everything).unwrap();

    assert_eq!(
        serde_json::from_str::<Everything>(&sent).unwrap(),
        everything
    );
}

//! What reaches Runtime's store, and what comes back from it.

#![allow(clippy::unwrap_used)]

mod support;

use memory_protocol::{
    access::Level,
    memory::{MemoryId, Place},
    message::{Request, Update, Written},
    person,
};
use memory_server::store::Store;
use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    id::{GroupId, Timestamp},
    raw::RawJson,
};
use support::filed;

const NOW: Timestamp = Timestamp(1_798_000_000_000);

fn asked(store: &Store, request: Request) -> Update {
    person::update(store.everything(), request, NOW).unwrap()
}

fn add(place: Place, text: &str) -> (MemoryId, Request) {
    let id = MemoryId::generate();
    let text = text.to_owned();
    let filed = filed(place, "harbour", "Testing");
    (id, Request::Add { id, text, filed })
}

/// Saves it, and returns what was written.
fn save(store: &mut Store, request: Request, version: u64) -> Vec<Change> {
    let writes = store.writes(&asked(store, request)).unwrap();
    for write in &writes {
        store.written(write.clone(), version).unwrap();
    }

    writes.concat()
}

fn record(change: &Change, version: u64) -> Record {
    Record {
        address: change.address.clone(),
        value: change.value.clone().unwrap(),
        version,
    }
}

#[test]
fn a_memory_is_kept_in_the_scope_of_its_group() {
    let mut store = Store::default();
    let group = GroupId::generate();
    let (id, request) = add(Place::Group(group), "The port is 4100.");

    let written = save(&mut store, request, 1);

    assert_eq!(written.len(), 1);
    assert_eq!(written[0].address.scope, Scope::Group(Some(group)));
    assert_eq!(written[0].expects, Expects::Nothing);
    assert_eq!(store.everything().memories[&id].text, "The port is 4100.");
}

#[test]
fn moving_a_memory_deletes_it_where_it_was_in_the_same_write() {
    let mut store = Store::default();
    let group = Place::Group(GroupId::generate());
    let (id, request) = add(group, "The port is 4100.");
    let was = save(&mut store, request, 1).remove(0).address;
    let memory = &store.everything().memories[&id];
    let before = Written {
        text: memory.text.clone(),
        filed: memory.filed.clone(),
    };
    let after = Written {
        text: memory.text.clone(),
        filed: filed(Place::EveryGroup, "Machines", "atlas"),
    };

    let writes = store
        .writes(&asked(&store, Request::Edit { id, before, after }))
        .unwrap();

    assert_eq!(writes.len(), 1);
    let [gone, moved] = writes[0].as_slice() else {
        panic!("{writes:?}");
    };
    assert_eq!((&gone.address, &gone.value), (&was, &None));
    assert_eq!(gone.expects, Expects::Version(1));
    assert_eq!(moved.address.scope, Scope::Network);

    let moved = record(moved, 2);
    store.take(&moved).unwrap();
    store.gone(&was, 2).unwrap();
    let place = store.everything().memories[&id].filed.place;
    assert_eq!(place, Place::EveryGroup);
}

#[test]
fn an_older_record_never_replaces_a_newer_one() {
    let mut store = Store::default();
    let (id, request) = add(Place::EveryGroup, "atlas is slow.");
    let old = record(&save(&mut store, request, 1)[0], 1);
    save(&mut store, Request::Forget { ids: vec![id] }, 2);

    store.take(&old).unwrap();
    assert!(store.everything().memories[&id].forgotten.is_some());

    store.gone(&old.address, 3).unwrap();
    store.take(&old).unwrap();
    assert!(store.everything().memories.is_empty());
}

#[test]
fn a_memory_that_a_newer_version_wrote_is_left_alone() {
    let mut store = Store::default();
    let (id, request) = add(Place::EveryGroup, "atlas is slow.");
    let address = save(&mut store, request.clone(), 1).remove(0).address;
    let value = RawJson::parse("{\"kind\":\"picture\"}".to_owned()).unwrap();
    let version = 2;
    store
        .take(&Record {
            address,
            value,
            version,
        })
        .unwrap();

    assert!(!store.everything().memories.contains_key(&id));
    let writes = store.writes(&asked(&store, request)).unwrap();
    assert_eq!(writes[0][0].expects, Expects::Nothing);
}

#[test]
fn a_memory_that_claims_another_group_than_its_scope_is_not_used() {
    let mut store = Store::default();
    let (_, request) = add(Place::EveryGroup, "atlas is slow.");
    let writes = store.writes(&asked(&store, request)).unwrap();
    let mut elsewhere = record(&writes[0][0], 1);
    elsewhere.address.scope = Scope::Group(Some(GroupId::generate()));

    store.take(&elsewhere).unwrap();

    assert!(store.everything().memories.is_empty());
}

#[test]
fn who_may_read_what_is_unknown_when_a_newer_version_chose_it() {
    let mut store = Store::default();
    let request = Request::SetAccess {
        group: None,
        place: Place::EveryGroup,
        level: Level::NoAccess,
    };
    let Address { scope, key } = save(&mut store, request, 1).remove(0).address;
    assert!(store.knows_access());

    let newer = Record {
        address: Address { scope, key },
        value: RawJson::parse("{\"no_group/every_group\":\"summaries\"}".to_owned()).unwrap(),
        version: 2,
    };
    store.take(&newer).unwrap();

    assert!(!store.knows_access());
}

#[test]
fn many_changes_are_split_into_writes_that_runtime_takes() {
    let mut store = Store::default();
    let ids = (1..=250).map(|version| {
        let (id, request) = add(Place::EveryGroup, &format!("Sensor {version} is slow."));
        save(&mut store, request, version);
        id
    });
    let ids: Vec<MemoryId> = ids.collect();

    let forget = asked(&store, Request::Forget { ids });
    let writes = store.writes(&forget).unwrap();

    let sizes: Vec<usize> = writes.iter().map(Vec::len).collect();
    assert_eq!(sizes, [100, 100, 50]);
}

#[test]
fn a_change_that_stops_between_two_writes_is_finished_by_repeating_it() {
    let mut store = Store::default();
    let ids = (1..=150).map(|version| {
        let (id, request) = add(Place::EveryGroup, &format!("Sensor {version} is slow."));
        save(&mut store, request, version);
        id
    });
    let ids: Vec<MemoryId> = ids.collect();
    let forget = || Request::Forget { ids: ids.clone() };
    let mut writes = store.writes(&asked(&store, forget())).unwrap();

    store.written(writes.remove(0), 151).unwrap();
    let rest = store.writes(&asked(&store, forget())).unwrap();

    assert_eq!(rest, writes);
}

#[test]
fn a_group_that_this_machine_loses_is_gone_until_it_comes_back() {
    let mut store = Store::default();
    let (id, request) = add(Place::Group(GroupId::generate()), "The port is 4100.");
    let kept = record(&save(&mut store, request, 5)[0], 5);
    let places = [kept.address.scope].map(|scope| match scope {
        Scope::Group(Some(group)) => Place::Group(group),
        other => panic!("{other:?}"),
    });
    let search = |store: &Store| store.index().with_words("port", &places.into()).unwrap();

    store.gone(&kept.address, 5).unwrap();
    assert!(store.everything().memories.is_empty());
    assert!(search(&store)[0].is_empty());

    store.take(&kept).unwrap();
    assert!(search(&store)[0].contains(&id));
    assert_eq!(store.everything().memories[&id].text, "The port is 4100.");
}

#[test]
fn a_store_without_room_still_lets_memories_be_forgotten() {
    let mut store = Store::default();
    let mut last = MemoryId::generate();
    for version in 1..=1000 {
        let (id, request) = add(Place::EveryGroup, &"\u{1f980}".repeat(4000));
        let update = asked(&store, request.clone());
        if !store.has_room_for(&update) {
            let forget = asked(&store, Request::Forget { ids: vec![last] });
            assert!(store.has_room_for(&forget));
            return;
        }

        save(&mut store, request, version);
        last = id;
    }

    panic!("the store never ran out of room");
}

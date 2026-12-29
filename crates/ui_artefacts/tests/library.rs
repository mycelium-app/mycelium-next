#![allow(clippy::unwrap_used)]

use std::collections::HashSet;

use artefacts_client::{Artefact, Collection, Page, Place, Target};
use serde_json::json;
use ui_artefacts::library::{BranchOf, Entry, Filter, Library};
use uuid::Uuid;

fn artefact(title: &str, author: &str, day: u8) -> Artefact {
    let read = serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "kind": "design",
        "title": title,
        "latestVersion": 1,
        "mediaType": "application/json",
        "size": 20,
        "collectionId": null,
        "groupIds": [],
        "isPublic": false,
        "isStarred": false,
        "hasThumbnail": true,
        "chatId": null,
        "createdByKind": author,
        "editedByName": "Sam",
        "updatedAt": format!("2026-12-{day:02}T11:05:00Z"),
    }));
    read.unwrap()
}

fn collection(name: &str, position: u32) -> Collection {
    let id = Uuid::new_v4();
    let read = serde_json::from_value(json!({
        "id": id, "name": name, "icon": null, "colour": null, "position": position, "groupIds": [],
    }));
    read.unwrap()
}

fn page(title: &str, collection: &Collection, parent: Option<Uuid>, position: u32) -> Page {
    let read = serde_json::from_value(json!({
        "id": Uuid::new_v4(),
        "collectionId": collection.id,
        "parentId": parent,
        "title": title,
        "position": position,
        "isPublic": false,
        "isStarred": false,
        "editedByName": "Sam",
        "editedAt": "2026-12-20T11:05:00Z",
    }));
    read.unwrap()
}

fn titles(entries: &[Entry]) -> Vec<&str> {
    entries.iter().map(|entry| entry.title.as_str()).collect()
}

#[test]
fn a_chat_and_a_group_have_their_own_artefacts_newest_first() {
    let group = Uuid::new_v4();
    let mut old = artefact("Old screens", "agent", 10);
    old.chat_id = Some("chat-1".to_owned());
    let mut new = artefact("New screens", "agent", 12);
    new.chat_id = Some("chat-1".to_owned());
    new.group_ids = vec![group];
    let mut harbour = collection("harbour", 1);
    harbour.group_ids = vec![group];
    let other = collection("ledger", 2);
    let library = Library {
        pages: vec![
            page("Releasing", &harbour, None, 1),
            page("Prices", &other, None, 1),
        ],
        artefacts: vec![old, new, artefact("Mine", "person", 11)],
        collections: vec![harbour, other],
    };

    assert_eq!(
        titles(&library.made_in("chat-1")),
        ["New screens", "Old screens"]
    );
    assert_eq!(
        titles(&library.of_group(group)),
        ["Releasing", "New screens"]
    );
    assert_eq!(titles(&library.filtered(Filter::Yours)), ["Mine"]);
    assert_eq!(titles(&library.titled("screens OLD")), ["Old screens"]);
}

#[test]
fn the_tree_shows_the_pages_below_what_is_open() {
    let harbour = collection("harbour", 1);
    let ledger = collection("ledger", 2);
    let releasing = page("Releasing", &harbour, None, 2);
    let after = page("After publishing", &harbour, Some(releasing.id), 1);
    let architecture = page("Architecture", &harbour, None, 1);
    let mut open = HashSet::from([harbour.id]);
    let releasing_id = releasing.id;
    let library = Library {
        artefacts: Vec::new(),
        pages: vec![releasing, after, architecture],
        collections: vec![ledger, harbour],
    };
    let shown = |open: &HashSet<Uuid>| -> Vec<(String, usize, Option<bool>)> {
        let tree = library.tree(open).into_iter();
        tree.map(|branch| {
            let name = match branch.of {
                BranchOf::Collection(collection) => collection.name.clone(),
                BranchOf::Page(page) => page.title.clone(),
            };
            (name, branch.depth, branch.is_open)
        })
        .collect()
    };

    let first = [
        ("harbour".to_owned(), 0, Some(true)),
        ("Architecture".to_owned(), 1, None),
        ("Releasing".to_owned(), 1, Some(false)),
        ("ledger".to_owned(), 0, None),
    ];
    assert_eq!(shown(&open), first);

    open.insert(releasing_id);
    assert_eq!(shown(&open)[3], ("After publishing".to_owned(), 2, None));
}

#[test]
fn what_a_tool_worked_on_is_found_in_its_answer() {
    let (one, two) = (artefact("One", "agent", 1), artefact("Two", "agent", 2));
    let (first, second) = (one.id, two.id);
    let library = Library {
        artefacts: vec![one, two],
        ..Library::default()
    };

    let made = format!("Created design \"One\" (artefact {first}, version 1).");
    assert_eq!(library.named_in(&made), Some(Target::Artefact(first)));
    let list = format!("- One, ID {first}\n- Two, ID {second}");
    assert_eq!(library.named_in(&list), None);
    let unknown = format!("(artefact {})", Uuid::new_v4());
    assert_eq!(library.named_in(&unknown), None);
}

#[test]
fn a_page_moves_with_the_pages_inside_it_and_comes_back() {
    let (harbour, ledger) = (collection("harbour", 1), collection("ledger", 2));
    let releasing = page("Releasing", &harbour, None, 1);
    let after = page("After publishing", &harbour, Some(releasing.id), 1);
    let prices = page("Prices", &ledger, None, 1);
    let (moved, inside) = (releasing.id, after.id);
    let place = Place {
        collection_id: ledger.id,
        parent_id: Some(prices.id),
    };
    let mut library = Library {
        pages: vec![releasing, after, prices],
        collections: vec![harbour, ledger],
        ..Library::default()
    };
    let before = library.part(Target::Page(moved));

    library.move_page(moved, place);
    assert_eq!(library.page(moved).unwrap().parent_id, place.parent_id);
    let collection = library.collection_of(Target::Page(inside)).unwrap();
    assert_eq!(collection.name, "ledger");

    library.put_back(before);
    let collection = library.collection_of(Target::Page(inside)).unwrap();
    assert_eq!(collection.name, "harbour");
    assert_eq!(library.page(moved).unwrap().parent_id, None);

    library.remove(Target::Page(moved));
    assert_eq!(library.page(inside), None);
    assert_eq!(library.pages.len(), 1);
}

#[test]
fn a_page_cannot_be_put_inside_itself() {
    let harbour = collection("harbour", 1);
    let releasing = page("Releasing", &harbour, None, 1);
    let after = page("After publishing", &harbour, Some(releasing.id), 1);
    let architecture = page("Architecture", &harbour, None, 2);
    let (collection, moved) = (harbour.id, releasing.id);
    let library = Library {
        pages: vec![after, architecture, releasing],
        collections: vec![harbour],
        ..Library::default()
    };
    let parents = |moved: Option<Uuid>| -> Vec<(usize, &str)> {
        let parents = library.parents_in(collection, moved).into_iter();
        parents
            .map(|(depth, page)| (depth, page.title.as_str()))
            .collect()
    };

    let all = [
        (0, "Releasing"),
        (1, "After publishing"),
        (0, "Architecture"),
    ];
    assert_eq!(parents(None), all);
    assert_eq!(parents(Some(moved)), [(0, "Architecture")]);
}

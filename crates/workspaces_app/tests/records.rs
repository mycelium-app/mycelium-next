#![allow(clippy::unwrap_used)]

use runtime_protocol::id::{ChatId, Timestamp};
use workspaces_app::records::Records;
use workspaces_protocol::{
    message::{Change, What},
    record::{Item, Key, Workspace},
};

const NOW: Timestamp = Timestamp(1_000);

fn named(name: &str) -> Item {
    Item::Workspace(Workspace {
        name: Some(name.to_owned()),
        ..Workspace::default()
    })
}

fn rename(chat: ChatId, name: &str) -> Change {
    let name = Some(name.to_owned());
    let what = What::Rename { chat, name };
    Change { group: None, what }
}

fn name(records: &Records, chat: ChatId) -> Option<String> {
    records.workspace(None, chat)?.name.clone()
}

/// Records with one workspace of this name.
fn with(chat: ChatId, name: &str) -> Records {
    let mut records = Records::default();
    records.start();
    records.put((None, Key::Workspace(chat)), named(name));
    records.finish();
    records
}

#[test]
fn a_refused_change_leaves_the_later_ones() {
    let chat = ChatId::generate();
    let mut records = with(chat, "First");
    let refused = records.begin(rename(chat, "Second"), NOW);
    let later = records.begin(rename(chat, "Third"), NOW);

    assert_eq!(records.take_back(refused), Some(rename(chat, "Second")));
    assert_eq!(name(&records, chat).as_deref(), Some("Third"));
    records.take_back(later);
    assert_eq!(name(&records, chat).as_deref(), Some("First"));
}

#[test]
fn a_confirmed_change_does_not_undo_what_another_window_did_after_it() {
    let chat = ChatId::generate();
    let mut records = with(chat, "First");
    let change = records.begin(rename(chat, "Second"), NOW);
    let place = (None, Key::Workspace(chat));
    records.put(place.clone(), named("Second"));
    records.put(place, named("Of another window"));
    records.confirm(change);
    assert_eq!(name(&records, chat).as_deref(), Some("Of another window"));
}

#[test]
fn a_confirmed_change_stays_until_its_record_arrives() {
    let chat = ChatId::generate();
    let mut records = with(chat, "First");
    let change = records.begin(rename(chat, "Second"), NOW);
    records.confirm(change);
    assert_eq!(name(&records, chat).as_deref(), Some("Second"));
}

#[test]
fn the_old_records_show_until_all_have_arrived_again() {
    let [kept, gone] = [ChatId::generate(), ChatId::generate()];
    let mut records = with(kept, "Kept");
    records.put((None, Key::Workspace(gone)), named("Gone"));

    records.start();
    assert!(name(&records, gone).is_some());
    records.put((None, Key::Workspace(kept)), named("Kept"));
    assert!(name(&records, gone).is_some());
    records.finish();
    assert_eq!(name(&records, gone), None);
    assert!(name(&records, kept).is_some());
}

#[test]
fn a_name_of_spaces_shows_the_title_again() {
    let chat = ChatId::generate();
    let mut records = with(chat, "First");
    records.begin(rename(chat, "  "), NOW);
    assert_eq!(name(&records, chat), None);
}

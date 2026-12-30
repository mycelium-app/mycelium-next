#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, path::Path};

use runtime_index::{Among, Error, Index};
use rusqlite::Connection;
use support::*;

/// Shares its first letter with no other word, or SQLite would store only the
/// letters after those it shares.
const RARE: &str = "zyxwvut";

fn index_with_a_chat() -> (TestIndex, Chat) {
    let test = TestIndex::new();
    let mut chat = Chat::new();
    chat.person_says("harbour");
    test.add(&chat);
    (test, chat)
}

#[test]
fn a_deleted_chat_leaves_nothing_in_the_files() {
    let (test, kept) = index_with_a_chat();
    let mut deleted = Chat::new();
    deleted.person_says(&format!("{RARE} once"));
    deleted.agent_says("m1", &format!("{RARE} twice"));
    test.add(&deleted);
    deleted.agent_says("m1", " and more");
    test.add(&deleted);
    let is_in_a_file = || {
        let files = fs::read_dir(test.folder.path()).unwrap();
        let mut contents = files.map(|file| fs::read(file.unwrap().path()).unwrap());
        contents.any(|content| {
            let mut parts = content.windows(RARE.len());
            parts.any(|part| part == RARE.as_bytes())
        })
    };
    assert!(is_in_a_file());

    test.index.forget(deleted.id).unwrap();
    test.index.forget(deleted.id).unwrap();

    assert!(!is_in_a_file());
    assert!(!test.finds(RARE));
    assert!(test.finds("harbour"));
    assert_eq!(test.index.read_to(deleted.id).unwrap(), None);
    assert_eq!(
        test.index.chats().unwrap(),
        [(kept.id, kept.newest().unwrap())].into()
    );
}

#[test]
fn a_file_that_is_no_database_or_of_another_version_is_built_again() {
    let (test, chat) = index_with_a_chat();
    let path = test.path();
    let folder = test.close();

    let database = Connection::open(&path).unwrap();
    database.pragma_update(None, "user_version", 99).unwrap();
    drop(database);
    let test = TestIndex::open(folder);
    assert_eq!(test.index.chats().unwrap(), [].into());
    test.add(&chat);
    assert!(test.finds("harbour"));

    let folder = test.close();
    fs::write(&path, "This is no database. ".repeat(500)).unwrap();
    let test = TestIndex::open(folder);
    assert_eq!(test.index.chats().unwrap(), [].into());
    test.add(&chat);
    assert!(test.finds("harbour"));
}

/// Overwrites the page of the index's file on which `table` begins.
fn damage(path: &Path, table: &str) {
    let database = Connection::open(path).unwrap();
    let page: i64 = database
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    let size: i64 = database
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    drop(database);
    let (page, size) = (page as usize, size as usize);
    let mut content = fs::read(path).unwrap();
    content[(page - 1) * size..page * size].fill(0xff);
    fs::write(path, content).unwrap();
}

/// Makes the text of the message about the lighthouse one that is not UTF-8.
/// The space keeps this out of the list of words, where it would change the
/// order.
fn garble(path: &Path) {
    let mut content = fs::read(path).unwrap();
    let word = b" harbour";
    let places: Vec<_> = content
        .windows(word.len())
        .enumerate()
        .filter(|(_, part)| part == word)
        .map(|(place, _)| place)
        .collect();
    assert!(!places.is_empty());
    for place in places {
        content[place + 1] = 0xff;
    }

    fs::write(path, content).unwrap();
}

#[test]
fn damage_that_shows_later_empties_the_index_and_says_so() {
    let add = |test: &TestIndex| {
        let chat = Chat::new();
        let added = test.index.add(chat.id, None, None, None, &chat.entries);
        added.map(drop)
    };
    let search = |test: &TestIndex| {
        let found = test.index.search("lighthouse", &Among::EveryGroup, 9);
        found.map(drop)
    };
    let chats = |test: &TestIndex| test.index.chats().map(drop);
    type Damage = fn(&Path);
    type Call = fn(&TestIndex) -> runtime_index::Result<()>;
    let in_chats = |path: &Path| damage(path, "chats");
    let in_words = |path: &Path| damage(path, "words_content");
    let cases: [(Damage, Call); 4] = [
        (in_chats, chats),
        (in_chats, add),
        (in_words, search),
        (garble, search),
    ];

    for (damage, call) in cases {
        let (test, mut chat) = index_with_a_chat();
        chat.agent_says("m1", "The lighthouse at the harbour");
        test.add(&chat);
        let path = test.path();
        let folder = test.close();
        damage(&path);

        let test = TestIndex::open(folder);
        assert!(matches!(call(&test), Err(Error::Damaged)));

        assert_eq!(test.index.chats().unwrap(), [].into());
        test.add(&chat);
        assert!(test.finds("harbour"));
    }
}

#[test]
fn a_second_index_cannot_open_the_same_file() {
    let (test, _) = index_with_a_chat();

    assert!(matches!(Index::open(test.path()), Err(Error::InUse)));

    assert!(test.finds("harbour"));
}

#[cfg(unix)]
#[test]
fn only_this_user_can_read_the_file() {
    use std::os::unix::fs::PermissionsExt;

    let test = TestIndex::new();

    let mode = fs::metadata(test.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

mod support;

use std::collections::BTreeSet;

use runtime_log::{Created, Error, Log};
use runtime_protocol::{
    command::FollowFrom,
    id::{ChatId, Position, PromptId, Tag, Term, Timestamp},
    log::{ChatCreated, ChatFolder, TagsChanged},
};
use serde_json::json;
use support::*;

fn positions(entries: &[runtime_protocol::log::Entry]) -> Vec<u64> {
    entries.iter().map(|entry| entry.position.0).collect()
}

#[test]
fn entries_are_numbered_without_gaps_and_come_back_as_written() {
    let test = TestLog::new();
    let chat = test.new_chat();

    let mut written = test.append(chat, &[starting(), ready()]);
    written.extend(test.append(chat, &[text_chunk("one"), text_chunk("two")]));

    let test = test.reopen();
    let read = test.read_all(chat);
    assert_eq!(positions(&read), [1, 2, 3, 4, 5]);
    assert_eq!(read[1..], written);
}

#[test]
fn creating_a_chat_again_changes_nothing() {
    let test = TestLog::new();
    let chat = ChatId::generate();
    let first = test
        .log
        .create_chat(chat, Term::FIRST, NOW, &created(&["chat"]))
        .unwrap();
    test.append(chat, &[TagsChanged { tags: tag_set(&[]) }.into()]);

    let again = test
        .log
        .create_chat(chat, Term::FIRST, Timestamp(9), &created(&["chat"]))
        .unwrap();

    assert!(matches!(first, Created::New(_)));
    assert_eq!(again, Created::AlreadyThere);
    assert_eq!(test.read_all(chat).len(), 2);
}

#[test]
fn a_chat_id_cannot_be_used_for_a_different_chat() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let other = ChatCreated {
        folder: ChatFolder::Chosen("/work/orion".to_owned()),
        ..created(&[])
    };

    let result = test.log.create_chat(chat, Term::FIRST, NOW, &other);

    assert!(matches!(result, Err(Error::ChatIdInUse(id)) if id == chat));
}

#[test]
fn a_batch_with_one_refused_event_leaves_nothing_behind() {
    let test = TestLog::new();
    let chat = test.new_chat();

    let result = test.log.append(
        chat,
        Term::FIRST,
        NOW,
        &[text_chunk("kept?"), accepted(PromptId::generate())],
        None,
    );

    assert!(matches!(result, Err(Error::PromptNotQueued(_))));
    assert_eq!(test.read_all(chat).len(), 1);
    assert_eq!(test.state(chat).newest.position, Position::FIRST);
}

#[test]
fn a_bookmark_is_saved_with_its_entries_or_not_at_all() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let save = |events: &[_], position: u64| {
        let bookmark = raw(&json!({ "position": position }));
        test.log
            .append(chat, Term::FIRST, NOW, events, Some(&bookmark))
    };
    assert_eq!(test.log.bookmark(chat).unwrap(), None);

    save(&[text_chunk("a")], 1).unwrap();
    save(&[accepted(PromptId::generate())], 2).unwrap_err();
    assert_eq!(
        test.log.bookmark(chat).unwrap(),
        Some(raw(&json!({ "position": 1 })))
    );

    save(&[], 3).unwrap();
    test.append(chat, &[text_chunk("b")]);

    let test = test.reopen();
    assert_eq!(
        test.log.bookmark(chat).unwrap(),
        Some(raw(&json!({ "position": 3 })))
    );
    assert_eq!(test.read_all(chat).len(), 3);
}

#[test]
fn a_chat_is_created_only_by_create_chat() {
    let test = TestLog::new();
    let chat = test.new_chat();

    let result = test
        .log
        .append(chat, Term::FIRST, NOW, &[created(&[]).into()], None);

    assert!(matches!(result, Err(Error::AlreadyCreated)));
}

#[test]
fn an_older_term_cannot_write() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.log
        .append(chat, Term(2), NOW, &[text_chunk("new owner")], None)
        .unwrap();

    let result = test
        .log
        .append(chat, Term(1), NOW, &[text_chunk("old owner")], None);

    assert!(matches!(
        result,
        Err(Error::OlderTerm {
            given: Term(1),
            current: Term(2)
        })
    ));
    let terms: Vec<_> = test.read_all(chat).iter().map(|entry| entry.term).collect();
    assert_eq!(terms, [Term(1), Term(2)]);
}

#[test]
fn a_reader_continues_after_the_entry_it_has() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let entries = test.append(chat, &[text_chunk("a"), text_chunk("b"), text_chunk("c")]);
    let seen = entries[0].mark();

    let page = test.log.read(chat, FollowFrom::After(seen), 1).unwrap();

    assert_eq!(page.after, Some(seen));
    assert_eq!(positions(&page.entries), [3]);
    assert_eq!(page.newest.position, Position(4));
    let end = test
        .log
        .read(chat, FollowFrom::After(page.newest), 10)
        .unwrap();
    assert!(end.entries.is_empty());
    assert_eq!(end.end(), Some(page.newest));
}

#[test]
fn a_page_of_large_entries_is_cut_short_and_the_next_one_continues() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let large = "x".repeat(5 * 1024 * 1024);
    test.append(
        chat,
        &[text_chunk(&large), text_chunk(&large), text_chunk(&large)],
    );

    let page = test.log.read(chat, FollowFrom::Start, 100).unwrap();

    assert_eq!(positions(&page.entries), [1, 2, 3]);
    assert_eq!(positions(&test.read_all(chat)), [1, 2, 3, 4]);
}

#[test]
fn the_newest_entries_of_a_short_chat_are_all_of_them() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[text_chunk("a")]);

    let two = test.log.read(chat, FollowFrom::Newest(1), 10).unwrap();
    let all = test.log.read(chat, FollowFrom::Newest(50), 10).unwrap();

    assert_eq!(positions(&two.entries), [2]);
    assert_eq!(positions(&all.entries), [1, 2]);
    assert_eq!(all.after, None);
}

#[test]
fn newest_entries_and_the_list_of_chats_do_not_read_older_entries() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &vec![text_chunk("x"); 50]);
    test.database()
        .execute(
            "UPDATE entries SET data = 'unreadable' WHERE position < 45",
            [],
        )
        .unwrap();

    let newest = test.log.read(chat, FollowFrom::Newest(5), 10).unwrap();
    let chats = test.log.chats(&BTreeSet::new()).unwrap();

    assert_eq!(positions(&newest.entries), [47, 48, 49, 50, 51]);
    assert_eq!(chats.len(), 1);
    assert!(test.log.read(chat, FollowFrom::Start, 10).is_err());
}

#[test]
fn chats_are_listed_by_tag_with_the_most_recently_active_first() {
    let test = TestLog::new();
    let mut chats = Vec::new();
    for (at, tags) in [(1, &["chat"][..]), (2, &["chat", "swarm"]), (3, &["swarm"])] {
        let chat = ChatId::generate();
        test.log
            .create_chat(chat, Term::FIRST, Timestamp(at), &created(tags))
            .unwrap();
        chats.push(chat);
    }

    test.log
        .append(
            chats[0],
            Term::FIRST,
            Timestamp(4),
            &[queued(PromptId::generate()).into()],
            None,
        )
        .unwrap();

    let listed = |tags: &[&str]| -> Vec<ChatId> {
        let listed = test.log.chats(&tag_set(tags)).unwrap();
        listed.into_iter().map(|(chat, _)| chat).collect()
    };
    assert_eq!(listed(&[]), [chats[0], chats[2], chats[1]]);
    assert_eq!(listed(&["chat"]), [chats[0], chats[1]]);
    assert_eq!(listed(&["chat", "swarm"]), [chats[1]]);
    assert!(listed(&["other"]).is_empty());
}

#[test]
fn a_changed_set_of_tags_replaces_the_old_one() {
    let test = TestLog::new();
    let chat = ChatId::generate();
    test.log
        .create_chat(chat, Term::FIRST, NOW, &created(&["chat", "swarm"]))
        .unwrap();

    let tags = BTreeSet::from([Tag::new("workspace")]);
    test.append(chat, &[TagsChanged { tags: tags.clone() }.into()]);

    assert_eq!(test.state(chat).tags, tags);
}

#[test]
fn a_deleted_chat_leaves_nothing_in_the_files_and_other_chats_alone() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let other = test.new_chat();
    test.append(chat, &[text_chunk("a very private sentence")]);
    test.append(other, &[text_chunk("something else")]);

    assert!(test.log.delete_chat(chat).unwrap());
    assert!(!test.log.delete_chat(chat).unwrap());

    assert!(matches!(
        test.log.state(chat),
        Err(Error::ChatNotFound(id)) if id == chat
    ));
    assert_eq!(test.read_all(other).len(), 2);
    assert_not_in_files(&test, "a very private sentence");
}

#[test]
fn a_missing_chat_is_reported_as_such() {
    let test = TestLog::new();
    let chat = ChatId::generate();

    assert!(matches!(
        test.log.append(chat, Term::FIRST, NOW, &[ready()], None),
        Err(Error::ChatNotFound(_))
    ));
    assert!(matches!(
        test.log.read(chat, FollowFrom::Start, 1),
        Err(Error::ChatNotFound(_))
    ));
    assert!(matches!(test.log.follow(chat), Err(Error::ChatNotFound(_))));
}

#[test]
fn threads_that_write_and_read_at_once_see_no_gaps() {
    let test = TestLog::new();
    let chat = test.new_chat();

    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..25 {
                    test.append(chat, &[text_chunk("a"), text_chunk("b")]);
                }
            });
        }

        scope.spawn(|| {
            let mut seen = 0;
            while seen < 201 {
                let entries = test.read_all(chat);
                assert!(positions(&entries).into_iter().eq(1..=entries.len() as u64));
                assert!(entries.len() >= seen);
                seen = entries.len();
            }
        });
    });

    assert_eq!(test.state(chat).newest.position, Position(201));
}

#[test]
fn a_log_from_a_newer_version_is_left_alone() {
    let test = TestLog::new();
    test.database()
        .pragma_update(None, "user_version", 99)
        .unwrap();

    let folder = test.close();
    let result = Log::open(folder.path().join("log.db"));

    assert!(matches!(result, Err(Error::NewerFormat { found: 99, .. })));
}

#[test]
fn a_state_kept_by_an_earlier_version_is_worked_out_again() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[starting()]);
    let expected = test.state(chat);
    let mut test = test;
    for version in 0..=2 {
        let outdated = "UPDATE chats SET state_version = ?1, state = 'old'";
        test.database().execute(outdated, [version]).unwrap();

        test = test.reopen();

        assert_eq!(test.state(chat), expected);
    }
}

#[test]
fn a_log_has_one_user_at_a_time() {
    let test = TestLog::new();

    let second = Log::open(test.folder.path().join("log.db"));

    assert!(matches!(second, Err(Error::InUse)));
    test.reopen();
}

#[test]
fn text_of_a_deleted_chat_goes_with_a_later_write_if_a_reader_was_in_the_way() {
    let later_writes: [fn(&TestLog, ChatId, ChatId); 3] = [
        |test, _, other| drop(test.append(other, &[text_chunk("something else")])),
        |test, _, _| assert!(test.log.state(test.new_chat()).is_ok()),
        |test, deleted, _| assert!(!test.log.delete_chat(deleted).unwrap()),
    ];
    for write in later_writes {
        let test = TestLog::new();
        let chat = test.new_chat();
        let other = test.new_chat();
        test.append(chat, &[text_chunk("a very private sentence")]);
        let reader = test.database();
        reader
            .execute_batch("BEGIN; SELECT * FROM entries;")
            .unwrap();

        assert!(test.log.delete_chat(chat).unwrap());
        drop(reader);
        write(&test, chat, other);

        assert_not_in_files(&test, "a very private sentence");
    }
}

fn assert_not_in_files(test: &TestLog, sentence: &str) {
    for file in std::fs::read_dir(test.folder.path()).expect("the folder") {
        let bytes = std::fs::read(file.expect("a file").path()).expect("its content");
        assert!(!String::from_utf8_lossy(&bytes).contains(sentence));
    }
}

#[cfg(unix)]
#[test]
fn only_this_user_can_read_the_log() {
    use std::os::unix::fs::PermissionsExt;

    let test = TestLog::new();
    test.new_chat();

    for file in std::fs::read_dir(test.folder.path()).unwrap() {
        let mode = file.unwrap().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

#[test]
fn a_copy_of_the_log_has_what_was_written_up_to_then() {
    let test = TestLog::new();
    let chat = test.new_chat();
    test.append(chat, &[text_chunk("one")]);
    let written = test.read_all(chat);
    let path = test.folder.path().join("copy.db");

    test.log.copy_to(&path).unwrap();
    test.append(chat, &[text_chunk("two")]);

    let copy = Log::open(path).unwrap();
    let read = copy.read(chat, FollowFrom::Start, 100).unwrap();
    assert_eq!(read.entries, written);
}

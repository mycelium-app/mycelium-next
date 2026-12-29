#![allow(clippy::unwrap_used)]

mod support;

use runtime_log::{Error, HeldSession, SessionBatch, SessionSaved};
use runtime_protocol::id::{ChatId, Mark, Position, Term};
use support::*;

const SECOND: Term = Term(2);

fn write(machine: &TestLog, chat: ChatId, term: Term) -> Mark {
    let entries = machine
        .log
        .append(chat, term, NOW, &[text_chunk("a")], None)
        .unwrap();
    entries[0].mark()
}

fn different_bytes(length: usize) -> Vec<u8> {
    (0..length as u32)
        .flat_map(|number| number.wrapping_mul(2_654_435_761).to_le_bytes())
        .take(length)
        .collect()
}

#[test]
fn session_files_come_back_as_they_were_saved() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let covers = write(&test, chat, Term::FIRST);
    let binary = different_bytes(200_000);
    let saved = session(
        covers,
        &[
            ("b/transcript.jsonl", b"{}\n"),
            ("a.db", &binary),
            ("empty", b""),
        ],
    );

    assert_eq!(test.log.newest_session(chat).unwrap(), None);
    assert_eq!(
        test.log.save_session(chat, &saved).unwrap(),
        SessionSaved::New
    );

    let test = test.reopen();
    assert_eq!(test.log.newest_session(chat).unwrap(), Some(saved));
}

#[test]
fn the_newest_copy_is_the_one_that_covers_most_whatever_its_name() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let early = write(&test, chat, Term::FIRST);
    let late = write(&test, chat, Term::FIRST);
    let newest = session(late, &[("aaa", b"late")]);
    test.log.save_session(chat, &newest).unwrap();

    let again = test
        .log
        .save_session(chat, &session(early, &[("zzz", b"early")]))
        .unwrap();

    assert_eq!(again, SessionSaved::AlreadyCovered);
    assert_eq!(test.log.newest_session(chat).unwrap(), Some(newest));
}

#[test]
fn a_replaced_copy_leaves_nothing_behind() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let mut content = different_bytes(300_000);
    for _ in 0..5 {
        let covers = write(&test, chat, Term::FIRST);
        content[0] = content[0].wrapping_add(1);
        content.extend_from_slice(b"more");
        test.log
            .save_session(chat, &session(covers, &[("log", &content)]))
            .unwrap();
    }

    assert_eq!(
        test.log.held_session(chat).unwrap().chunks.len(),
        content.len().div_ceil(64 * 1024)
    );
}

#[test]
fn a_copy_cannot_cover_an_entry_that_does_not_exist() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let future = Mark {
        position: Position(5),
        term: Term::FIRST,
    };

    let result = test.log.save_session(chat, &session(future, &[]));

    assert!(matches!(result, Err(Error::EntryNotFound(mark)) if mark == future));
}

#[test]
fn only_the_changed_part_of_a_grown_file_is_sent_again() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let mut content = different_bytes(500_000);
    let covers = write(&atlas, chat, Term::FIRST);
    atlas
        .log
        .save_session(chat, &session(covers, &[("log", &content)]))
        .unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    copy_session(&atlas, &orion, chat, Term::FIRST);

    content.extend_from_slice(b"one more line");
    let covers = write(&atlas, chat, Term::FIRST);
    let grown = session(covers, &[("log", &content)]);
    atlas.log.save_session(chat, &grown).unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    let sent = copy_session(&atlas, &orion, chat, Term::FIRST);

    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].chunks.len(), 1);
    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(grown));
}

#[test]
fn a_large_copy_counts_only_once_all_of_it_is_there() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let covers = write(&atlas, chat, Term::FIRST);
    let large = session(covers, &[("log", &different_bytes(20 * 1024 * 1024))]);
    atlas.log.save_session(chat, &large).unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    let nothing = HeldSession::default();
    let first = atlas
        .log
        .missing_session(chat, Term::FIRST, &nothing)
        .unwrap()
        .unwrap();
    let line = serde_json::to_string(&first).unwrap();
    let first: SessionBatch = serde_json::from_str(&line).unwrap();

    for _ in 0..2 {
        orion
            .log
            .receive_session(chat, Term::FIRST, &first)
            .unwrap();
    }

    assert_eq!(orion.log.newest_session(chat).unwrap(), None);
    let rest = copy_session(&atlas, &orion, chat, Term::FIRST);
    assert_eq!(rest.len(), 2);
    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(large));
}

#[test]
fn files_that_arrive_before_their_entries_wait_for_them() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    let covers = write(&atlas, chat, Term::FIRST);
    let saved = session(covers, &[("log", b"content")]);
    atlas.log.save_session(chat, &saved).unwrap();
    let batch = atlas
        .log
        .missing_session(chat, Term::FIRST, &HeldSession::default())
        .unwrap()
        .unwrap();

    let early = orion
        .log
        .receive_session(chat, Term::FIRST, &batch)
        .unwrap();
    assert!(early.covers.is_empty());

    copy(&atlas, &orion, chat, Term::FIRST);
    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(saved));
}

#[test]
fn a_late_batch_of_an_older_copy_does_not_remove_a_newer_one_that_waits() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let save_and_send = |content: &[u8]| {
        let covers = write(&atlas, chat, Term::FIRST);
        let saved = session(covers, &[("log", content)]);
        atlas.log.save_session(chat, &saved).unwrap();
        let batch = atlas
            .log
            .missing_session(chat, Term::FIRST, &HeldSession::default())
            .unwrap()
            .unwrap();
        (saved, batch)
    };
    let (older, late) = save_and_send(b"older");
    copy(&atlas, &orion, chat, Term::FIRST);
    let (newer, batch) = save_and_send(b"newer");

    for batch in [&batch, &late] {
        orion.log.receive_session(chat, Term::FIRST, batch).unwrap();
    }

    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(older));
    copy(&atlas, &orion, chat, Term::FIRST);
    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(newer));
}

#[test]
fn a_copy_that_never_arrived_whole_makes_room_for_the_next() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    for first in 0..3 {
        let covers = write(&atlas, chat, Term::FIRST);
        let mut content = different_bytes(9 * 1024 * 1024);
        content.iter_mut().for_each(|byte| *byte ^= first);
        atlas
            .log
            .save_session(chat, &session(covers, &[("log", &content)]))
            .unwrap();
        copy(&atlas, &orion, chat, Term::FIRST);
        let batch = atlas
            .log
            .missing_session(chat, Term::FIRST, &HeldSession::default())
            .unwrap()
            .unwrap();

        let held = orion
            .log
            .receive_session(chat, Term::FIRST, &batch)
            .unwrap();

        assert!(held.covers.is_empty());
        assert_eq!(held.chunks.len(), batch.chunks.len());
    }
}

#[test]
fn a_machine_that_only_has_files_of_an_unknown_branch_gets_the_current_ones() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let willow = TestLog::new();
    let third = Term(3);
    let chat = atlas.new_chat();
    copy(&atlas, &orion, chat, Term::FIRST);
    copy(&atlas, &willow, chat, Term::FIRST);
    let unseen = write(&orion, chat, SECOND);
    orion
        .log
        .save_session(chat, &session(unseen, &[("log", b"unseen")]))
        .unwrap();
    let covers = write(&willow, chat, third);
    let current = session(covers, &[("log", b"current")]);
    willow.log.save_session(chat, &current).unwrap();

    copy(&willow, &orion, chat, third);
    copy_session(&willow, &orion, chat, third);

    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(current));
}

#[test]
fn a_copy_of_a_branch_is_never_the_one_to_resume_from() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let shared = write(&atlas, chat, Term::FIRST);
    let shared_copy = session(shared, &[("log", b"shared")]);
    atlas.log.save_session(chat, &shared_copy).unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    copy_session(&atlas, &orion, chat, Term::FIRST);
    let extra = write(&atlas, chat, Term::FIRST);
    atlas
        .log
        .save_session(chat, &session(extra, &[("log", b"extra")]))
        .unwrap();
    write(&orion, chat, SECOND);
    copy(&orion, &atlas, chat, SECOND);

    assert_eq!(atlas.log.newest_session(chat).unwrap(), None);
    copy_session(&orion, &atlas, chat, SECOND);
    assert_eq!(atlas.log.newest_session(chat).unwrap(), Some(shared_copy));

    let covers = write(&orion, chat, SECOND);
    let continued = session(covers, &[("log", b"continued")]);
    orion.log.save_session(chat, &continued).unwrap();
    copy(&orion, &atlas, chat, SECOND);
    copy_session(&orion, &atlas, chat, SECOND);
    assert_eq!(atlas.log.newest_session(chat).unwrap(), Some(continued));
}

#[test]
fn a_machine_that_is_behind_does_not_replace_a_newer_copy() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let covers = write(&atlas, chat, Term::FIRST);
    atlas
        .log
        .save_session(chat, &session(covers, &[("log", b"old")]))
        .unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    let covers = write(&orion, chat, Term::FIRST);
    let newer = session(covers, &[("log", b"newer")]);
    orion.log.save_session(chat, &newer).unwrap();

    copy_session(&atlas, &orion, chat, Term::FIRST);

    assert_eq!(orion.log.newest_session(chat).unwrap(), Some(newer));
}

#[test]
fn session_files_from_an_old_owner_or_with_strange_pieces_are_refused() {
    let atlas = TestLog::new();
    let orion = TestLog::new();
    let chat = atlas.new_chat();
    let covers = write(&atlas, chat, Term::FIRST);
    atlas
        .log
        .save_session(chat, &session(covers, &[("log", b"content")]))
        .unwrap();
    copy(&atlas, &orion, chat, Term::FIRST);
    let batch = atlas
        .log
        .missing_session(chat, Term::FIRST, &HeldSession::default())
        .unwrap()
        .unwrap();

    let old = orion.log.receive_session(chat, SECOND, &batch);
    let mut strange = batch;
    strange.outline.files.clear();
    let strange = orion.log.receive_session(chat, Term::FIRST, &strange);

    assert!(matches!(old, Err(Error::OlderTerm { .. })));
    assert!(matches!(strange, Err(Error::BadBatch(_))));
    assert_eq!(
        orion.log.held_session(chat).unwrap(),
        HeldSession::default()
    );
}

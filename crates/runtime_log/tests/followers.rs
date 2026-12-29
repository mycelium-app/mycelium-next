mod support;

use std::{
    pin::pin,
    task::{Context, Poll, Waker},
};

use runtime_log::Change;
use runtime_protocol::{command::FollowFrom, log::Entry};
use support::*;

#[tokio::test]
async fn a_follower_hears_of_entries_it_has_not_seen() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let mut follower = test.log.follow(chat).unwrap();
    let page = test.log.read(chat, FollowFrom::Start, 10).unwrap();

    assert_eq!(follower.changed(None).await, Change::Entries);
    let seen = page.end();
    let entries = test.append(chat, &[text_chunk("a"), text_chunk("b")]);

    assert_eq!(follower.changed(seen).await, Change::Entries);
    assert_eq!(
        follower.changed(Some(entries[0].mark())).await,
        Change::Entries
    );
}

#[test]
fn a_follower_that_has_everything_waits() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let other = test.new_chat();
    let mut follower = test.log.follow(chat).unwrap();
    let entries = test.append(chat, &[text_chunk("a")]);
    test.append(other, &[text_chunk("elsewhere")]);

    let changed = pin!(follower.changed(entries.last().map(Entry::mark)));

    let polled = changed.poll(&mut Context::from_waker(Waker::noop()));
    assert_eq!(polled, Poll::Pending);
}

#[test]
fn a_waiting_follower_is_woken_by_another_thread() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let mut follower = test.log.follow(chat).unwrap();
    let mut seen = test.log.read(chat, FollowFrom::Start, 10).unwrap().end();
    let (is_waiting, wait) = std::sync::mpsc::channel();

    std::thread::scope(|scope| {
        scope.spawn(|| {
            for () in wait {
                test.append(chat, &[text_chunk("a")]);
            }
        });
        for _ in 0..20 {
            let mut changed = pin!(follower.changed(seen));
            let polled = changed
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            assert_eq!(polled, Poll::Pending);
            is_waiting.send(()).unwrap();
            let changed = tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(changed);
            assert_eq!(changed, Change::Entries);
            seen = test
                .log
                .read(chat, seen.map_or(FollowFrom::Start, FollowFrom::After), 3)
                .unwrap()
                .end();
        }

        drop(is_waiting);
    });

    assert_eq!(seen.unwrap().position.0, 21);
}

#[tokio::test]
async fn a_follower_hears_that_the_chat_was_deleted() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let mut follower = test.log.follow(chat).unwrap();
    let seen = test.log.read(chat, FollowFrom::Start, 10).unwrap().end();

    test.log.delete_chat(chat).unwrap();
    test.log
        .create_chat(chat, runtime_protocol::id::Term::FIRST, NOW, &created(&[]))
        .unwrap();

    assert_eq!(follower.changed(seen).await, Change::Deleted);
    assert_eq!(follower.changed(seen).await, Change::Deleted);
}

#[tokio::test]
async fn a_follower_hears_that_the_log_was_closed() {
    let test = TestLog::new();
    let chat = test.new_chat();
    let mut follower = test.log.follow(chat).unwrap();
    let seen = test.log.read(chat, FollowFrom::Start, 10).unwrap().end();

    drop(test);

    assert_eq!(follower.changed(seen).await, Change::Closed);
}

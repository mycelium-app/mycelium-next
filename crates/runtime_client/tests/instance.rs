#![allow(clippy::unwrap_used)]

use std::thread;

use runtime_client::instance;

#[test]
fn a_second_start_hands_its_arguments_to_the_first() {
    let folder = tempfile::tempdir().unwrap();
    let mut first = instance::open(folder.path(), "chats", &[]).unwrap();
    let arguments = ["--chat".to_owned(), "a chat".to_owned()];

    assert!(instance::open(folder.path(), "chats", &arguments).is_none());

    assert_eq!(first.started.blocking_recv().unwrap(), arguments);
}

#[test]
fn only_one_of_several_starts_at_once_opens_a_window() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path();

    let opened: Vec<_> = thread::scope(|scope| {
        let starts: Vec<_> = (0..4)
            .map(|start| scope.spawn(move || instance::open(path, "chats", &[start.to_string()])))
            .collect();
        starts
            .into_iter()
            .filter_map(|start| start.join().unwrap())
            .collect()
    });

    let [mut only] = <[_; 1]>::try_from(opened).ok().unwrap();
    for _ in 0..3 {
        assert_eq!(only.started.blocking_recv().unwrap().len(), 1);
    }
}

#[test]
fn a_start_is_not_lost_if_the_first_no_longer_takes_it() {
    let folder = tempfile::tempdir().unwrap();
    let mut closing = instance::open(folder.path(), "chats", &[]).unwrap();
    closing.started.close();
    let arguments = ["--chat".to_owned(), "a chat".to_owned()];

    assert!(instance::open(folder.path(), "chats", &arguments).is_some());
}

#[test]
fn each_app_is_the_only_one_of_its_own() {
    let folder = tempfile::tempdir().unwrap();
    let mut chats = instance::open(folder.path(), "chats", &[]).unwrap();

    assert!(instance::open(folder.path(), "swarm", &[]).is_some());
    assert!(chats.started.try_recv().is_err());
}

#[test]
fn the_app_can_start_again_after_it_was_closed() {
    let folder = tempfile::tempdir().unwrap();
    drop(instance::open(folder.path(), "chats", &[]).unwrap());

    let mut again = instance::open(folder.path(), "chats", &[]).unwrap();
    assert!(instance::open(folder.path(), "chats", &[]).is_none());
    assert!(again.started.blocking_recv().is_some());
}

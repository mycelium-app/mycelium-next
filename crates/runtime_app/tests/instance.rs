#![allow(clippy::unwrap_used)]

use runtime_app::instance;

#[test]
fn a_second_start_hands_its_arguments_to_the_first() {
    let folder = tempfile::tempdir().unwrap();
    let mut first = instance::open(folder.path(), &[]).unwrap().unwrap();
    let arguments = ["sign-in".to_owned(), "a login".to_owned()];

    assert!(instance::open(folder.path(), &arguments).unwrap().is_none());

    assert_eq!(first.started.blocking_recv().unwrap(), arguments);
}

#[test]
fn the_app_can_start_again_after_it_was_closed() {
    let folder = tempfile::tempdir().unwrap();
    drop(instance::open(folder.path(), &[]).unwrap().unwrap());

    assert!(instance::open(folder.path(), &[]).unwrap().is_some());
}

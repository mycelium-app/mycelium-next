#![allow(clippy::unwrap_used)]

use std::{
    fs::{self, Permissions},
    io::Write,
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

use runtime_arbiter::{Folder, FolderError, Joined};
use tempfile::TempDir;

fn arbiter(folder: &TempDir, arguments: &[&str], input: &str) -> (bool, String) {
    let mut program = Command::new(env!("CARGO_BIN_EXE_runtime_arbiter"))
        .arg("--folder")
        .arg(folder.path().join("arbiter"))
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = program.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);

    let output = program.wait_with_output().unwrap();
    let errors = String::from_utf8(output.stderr).unwrap();
    (output.status.success(), errors)
}

#[test]
fn it_says_what_to_do_first() {
    let folder = TempDir::new().unwrap();

    let (ran, not_joined) = arbiter(&folder, &["run"], "");
    let (joined, bad_code) = arbiter(&folder, &["join"], "nonsense\n");

    assert!(!ran && not_joined.contains("Use the command join first"));
    assert!(!joined && bad_code.contains("the code is not complete"));
}

#[test]
fn it_does_not_take_the_join_code_as_an_argument() {
    let folder = TempDir::new().unwrap();

    let (joined, errors) = arbiter(&folder, &["join", "nonsense"], "");

    assert!(!joined && errors.contains("unexpected argument"));
}

#[test]
fn the_folder_keeps_the_key_and_the_network_to_itself() {
    let parent = TempDir::new().unwrap();
    let path = parent.path().join("arbiter");
    let folder = Folder::open(&path).unwrap();
    let machine = folder.secret().unwrap().machine();
    let joined = Joined {
        machine: machine.clone(),
        relays: vec!["https://relay.example.com/".parse().unwrap()],
        told_relays: None,
    };
    assert_eq!(folder.joined().unwrap(), None);
    folder.save_joined(&joined).unwrap();

    let again = Folder::open(&path).unwrap();
    assert_eq!(again.secret().unwrap().machine(), machine);
    assert_eq!(again.joined().unwrap(), Some(joined));
    for kept in [path.clone(), path.join("key"), path.join("joined.json")] {
        let mode = fs::metadata(kept).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

#[test]
fn a_folder_that_others_can_open_is_refused_and_left_as_it_is() {
    let folder = TempDir::new().unwrap();
    fs::set_permissions(folder.path(), Permissions::from_mode(0o755)).unwrap();

    let opened = Folder::open(folder.path());

    assert!(matches!(opened, Err(FolderError::OpenToOthers)));
    let mode = fs::metadata(folder.path()).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
}

#[test]
fn a_lost_key_is_not_replaced_after_joining() {
    let parent = TempDir::new().unwrap();
    let path = parent.path().join("arbiter");
    let folder = Folder::open(&path).unwrap();
    let machine = folder.secret().unwrap().machine();
    folder
        .save_joined(&Joined {
            machine,
            relays: Vec::new(),
            told_relays: None,
        })
        .unwrap();
    fs::remove_file(path.join("key")).unwrap();

    assert!(matches!(folder.secret(), Err(FolderError::MissingKey)));
}

#![allow(clippy::unwrap_used)]

use std::fs;

use swarm_server::files::{list, read};

#[tokio::test]
async fn folders_come_first_and_text_can_be_read() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("notes")).unwrap();
    fs::write(root.path().join("notes/orion.md"), "74%").unwrap();
    fs::write(root.path().join("a.bin"), [0xff, 0xfe]).unwrap();

    let files = list(root.path(), "").await.unwrap();
    let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(names, ["notes", "a.bin"]);
    let text = read(root.path(), "notes/orion.md").await.unwrap();
    assert_eq!(text.as_deref(), Some("74%"));
    assert_eq!(read(root.path(), "a.bin").await.unwrap(), None);
}

#[tokio::test]
async fn nothing_outside_the_folder_is_shown() {
    let outside = tempfile::tempdir().unwrap();
    fs::write(outside.path().join("secret"), "value").unwrap();
    let root = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();

    assert!(read(root.path(), "link/secret").await.is_err());
    assert!(list(root.path(), "link").await.is_err());
    assert!(list(root.path(), "..").await.is_err());
    let absolute = outside.path().join("secret");
    assert!(read(root.path(), absolute.to_str().unwrap()).await.is_err());
}

#[tokio::test]
async fn a_pipe_is_not_waited_for() {
    let root = tempfile::tempdir().unwrap();
    let pipe = root.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    assert_eq!(read(root.path(), "pipe").await.unwrap(), None);
}

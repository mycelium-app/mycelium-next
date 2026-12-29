#![allow(clippy::unwrap_used)]

use std::{fs, path::Path, process::Command};

use runtime_client::app::testing::pretend;
use runtime_protocol::{
    id::{AppId, ChatId},
    settings::Role,
};
use swarm_protocol::TAG;
use swarm_server::pushes::heads;

fn git(folder: &Path, arguments: &[&str]) {
    let mut git = Command::new("git");
    git.args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(arguments)
        .current_dir(folder);
    let ended = git.output().unwrap();
    assert!(ended.status.success(), "git {arguments:?}: {ended:?}");
}

#[tokio::test]
async fn the_branches_of_origin_with_the_prefix_are_seen() {
    let folder = tempfile::tempdir().unwrap();
    let (origin, work) = (folder.path().join("origin"), folder.path().join("work"));
    fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "--initial-branch=main"]);
    git(&origin, &["commit", "--allow-empty", "--message=First"]);
    git(&origin, &["branch", "release/2.4"]);
    git(folder.path(), &["clone", "origin", "work"]);

    let app = AppId::new(TAG);
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, _events) = runtime.start_server(&app, &atlas);
    let chat = ChatId::generate();
    assert_eq!(heads(&server, chat, "release/").await, None);

    runtime.set_folder(chat, &atlas, &work);
    let seen = heads(&server, chat, "release/").await.unwrap();
    assert_eq!(seen.keys().collect::<Vec<_>>(), ["release/2.4"]);

    fs::remove_dir_all(&origin).unwrap();
    assert_eq!(heads(&server, chat, "release/").await, None);
}

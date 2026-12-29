#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs::{self, File, Permissions},
    io::Read,
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::Path,
};

use runtime_sandbox::DesktopLaunch;
use rustix::fs::{CWD, Mode, mkfifoat};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;

fn script(path: &Path, content: &str) {
    fs::write(path, format!("#!/bin/sh\n{content}\n")).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
}

/// Its `sway` is a script around another process and never gets ready. It holds `runs` open
/// for as long as it lives.
fn launch(folder: &TempDir) -> DesktopLaunch {
    let path = |name: &str| folder.path().join(name);
    for name in ["runs", "never"] {
        mkfifoat(CWD, path(name), Mode::RUSR | Mode::WUSR).unwrap();
    }

    let (runs, never) = (path("runs"), path("never"));
    script(
        &path("sway"),
        &format!(
            "exec 3>'{}' 4<>'{}'\n(read -r line <&4)\nexit 0",
            runs.display(),
            never.display()
        ),
    );

    DesktopLaunch {
        sandbox: env!("CARGO_BIN_EXE_runtime_sandbox").into(),
        bubblewrap: None,
        display: path("display"),
        sway: path("sway"),
        wayvnc: path("sway"),
    }
}

#[tokio::test]
async fn giving_up_during_the_start_ends_the_compositor() {
    let folder = tempfile::tempdir().unwrap();
    let desktop = launch(&folder);
    let (runs, display) = (folder.path().join("runs"), desktop.display.clone());
    let mut starting = tokio::spawn(async move { desktop.launch().await.map(|_| ()) });
    let opened = runs.clone();
    let opened = tokio::task::spawn_blocking(move || File::open(opened).unwrap());
    let mut runs = tokio::select! {
        opened = opened => opened.unwrap(),
        failed = &mut starting => {
            File::options().write(true).open(runs).unwrap();
            panic!("{failed:?}");
        }
    };
    assert!(display.exists());

    starting.abort();
    let ended = tokio::task::spawn_blocking(move || runs.read_to_end(&mut Vec::new()));

    assert_eq!(ended.await.unwrap().unwrap(), 0);
    assert!(starting.await.unwrap_err().is_cancelled());
    assert!(!display.exists());
}

#[tokio::test]
async fn a_desktop_that_does_not_start_says_so_and_leaves_no_socket() {
    let folder = tempfile::tempdir().unwrap();
    let desktop = launch(&folder);
    script(&desktop.sway, "exit 1");

    let failed = desktop.launch().await.err().unwrap();

    assert_eq!(failed.to_string(), "sway did not start: it ended");
    assert!(!desktop.display.exists());
}

#[tokio::test]
async fn a_socket_that_a_killed_server_left_does_not_stop_the_next_desktop() {
    let folder = tempfile::tempdir().unwrap();
    let desktop = launch(&folder);
    script(&desktop.sway, "exit 1");
    drop(UnixListener::bind(&desktop.display).unwrap());

    let failed = desktop.launch().await.err().unwrap();

    assert_eq!(failed.to_string(), "sway did not start: it ended");
}

/// Needs `sway` and `wayvnc` on the path, and uses `bubblewrap` if `BUBBLEWRAP` names it.
#[tokio::test]
#[ignore = "needs sway and wayvnc"]
async fn a_real_desktop_gives_its_screen_and_ends_with_the_guard() {
    let folder = tempfile::tempdir().unwrap();
    let desktop = DesktopLaunch {
        bubblewrap: std::env::var_os("BUBBLEWRAP").map(Into::into),
        sway: support::program("sway").unwrap(),
        wayvnc: support::program("wayvnc").unwrap(),
        ..launch(&folder)
    };

    let (mut screen, guard) = desktop.launch().await.unwrap();
    let mut greeting = [0; 4];
    screen.read_exact(&mut greeting).await.unwrap();
    assert_eq!(&greeting, b"RFB ");
    assert!(desktop.display.exists());

    drop(guard);
    let mut rest = Vec::new();
    screen.read_to_end(&mut rest).await.unwrap();
    assert!(!desktop.display.exists());
}

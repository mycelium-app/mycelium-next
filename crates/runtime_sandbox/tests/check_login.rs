//! `check-login` says whether a login can be read, and never what it is.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs::{self, Permissions},
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

use serde_json::{Value, json};
use support::token_login;

const TOKEN: &str = "ghp_0123456789madeup";

/// Whether it can be read, and what the check wrote.
fn check(login: &Value) -> (bool, String) {
    let path = std::env::var("PATH").unwrap();

    check_in(Path::new("/"), &path, login)
}

fn check_in(folder: &Path, path: &str, login: &Value) -> (bool, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"))
        .arg("check-login")
        .current_dir(folder)
        .env_clear()
        .env("PATH", path)
        .env("SET", TOKEN)
        .env("EMPTY", "")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    input.write_all(login.to_string().as_bytes()).unwrap();
    drop(input);
    let output = child.wait_with_output().unwrap();
    let text = [output.stdout, output.stderr].concat();

    (
        output.status.success(),
        String::from_utf8(text).unwrap().trim().to_owned(),
    )
}

#[test]
fn a_login_that_can_be_read_is_found_and_not_shown() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("token");
    fs::write(&file, TOKEN).unwrap();
    let sources = [
        json!({ "file": file }),
        json!({ "variable": "SET" }),
        json!({ "command": ["echo", TOKEN] }),
        json!({ "command": ["sh", "-c", "sleep 60 & echo made-up"] }),
    ];

    for source in sources {
        assert_eq!(check(&token_login(source)), (true, String::new()));
    }
}

#[test]
fn a_login_that_cannot_be_read_says_what_to_do() {
    let noisy = format!("echo {TOKEN}; echo {TOKEN} >&2; exit 1");
    let cases = [
        (
            token_login(json!({ "file": "/nowhere/token" })),
            "The file /nowhere/token is empty or cannot be opened",
        ),
        (
            token_login(json!({ "file": "/" })),
            "The file / is empty or cannot be opened",
        ),
        (
            token_login(json!({ "variable": "UNSET" })),
            "The variable UNSET is empty or not set",
        ),
        (
            token_login(json!({ "command": ["sh", "-c", noisy] })),
            "The program that prints the token failed",
        ),
        (
            token_login(json!({ "command": ["echo"] })),
            "printed no token",
        ),
        (
            token_login(json!({ "command": ["/nowhere/program"] })),
            "The program that prints the token failed",
        ),
        (
            token_login(json!({ "variable": "EMPTY" })),
            "The variable EMPTY is empty or not set",
        ),
        (
            json!({ "token": { "source": TOKEN } }),
            "this is not a login",
        ),
        (json!("key_agent"), "No SSH key agent is running"),
    ];

    for (login, expected) in cases {
        let (found, output) = check(&login);
        assert!(!found, "{output}");
        assert!(output.contains(expected), "{output}");
        assert!(!output.contains(TOKEN), "{output}");
        assert_eq!(output.lines().count(), 1, "{output}");
    }
}

#[test]
fn a_program_that_prints_no_token_in_time_is_ended() {
    let folder = tempfile::tempdir().unwrap();
    let started = folder.path().join("started");
    let script = format!("echo $$ > '{}'; sleep 60; echo made-up", started.display());

    let (found, output) = check(&token_login(json!({ "command": ["sh", "-c", script] })));

    assert!(!found, "{output}");
    assert!(
        output.contains("did not print a token within 10 seconds"),
        "{output}"
    );
    let process = fs::read_to_string(started).unwrap();
    assert!(!Path::new("/proc").join(process.trim()).exists());
}

#[test]
fn only_the_program_of_a_login_is_looked_up_in_the_path() {
    let folder = tempfile::tempdir().unwrap();
    let ran = folder.path().join("ran");
    let planted = folder.path().join("timeout");
    fs::write(&planted, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
    fs::set_permissions(&planted, Permissions::from_mode(0o755)).unwrap();
    let usual = std::env::var("PATH").unwrap();
    let path = format!("{}:{usual}", folder.path().display());

    let login = token_login(json!({ "command": ["echo", "made-up"] }));
    let checked = check_in(Path::new("/"), &path, &login);

    assert!(!ran.exists());
    assert_eq!(checked, (true, String::new()));
}

#[test]
fn a_login_program_loads_nothing_from_the_folder_of_the_check() {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("planted"), "exit 1").unwrap();
    let path = std::env::var("PATH").unwrap();
    let script = "if [ -e planted ]; then . ./planted; fi; echo made-up";

    let login = token_login(json!({ "command": ["sh", "-c", script] }));

    assert_eq!(
        check_in(folder.path(), &path, &login),
        (true, String::new())
    );
}

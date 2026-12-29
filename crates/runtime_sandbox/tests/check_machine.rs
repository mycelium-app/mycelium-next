//! `check-machine` says what this machine cannot enforce, by starting a chat with it.
#![allow(clippy::unwrap_used)]

use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::Value;

/// A program that stands in for `nono` or `bwrap`, and runs `script`.
fn program(folder: &Path, name: &str, script: &str) -> PathBuf {
    let program = folder.join(name);
    let text =
        format!("#!/bin/sh\n[ \"$1\" = --version ] && echo 'nono 0.84.0' && exit\n{script}\n");
    fs::write(&program, text).unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();

    program
}

fn check(nono: &Path, bubblewrap: Option<&Path>) -> Value {
    let output = try_to_check(nono, bubblewrap);
    assert!(output.status.success());

    serde_json::from_slice(&output.stdout).unwrap()
}

fn try_to_check(nono: &Path, bubblewrap: Option<&Path>) -> Output {
    let mut check = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"));
    check.arg("check-machine").arg("--nono").arg(nono);
    if let Some(bubblewrap) = bubblewrap {
        check.arg("--bubblewrap").arg(bubblewrap);
    }

    check.output().unwrap()
}

#[test]
fn a_machine_without_a_user_session_is_told_that_limits_need_one() {
    let folder = tempfile::tempdir().unwrap();
    let refuses = "case \" $* \" in *' --memory '*|*' --max-processes '*) exit 1;; esac";
    let nono = program(folder.path(), "nono", refuses);

    let refused = check(&nono, None);

    let limits = refused["limits"].as_str().unwrap();
    assert!(limits.contains("systemd user service"), "{limits}");
}

#[test]
fn a_machine_that_starts_a_chat_with_limits_has_nothing_to_say_about_them() {
    let folder = tempfile::tempdir().unwrap();
    let nono = program(folder.path(), "nono", "exit 0");

    assert_eq!(check(&nono, None)["limits"], Value::Null);
}

#[test]
fn missing_and_refused_namespaces_are_told_apart() {
    let folder = tempfile::tempdir().unwrap();
    let nono = program(folder.path(), "nono", "exit 0");
    let bubblewrap = program(folder.path(), "bwrap", "exit 1");

    let missing = check(&nono, None);
    let refused = check(&nono, Some(&bubblewrap));

    let missing = missing["namespaces"].as_str().unwrap();
    let refused = refused["namespaces"].as_str().unwrap();
    assert!(missing.contains("Install bubblewrap"), "{missing}");
    assert!(refused.contains("Allow user namespaces"), "{refused}");
}

#[test]
fn a_machine_that_was_too_busy_to_tell_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    let nono = program(folder.path(), "nono", "exit 0");
    let bubblewrap = program(folder.path(), "bwrap", "exit 75");

    let output = try_to_check(&nono, Some(&bubblewrap));

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn a_start_that_fails_once_is_not_a_refusal() {
    let folder = tempfile::tempdir().unwrap();
    let nono = program(folder.path(), "nono", "exit 0");
    let fails_once = "[ -e \"$0.tried\" ] || { : > \"$0.tried\"; exit 1; }";
    let bubblewrap = program(folder.path(), "bwrap", fails_once);

    assert_eq!(check(&nono, Some(&bubblewrap))["namespaces"], Value::Null);
}

#[test]
fn a_machine_that_starts_no_chat_at_all_gets_no_answer() {
    let folder = tempfile::tempdir().unwrap();
    let nono = program(folder.path(), "nono", "exit 1");

    let output = try_to_check(&nono, None);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

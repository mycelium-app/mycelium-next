//! What `bubblewrap` is asked for. A program stands in for it here, because many
//! machines refuse namespaces. `nix/trials` tries the real one.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
};

use serde_json::{Value, json};
use support::{Chat, isolated, policy};

/// Writes down what it was asked for, and starts nothing.
const STANDS_IN: &str = r#"#!/bin/sh
printf '%s\n' "$@" "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" > "$0.asked"
exit 1
"#;

fn with_bubblewrap(chat: &mut Chat) -> String {
    let tools = chat.path("tools");
    fs::create_dir(&tools).unwrap();
    let program = tools.join("bwrap");
    fs::write(&program, STANDS_IN).unwrap();
    fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
    chat.settings["bubblewrap"] = json!(program);

    format!("{}.asked", program.display())
}

#[test]
fn a_chat_changes_only_what_its_policy_opens() {
    let mut chat = Chat::new(&isolated());
    let asked = with_bubblewrap(&mut chat);
    let folder = chat.path("chat").display().to_string();

    chat.run("/bin/true", &[]);

    let asked = fs::read_to_string(asked).unwrap();
    assert!(asked.starts_with("--ro-bind\n/\n/\n"), "{asked}");
    assert!(asked.contains(&format!("--bind-try\n{folder}\n{folder}\n")));
    assert!(!asked.contains("outside"), "{asked}");
    assert!(asked.contains("--unshare-pid\n--proc\n/proc\n"), "{asked}");
}

/// `nono` starts no agent in a terminal if it cannot leave a link there.
#[test]
fn nono_can_change_the_folder_for_its_terminals_and_the_agent_keeps_its_own() {
    let chosen = json!({ "environment": { "chosen": ["XDG_RUNTIME_DIR"] } });
    let mut chat = Chat::new(&policy(chosen));
    let asked = with_bubblewrap(&mut chat);

    let mut command = chat.command("/bin/true", &[]);
    command
        .env("XDG_RUNTIME_DIR", "/run/user/1000")
        .output()
        .unwrap();

    let asked = fs::read_to_string(asked).unwrap();
    assert!(asked.contains("--dev-bind\n/dev\n/dev\n"), "{asked}");
    assert!(asked.ends_with("\nXDG_RUNTIME_DIR=/dev/shm\n"), "{asked}");
    let private = chat.settings["private_folder"].as_str().unwrap();
    let profile = fs::read(format!("{private}/profile.json")).unwrap();
    let profile: Value = serde_json::from_slice(&profile).unwrap();
    let given = &profile["environment"]["set_vars"]["XDG_RUNTIME_DIR"];
    assert_eq!(given, "/run/user/1000");
}

#[test]
fn runtimes_own_files_stay_as_they_are_with_the_whole_machine_open() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    let asked = with_bubblewrap(&mut chat);
    let hidden = chat.path("server").display().to_string();

    chat.run("/bin/true", &[]);

    let asked = fs::read_to_string(asked).unwrap();
    assert!(asked.starts_with("--bind\n/\n/\n"), "{asked}");
    assert!(asked.contains(&format!("--ro-bind-try\n{hidden}\n{hidden}\n")));
}

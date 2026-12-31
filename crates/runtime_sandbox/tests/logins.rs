//! An agent works with its account without ever holding the login.
#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, process::Command};

use serde_json::json;
use support::{Chat, command, isolated, policy, token_login};

const TOKEN: &str = "ghp_0123456789madeup";

#[test]
fn an_agent_gets_a_placeholder_for_its_login() {
    let mut chat = Chat::new(&isolated());
    let file = chat.path("server/token");
    fs::write(&file, TOKEN).unwrap();
    let login = token_login(json!({ "command": ["/bin/cat", file] }));
    let mut other = login["token"].clone();
    other["variable"] = json!("OTHER_TOKEN");
    other["address"] = json!("https://other.invalid");
    chat.settings["harness"]["logins"] = json!([login["token"], other]);

    let seen = chat.shell(&format!(
        "echo one=${{#SERVICE_TOKEN}} two=${{#OTHER_TOKEN}}; env; cat {}",
        file.display()
    ));

    assert!(seen.contains("one="), "{seen}");
    assert!(!seen.contains("one=0 "), "it has a placeholder");
    assert!(!seen.contains("two=0\n"), "it has one for each login");
    assert!(!seen.contains(TOKEN), "it never has the login");
}

#[test]
fn git_trusts_more_authorities_beside_those_for_a_login() {
    let mut chat = Chat::new(&isolated());
    let certificate = chat.path("server/git.pem");
    fs::write(&certificate, "made-up authority\n").unwrap();
    let login = token_login(json!({ "command": ["/bin/echo", TOKEN] }));
    chat.settings["harness"]["logins"] = json!([login["token"]]);
    let script = r#"cat "$GIT_SSL_CAINFO"; echo; cat "$SSL_CERT_FILE""#;
    let before = chat.shell(r#"cat "$GIT_SSL_CAINFO""#);
    chat.settings["harness"]["git_certificates"] = json!([certificate]);

    let seen = chat.shell(script);

    let count = |text: &str| text.matches("BEGIN CERTIFICATE").count();
    let (git, others) = seen.split_once("made-up authority").unwrap();
    assert!(count(&before) > 0, "{before}");
    assert_eq!(count(git), count(&before));
    assert_eq!(count(others), count(&before));
    assert!(!others.contains("made-up authority"));
}

#[test]
fn git_uses_its_own_settings_where_nothing_names_its_authorities() {
    let mut chat = Chat::new(&isolated());
    let certificate = chat.path("server/git.pem");
    fs::write(&certificate, "made-up authority\n").unwrap();
    chat.settings["harness"]["git_certificates"] = json!([certificate]);

    let seen = chat.shell("echo is=${GIT_SSL_CAINFO:-unset}");

    assert_eq!(seen, "is=unset\n");
}

#[test]
fn a_login_is_not_read_before_the_agent_needs_it() {
    let mut chat = Chat::new(&isolated());
    let read = chat.path("outside/read");
    let login = token_login(json!({ "command": ["/usr/bin/touch", read] }));
    chat.settings["harness"]["logins"] = json!([login["token"]]);

    let output = chat.run("/bin/echo", &["started"]);

    assert_eq!(output.stdout, b"started\n");
    assert!(!read.exists());
}

#[test]
fn a_program_that_prints_a_login_does_not_see_the_variables_of_an_app() {
    let given = ("MYCELIUM_RUNTIME_GIVEN_FROM_APP", "made-up secret");
    let mut chat = Chat::new(&policy(json!({})));
    let seen = chat.path("outside/seen");
    let script = format!("env > {}; echo {TOKEN}", seen.display());
    let login = token_login(json!({ "command": ["/bin/sh", "-c", script] }));
    chat.settings["policy"]["commands"] = json!({ "env": command(json!({ "login": login })) });

    let started = chat
        .command("/bin/echo", &["started"])
        .envs([given])
        .output();
    let asked = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"))
        .args(["read-login", "--set=HOME=/home/sam", "--", "/usr/bin/env"])
        .env_clear()
        .envs([given])
        .output();

    assert_eq!(started.unwrap().stdout, b"started\n");
    let seen = fs::read_to_string(seen).unwrap();
    let asked = String::from_utf8(asked.unwrap().stdout).unwrap();
    assert!(seen.contains("PATH="), "{seen}");
    assert!(asked.contains("HOME=/home/sam"), "{asked}");
    assert!(!seen.contains("made-up secret"), "{seen}");
    assert!(!asked.contains("made-up secret"), "{asked}");
}

#[test]
fn a_program_that_prints_a_login_has_the_persons_temporary_folder() {
    let mut chat = Chat::new(&isolated());
    let seen = chat.path("outside/seen");
    let script = format!("echo ${{TMPDIR-none}} > {}; echo {TOKEN}", seen.display());
    let login = token_login(json!({ "command": ["/bin/sh", "-c", script] }));
    chat.settings["harness"]["logins"] = json!([login["token"]]);
    let temporary = chat.path("outside");
    let request = "curl -s --noproxy '*' -H \"Authorization: Bearer $SERVICE_TOKEN\" \
                   \"$LOGIN_0_BASE_URL/x\"";

    let mut asking = chat.command("/bin/sh", &["-c", request]);
    asking.output().unwrap();
    let without = fs::read_to_string(&seen).unwrap();
    asking.env("TMPDIR", &temporary).output().unwrap();
    let with = fs::read_to_string(&seen).unwrap();

    assert_eq!(without, "none\n");
    assert_eq!(with, format!("{}\n", temporary.display()));
}

//! Finding out whether an agent can be used, with agents that only know the answers.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{
    fs::{self, File},
    io::Read,
    path::Path,
    process::Command,
    time::Duration,
};

use common::{plain, program};
use runtime_harness::{
    harness::Harness,
    inspect::{inspect, inspect_with_usage, offered_models},
    spec::Spec,
};
use runtime_protocol::{
    command::{HarnessState, HarnessSummary},
    id::Timestamp,
    settings::Percent,
    usage::UsageWindow,
};
use serde_json::{Value, json};
use tokio::{task::spawn_blocking, time::timeout};

const LOCATION: &str = "claude agent";

/// The agent gives one line of `answers` for each line it reads. They are in its
/// folder, or in that of its login. If there is a pipe for a helper, it only starts that.
const SCRIPT: &str = r#"[ -p helper ] && { sleep 60 >helper & wait; }
[ -e "$CLAUDE_CONFIG_DIR/answers" ] && cd "$CLAUDE_CONFIG_DIR"
while read -r answer <&3; do
    read -r question
    printf '%s\n' "$answer"
done 3<answers"#;

async fn ask(answers: &[Value]) -> HarnessSummary {
    let root = tempfile::tempdir().unwrap();
    write_answers(root.path(), answers);
    inspect(&claude(root.path())).await
}

fn claude(folder: &Path) -> Spec {
    Spec {
        program: Some(program(LOCATION, SCRIPT).to_owned()),
        ..plain(Harness::ClaudeCode, folder)
    }
}

fn write_answers(folder: &Path, answers: &[Value]) {
    let lines: Vec<String> = answers.iter().map(Value::to_string).collect();
    fs::write(folder.join("answers"), lines.join("\n") + "\n").unwrap();
}

fn greeting() -> Value {
    json!({ "jsonrpc": "2.0", "id": "initialize", "result": {
        "protocolVersion": 2,
        "info": { "name": "agent", "version": "1" },
        "capabilities": { "auth": { "status": {} }, "session": { "options": {} } },
    }})
}

fn signed_in(state: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": "auth/status", "result": { "state": state } })
}

#[tokio::test]
async fn a_signed_in_agent_lists_its_models() {
    let options = json!({ "jsonrpc": "2.0", "id": "session/options", "result": {
        "configOptions": [{
            "configId": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "large", "options": [
                { "value": "large", "name": "Large" }, { "value": "small", "name": "Small" },
            ],
        }],
        "availableCommands": [],
    }});
    let summary = ask(&[greeting(), signed_in("authenticated"), options]).await;

    assert_eq!(summary.state, HarnessState::Ready);
    let names: Vec<&str> = summary.models.iter().map(|it| it.name.as_str()).collect();
    assert_eq!(names, ["Large", "Small"]);
}

#[tokio::test]
async fn an_agent_says_whether_it_takes_images() {
    let mut takes_images = greeting();
    takes_images["result"]["capabilities"]["session"]["prompt"] = json!({ "image": {} });
    for (greeting, expected) in [(takes_images, true), (greeting(), false)] {
        let summary = ask(&[greeting, signed_in("unauthenticated")]).await;
        assert_eq!(summary.takes_images, expected);
    }
}

#[tokio::test]
async fn an_agent_of_version_1_says_whether_it_takes_images() {
    for takes_images in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let greeting = json!({ "jsonrpc": "2.0", "id": "initialize", "result": {
            "protocolVersion": 1,
            "agentCapabilities": { "promptCapabilities": { "image": takes_images } },
        }});
        write_answers(root.path(), &[greeting]);
        let vibe = Spec {
            program: Some(program(LOCATION, SCRIPT).to_owned()),
            ..plain(Harness::Vibe, root.path())
        };
        assert_eq!(inspect(&vibe).await.takes_images, takes_images);
    }
}

#[tokio::test]
async fn vibe_says_how_much_of_its_plan_is_used() {
    let budget = json!({
        "usagePercentage": 42.5, "resetAt": "2027-01-01T00:00:00Z", "paygEnabled": false,
        "windows": [{ "name": "week", "usagePercentage": 130.0, "resetsAt": null }],
    });
    let month = UsageWindow {
        name: "vibe/month".to_owned(),
        label: Some("Monthly limit".to_owned()),
        length_ms: None,
        model: None,
        used: Percent(4250),
        resets_at: Some(Timestamp(1_798_761_600_000)),
    };
    let week = UsageWindow {
        name: "vibe/week".to_owned(),
        label: None,
        length_ms: Some(7 * 24 * 60 * 60 * 1000),
        model: None,
        used: Percent::whole(100),
        resets_at: None,
    };
    for (budget, expected) in [(budget, Some(vec![month, week])), (Value::Null, None)] {
        let root = tempfile::tempdir().unwrap();
        let answers = [
            json!({ "jsonrpc": "2.0", "id": "initialize", "result": {
                "protocolVersion": 1, "agentCapabilities": {},
            }}),
            json!({ "jsonrpc": "2.0", "id": "session/new", "result": { "sessionId": "s1" } }),
            json!({ "jsonrpc": "2.0", "id": "_account/read", "result": {
                "status": "ready", "budget": budget,
            }}),
        ];
        write_answers(root.path(), &answers);
        let vibe = Spec {
            program: Some(program(LOCATION, SCRIPT).to_owned()),
            ..plain(Harness::Vibe, root.path())
        };
        let (summary, usage) = inspect_with_usage(&vibe).await;
        assert_eq!(summary.state, HarnessState::Ready);
        assert_eq!(usage, expected);
    }
}

#[tokio::test]
async fn each_model_has_its_own_efforts() {
    let options = |model: &str, efforts: &[&str]| {
        let choices = |names: &[&str]| -> Value {
            let choices = names.iter().map(|it| json!({ "value": it, "name": it }));
            choices.collect()
        };
        let mut options = vec![json!({
            "configId": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": model, "options": choices(&["large", "small"]),
        })];
        if !efforts.is_empty() {
            options.push(json!({
                "configId": "effort", "name": "Effort", "category": "thought_level",
                "type": "select", "currentValue": efforts[0], "options": choices(efforts),
            }));
        }
        options
    };
    let session = json!({ "jsonrpc": "2.0", "id": "session/new", "result": {
        "sessionId": "s1", "configOptions": options("small", &[]),
    }});
    let chosen = |model: &str, efforts: &[&str]| {
        json!({ "jsonrpc": "2.0", "id": "session/set_config_option", "result": {
            "configOptions": options(model, efforts),
        }})
    };
    let root = tempfile::tempdir().unwrap();
    write_answers(
        root.path(),
        &[
            greeting(),
            signed_in("authenticated"),
            session,
            chosen("large", &["low", "high"]),
            chosen("small", &[]),
        ],
    );

    let models = offered_models(&claude(root.path())).await.unwrap();
    let efforts: Vec<_> = models
        .iter()
        .map(|it| (it.name.as_str(), it.efforts.join(" ")))
        .collect();
    let expected = [("large", "low high".to_owned()), ("small", String::new())];
    assert_eq!(efforts, expected);
}

#[tokio::test]
async fn a_signed_out_agent_says_how_to_sign_in() {
    let summary = ask(&[greeting(), signed_in("unauthenticated")]).await;

    let HarnessState::SignedOut { command } = summary.state else {
        panic!("signed out: {summary:?}");
    };
    assert!(command.starts_with('\'') && command.contains(LOCATION));
    assert!(command.ends_with("' --cli auth login"), "{command}");
}

#[tokio::test]
async fn each_account_has_its_own_login() {
    let root = tempfile::tempdir().unwrap();
    let (atlas, willow) = (root.path().join("atlas"), root.path().join("willow's"));
    for (login, state) in [(&atlas, "authenticated"), (&willow, "unauthenticated")] {
        fs::create_dir(login).unwrap();
        write_answers(login, &[greeting(), signed_in(state)]);
    }

    let ask = async |login| {
        let login = Some(login);
        let spec = claude(root.path());
        inspect(&Spec { login, ..spec }).await
    };
    assert_eq!(ask(atlas).await.state, HarnessState::Ready);
    let HarnessState::SignedOut { command } = ask(willow).await.state else {
        panic!("signed out");
    };
    assert!(command.starts_with("env CLAUDE_CONFIG_DIR='"), "{command}");
    assert!(command.contains(r"/willow'\''s' "), "{command}");
}

#[tokio::test]
async fn a_sandbox_holds_the_agent_and_its_sign_in() {
    let root = tempfile::tempdir().unwrap();
    let login = root.path().join("willow");
    let inside = root.path().join("inside");
    fs::create_dir(&inside).unwrap();
    write_answers(&inside, &[greeting(), signed_in("unauthenticated")]);
    let sandbox = format!("CLAUDE_CONFIG_DIR={}", inside.display());
    let spec = Spec {
        login: Some(login.clone()),
        wrapper: vec!["/usr/bin/env".into(), sandbox.into()],
        ..claude(root.path())
    };

    let HarnessState::SignedOut { command } = inspect(&spec).await.state else {
        panic!("signed out");
    };
    let start = format!("env CLAUDE_CONFIG_DIR={} /usr/bin/env '", login.display());
    assert!(command.starts_with(&start), "{command}");
    assert!(command.ends_with("' --cli auth login"), "{command}");
    assert!(login.is_dir());
}

#[tokio::test]
async fn nothing_that_an_agent_started_is_left_behind() {
    let root = tempfile::tempdir().unwrap();
    let pipe = root.path().join("helper");
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());

    let spec = claude(root.path());
    let inspection = tokio::spawn(async move { inspect(&spec).await });
    let open = spawn_blocking(move || File::open(pipe).unwrap());
    let mut helper = open.await.unwrap();
    inspection.abort();
    let ended = spawn_blocking(move || helper.read_to_end(&mut Vec::new()));
    let ended = timeout(Duration::from_secs(20), ended).await;
    ended.unwrap().unwrap().unwrap();
}

#[tokio::test]
async fn an_agent_that_refuses_a_session_without_a_login_is_signed_out() {
    let refusal = json!({ "jsonrpc": "2.0", "id": "session/options", "error": {
        "code": -32000, "message": "Sign in first",
    }});
    let unknown = signed_in("unknown");
    let summary = ask(&[
        greeting(),
        unknown.clone(),
        unknown.clone(),
        unknown,
        refusal,
    ])
    .await;

    assert!(matches!(summary.state, HarnessState::SignedOut { .. }));
}

#[tokio::test]
async fn an_agent_that_does_not_know_yet_is_asked_again() {
    let answers = [
        greeting(),
        signed_in("unknown"),
        signed_in("unauthenticated"),
    ];
    let summary = ask(&answers).await;

    assert!(matches!(summary.state, HarnessState::SignedOut { .. }));
}

#[tokio::test]
async fn an_agent_that_is_not_there_says_how_to_get_it() {
    let summary = inspect(&Spec {
        program: Some("/nowhere/codex-acp".into()),
        ..plain(Harness::Codex, Path::new("/"))
    })
    .await;

    let HarnessState::NotInstalled { help } = summary.state else {
        panic!("not installed: {summary:?}");
    };
    assert!(help.contains("/nowhere/codex-acp") && help.contains("Install"));
}

#[tokio::test]
async fn an_agent_that_asks_something_first_is_answered() {
    let question =
        json!({ "jsonrpc": "2.0", "id": 1, "method": "fs/read_text_file", "params": {} });
    let summary = ask(&[question, greeting(), signed_in("unauthenticated")]).await;

    assert!(matches!(summary.state, HarnessState::SignedOut { .. }));
}

#[tokio::test]
async fn free_models_are_listed_by_their_own_names_and_without_the_others() {
    let root = tempfile::tempdir().unwrap();
    let choices = [
        ("opencode/flint-1.1-free", "opencode/Flint 1.1 Free"),
        ("opencode/big-pickle", "opencode/Big Pickle"),
        ("acme/large", "acme/Large"),
    ];
    let choices = choices.map(|(value, name)| json!({ "value": value, "name": name }));
    let greeting = json!({ "jsonrpc": "2.0", "id": "initialize", "result": {
        "protocolVersion": 1, "agentCapabilities": {},
    }});
    let opened = json!({ "jsonrpc": "2.0", "id": "session/new", "result": {
        "sessionId": "s1", "configOptions": [{
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "opencode/big-pickle", "options": choices,
        }],
    }});
    write_answers(root.path(), &[greeting, opened]);
    let spec = Spec {
        program: Some(program(LOCATION, SCRIPT).to_owned()),
        login: Some(root.path().join("free")),
        only_free_models: true,
        ..plain(Harness::OpenCode, root.path())
    };

    let summary = inspect(&spec).await;

    assert_eq!(summary.state, HarnessState::Ready);
    let models = summary.models.iter();
    let models: Vec<_> = models.map(|it| (it.model.as_str(), &*it.name)).collect();
    let free = [
        ("opencode/flint-1.1-free", "Flint 1.1"),
        ("opencode/big-pickle", "Big Pickle"),
    ];
    assert_eq!(models, free);
}

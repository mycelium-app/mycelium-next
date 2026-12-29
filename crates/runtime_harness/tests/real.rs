//! One short turn with each real agent. They use the login that the agent
//! already has on this machine, so they only run when asked for:
//! `cargo test -p runtime_harness --test real -- --ignored claude`.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{path::Path, time::Duration};

use common::{Log, close, in_sandbox, is_ready, is_turn_end, keeper, plain, text};
use runtime_harness::{
    agent::Agents,
    harness::Harness,
    inspect::{inspect, offered_models},
    sign_in::{SignIn, sign_out},
    spec::{Spec, Start},
};
use runtime_protocol::{
    account::SignInEvent,
    command::HarnessState,
    id::{ChatId, ModelId, PromptId},
    log::TurnOutcome,
};
use tokio::time::timeout;

fn in_chosen_sandbox(spec: Spec, root: &Path) -> Spec {
    match std::env::var_os("RUNTIME_SANDBOX") {
        Some(_) => in_sandbox(spec, root, None),
        None => spec,
    }
}

/// Two turns, with a new process for the second. `RUNTIME_TEST_MODEL` picks the model.
/// With `RUNTIME_SANDBOX` set it runs in that sandbox.
async fn remembers_a_word_after_a_restart(harness: Harness) {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("work");
    std::fs::create_dir(&folder).unwrap();
    let agents = Agents::new(keeper(), root.path().join("chats"));
    let chat = ChatId::generate();
    let spec = Spec {
        model: std::env::var("RUNTIME_TEST_MODEL").ok().map(ModelId::new),
        ..plain(harness, &folder)
    };
    let spec = in_chosen_sandbox(spec, root.path());

    let mut log = Log::default();
    let mut agent = agents.start(chat, spec.clone(), None).await.unwrap();
    log.until(&mut agent, is_ready).await;
    let question = "Remember the word heron. Answer only: ok";
    agent.prompt(PromptId::generate(), &text(question));
    log.until(&mut agent, is_turn_end).await;
    assert_eq!(log.last_outcome(), &TurnOutcome::Finished);
    let start = Start::Resume(log.session());
    close(agent, &mut log).await;

    let mut second = Log::default();
    let mut agent = agents
        .start(chat, Spec { start, ..spec }, None)
        .await
        .unwrap();
    second.until(&mut agent, is_ready).await;
    let question = "Which word did I ask you to remember? Answer only the word.";
    agent.prompt(PromptId::generate(), &text(question));
    second.until(&mut agent, is_turn_end).await;
    close(agent, &mut second).await;

    assert_eq!(second.last_outcome(), &TurnOutcome::Finished);
    assert!(
        second.said().to_lowercase().contains("heron"),
        "{}",
        second.said()
    );
}

#[tokio::test]
#[ignore = "uses a real login"]
async fn claude() {
    remembers_a_word_after_a_restart(Harness::ClaudeCode).await;
}

#[tokio::test]
#[ignore = "uses a real login"]
async fn codex() {
    remembers_a_word_after_a_restart(Harness::Codex).await;
}

#[tokio::test]
#[ignore = "uses the network"]
async fn opencode() {
    remembers_a_word_after_a_restart(Harness::OpenCode).await;
}

#[tokio::test]
#[ignore = "uses a real login"]
async fn vibe() {
    remembers_a_word_after_a_restart(Harness::Vibe).await;
}

/// Uses made-up keys only.
#[tokio::test]
#[ignore = "starts the real agent"]
async fn opencode_2_is_signed_out() {
    let root = tempfile::tempdir().unwrap();
    let (work, login) = (root.path().join("work"), root.path().join("login"));
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir_all(login.join("opencode")).unwrap();
    let keys = r#"{"groq":{"type":"api","key":"made-up"},"mistral":{"type":"api","key":"up"}}"#;
    std::fs::write(login.join("opencode/auth.json"), keys).unwrap();
    let spec = Spec {
        login: Some(login),
        ..plain(Harness::OpenCode, &work)
    };
    let spec = in_chosen_sandbox(spec, root.path());
    let sign_in = SignIn::start(&spec).await.unwrap();
    drop(sign_in);
    sign_out(&spec).await.unwrap();
}

/// Starts no turn and needs no login.
#[tokio::test]
#[ignore = "starts the real agents"]
async fn an_empty_login_folder_is_signed_out() {
    let folder = tempfile::tempdir().unwrap();
    for harness in [Harness::ClaudeCode, Harness::Codex, Harness::Vibe] {
        let login = folder.path().join(harness.id());
        std::fs::create_dir(&login).unwrap();
        let work = folder.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let spec = Spec {
            login: Some(login.clone()),
            ..plain(harness, &work)
        };
        let summary = inspect(&in_chosen_sandbox(spec, folder.path())).await;
        let HarnessState::SignedOut { command } = summary.state else {
            panic!("signed out: {summary:?}");
        };
        assert!(command.contains(login.to_str().unwrap()), "{command}");
    }
}

/// Finishes no sign-in, and needs no login. With `RUNTIME_SANDBOX` set it runs in that
/// sandbox.
#[tokio::test]
#[ignore = "asks the providers for a page"]
async fn the_page_to_sign_in_is_found() {
    let root = tempfile::tempdir().unwrap();
    for (harness, has_code) in [
        (Harness::ClaudeCode, false),
        (Harness::Codex, true),
        (Harness::Vibe, true),
    ] {
        let place = root.path().join(harness.id());
        let (work, login) = (place.join("work"), place.join("login"));
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir(&login).unwrap();
        let spec = Spec {
            login: Some(login),
            ..plain(harness, &work)
        };
        let spec = in_chosen_sandbox(spec, &place);
        let mut sign_in = SignIn::start(&spec).await.unwrap();
        let page = async {
            loop {
                match sign_in.next().await {
                    Some(SignInEvent::Page(page)) => return page,
                    Some(SignInEvent::Output(_)) => {}
                    _ => panic!("{} ended", harness.name()),
                }
            }
        };
        let page = timeout(Duration::from_secs(60), page).await;
        let page = page.unwrap_or_else(|_| panic!("{} shows no page", harness.name()));
        assert!(page.address.expose().starts_with("https://"));
        assert_eq!(page.code.is_some(), has_code);
        assert_eq!(page.gives_code, harness == Harness::ClaudeCode);
        drop(sign_in);
        sign_out(&spec).await.unwrap();
    }
}

/// Starts no turn and needs no login.
#[tokio::test]
#[ignore = "uses the network"]
async fn opencode_lists_its_models_without_a_login() {
    let root = tempfile::tempdir().unwrap();
    let (work, login) = (root.path().join("work"), root.path().join("login"));
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&login).unwrap();
    let spec = Spec {
        login: Some(login),
        ..plain(Harness::OpenCode, &work)
    };
    let spec = in_chosen_sandbox(spec, root.path());
    let summary = inspect(&spec).await;
    assert_eq!(summary.state, HarnessState::Ready);
    let offered = offered_models(&spec).await.unwrap();
    println!("{offered:#?}");
    assert_eq!(offered.len(), summary.models.len());
}

/// Uses no model. `cargo test -p runtime_harness --test real -- --ignored --nocapture what_is_here`.
#[tokio::test]
#[ignore = "starts the real agents"]
async fn what_is_here() {
    let folder = tempfile::tempdir().unwrap();
    for harness in Harness::ALL {
        let summary = inspect(&plain(harness, folder.path())).await;
        println!("{summary:#?}");
    }
}

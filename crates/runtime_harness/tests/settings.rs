//! What a person can set for an agent, and what is refused.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use common::{keeper, plain, program};
use runtime_harness::{
    agent::{Agents, StartError},
    harness::Harness,
    settings::{SettingError, check, list},
    spec::{ChangedOption, Start},
};
use runtime_protocol::{
    harness::{Compaction, HarnessSettings, OwnSetting, SettingKind},
    id::ChatId,
    raw::RawJson,
};
use serde_json::{Value, json};

fn with_own(name: &str, value: &Value) -> HarnessSettings {
    HarnessSettings {
        own: [(name.to_owned(), RawJson::of(value).unwrap())].into(),
        ..HarnessSettings::default()
    }
}

fn a_value_for(kind: &SettingKind) -> Value {
    match kind {
        SettingKind::Switch => json!(true),
        SettingKind::Number => json!(1),
        SettingKind::Text => json!("text"),
        SettingKind::Choice(choices) => json!(choices[0]),
        SettingKind::Json => json!({}),
    }
}

async fn own_of(harness: Harness) -> Vec<OwnSetting> {
    list(harness, Some("/nowhere/program".as_ref())).await.own
}

#[tokio::test]
async fn exactly_what_the_list_offers_can_be_set() {
    for harness in Harness::ALL {
        let own = own_of(harness).await;
        let names: BTreeSet<_> = own.iter().map(|setting| &setting.name).collect();
        assert_eq!(names.len(), own.len());
        assert!(own.iter().any(|setting| setting.set_by_runtime));
        assert!(own.iter().any(|setting| !setting.set_by_runtime));
        for setting in own {
            let settings = with_own(&setting.name, &a_value_for(&setting.kind));
            let expected = if setting.set_by_runtime {
                Err(SettingError::SetByRuntime(harness.name(), setting.name))
            } else {
                Ok(())
            };
            assert_eq!(check(harness, &settings), expected);
        }

        assert_eq!(
            check(harness, &with_own("made_up", &json!(1))),
            Err(SettingError::Unknown(harness.name(), "made_up".to_owned()))
        );
    }
}

#[test]
fn what_opens_the_sandbox_or_moves_a_login_a_session_or_requests_is_refused() {
    for (harness, names) in [
        (
            Harness::ClaudeCode,
            "sandbox permissions env apiKeyHelper processWrapper model modelOverrides \
             fallbackModel remoteControlAtStartup syncClaudeAiPlugins statusLine \
             fileSuggestion spellcheck crossSessionInbound",
        ),
        (
            Harness::Codex,
            "sandbox_mode sandbox_workspace_write permissions default_permissions \
             approval_policy model model_provider model_providers openai_base_url \
             chatgpt_base_url cli_auth_credentials_store sqlite_home profile profiles \
             features agents mcp_servers tool_suggest project_root_markers",
        ),
        (
            Harness::OpenCode,
            "providers model small_model agents permissions policies server share mcp \
             enterprise identities experimental",
        ),
        (
            Harness::Vibe,
            "providers models active_model tools enabled_tools session_logging \
             bypass_tool_permissions default_agent agent_paths vibe_base_url mcp_servers \
             otel_endpoint",
        ),
    ] {
        for name in names.split_whitespace() {
            assert_eq!(
                check(harness, &with_own(name, &json!("x"))),
                Err(SettingError::SetByRuntime(harness.name(), name.to_owned()))
            );
        }
    }
}

#[test]
fn a_value_of_another_kind_is_refused_without_repeating_it() {
    for (name, value, wanted) in [
        (
            "verbose",
            json!("hunter2"),
            "verbose has to be true or false",
        ),
        (
            "maxProseWidth",
            json!("hunter2"),
            "maxProseWidth has to be a number",
        ),
        ("outputStyle", json!(7), "outputStyle has to be text"),
        ("viewMode", json!("hunter2"), "viewMode has to be one of "),
        (
            "worktree",
            Value::Null,
            "worktree has to be JSON other than null",
        ),
    ] {
        let refused = check(Harness::ClaudeCode, &with_own(name, &value));
        let refused = refused.unwrap_err().to_string();
        assert!(refused.starts_with(wanted), "{refused}");
        assert!(!refused.contains("hunter2"));
    }
}

#[tokio::test]
async fn main_settings_that_an_agent_cannot_do_are_left_out() {
    let claude = list(Harness::ClaudeCode, None).await;
    assert_eq!(claude.defaults.compaction, Some(Compaction::Runtime));
    assert!(!claude.main.contains("plugins"));
    assert_eq!(claude.defaults.plugins, None);

    let nowhere = Some("/nowhere/program".as_ref());
    for harness in Harness::ALL {
        let list = list(harness, nowhere).await;
        let Value::Object(defaults) = serde_json::to_value(&list.defaults).unwrap() else {
            unreachable!();
        };
        assert!(defaults.keys().all(|name| list.main.contains(name)));
    }
}

#[tokio::test]
async fn a_setting_that_the_installed_vibe_does_not_have_is_left_out() {
    let vibe = program(
        "vibe",
        r#"[ "$1 $2" = "config schema" ] && echo '{"properties":{"theme":{},"new":{}}}'"#,
    );
    let own = list(Harness::Vibe, Some(vibe)).await.own;
    let names: Vec<_> = own.iter().map(|setting| setting.name.as_str()).collect();
    assert_eq!(names, ["theme"]);
}

#[tokio::test]
async fn an_agent_does_not_start_with_a_refused_setting() {
    let root = tempfile::tempdir().unwrap();
    let mut spec = plain(Harness::Codex, root.path());
    spec.settings = with_own("sandbox_mode", &json!("danger-full-access"));
    let agents = Agents::new(keeper(), root.path());
    let started = agents.start(ChatId::generate(), spec, None);
    assert!(matches!(started.await, Err(StartError::Setting(_))));
}

#[test]
fn a_logged_spec_shows_nothing_that_a_person_wrote() {
    let mut spec = plain(Harness::OpenCode, "/work".as_ref());
    spec.settings = with_own("username", &json!("secret in a setting"));
    spec.instructions = Some("secret for the chat".to_owned());
    spec.environment = [("TOKEN".to_owned(), "secret of an app".to_owned())].into();
    spec.shared_settings.extra_instructions = Some("secret for all agents".to_owned());
    spec.settings.main.extra_instructions = Some("secret for this agent".to_owned());
    spec.options = vec![ChangedOption {
        option: "mode".to_owned(),
        value: RawJson::of(&"secret in an option").unwrap(),
    }];
    spec.start = Start::Summarised {
        text: "secret in the summary".to_owned(),
        images: vec![RawJson::of(&"secret in an image").unwrap()],
    };

    let logged = format!("{spec:?} {spec:#?}");
    assert!(logged.contains("username"));
    assert!(!logged.contains("secret"), "{logged}");
}

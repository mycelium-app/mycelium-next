//! What a person can set for an agent, and what is refused.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use common::{keeper, plain, program};
use runtime_harness::{
    agent::{Agents, StartError},
    harness::Harness,
    settings::{SettingError, Usable, check, list, usable},
    spec::{ChangedOption, Start},
};
use runtime_protocol::{
    harness::{Compaction, HarnessSettings, MainSettings, OwnSetting, SettingKind},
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
             features goals agents mcp_servers tool_suggest project_root_markers",
        ),
        (
            Harness::OpenCode,
            "providers model small_model agents permissions policies server share mcp \
             enterprise identities experimental",
        ),
        (
            Harness::Vibe,
            "providers models active_model tools enabled_tools session_logging \
             bypass_tool_permissions max_goal_token_budget default_agent agent_paths vibe_base_url mcp_servers \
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

fn left_out(name: &str, whom: &str) -> String {
    format!(
        "The setting {name} for {whom} is left out, because this version of Mycelium Runtime \
         does not know it or its value"
    )
}

fn prevents(name: &str, whom: &str) -> String {
    format!(
        "Update Mycelium Runtime on this machine: it does not know the setting {name} for \
         {whom} or its value, and the setting may restrict the agent"
    )
}

#[test]
fn a_setting_that_cannot_be_used_is_left_out_if_harmless_and_else_keeps_the_agent_off() {
    let claude = "Claude Code";
    let set_by_runtime = "The setting sandbox for Claude Code is left out, because Mycelium \
                          Runtime sets it";
    let omitted = |name| (vec![left_out(name, claude)], Vec::new());
    let stops = |name| (Vec::new(), vec![prevents(name, claude)]);
    for (part, name, marks, sentences) in [
        ("main", "tidy_up", vec![], stops("tidy_up")),
        ("main", "tidy_up", vec!["main.tidy_up"], omitted("tidy_up")),
        ("main", "tidy_up", vec!["own.tidy_up"], stops("tidy_up")),
        ("main", "compaction", vec![], omitted("compaction")),
        ("main", "updates", vec!["main.updates"], stops("updates")),
        ("main", "command_tool", vec![], stops("command_tool")),
        ("own", "made_up", vec![], stops("made_up")),
        ("own", "made_up", vec!["own.made_up"], omitted("made_up")),
        ("own", "viewMode", vec![], omitted("viewMode")),
        (
            "own",
            "askUserQuestionTimeout",
            vec!["own.askUserQuestionTimeout"],
            stops("askUserQuestionTimeout"),
        ),
        (
            "own",
            "sandbox",
            vec![],
            (vec![set_by_runtime.to_owned()], Vec::new()),
        ),
        ("", "later", vec!["later", "main.later"], stops("later")),
        ("", "main", vec!["main.main"], stops("main")),
        ("", "own", vec!["own.own"], stops("own")),
    ] {
        let mut saved = json!({
            "main": { "reply_language": "French" },
            "own": { "verbose": true },
            "harmless": marks,
        });
        let mut expected = with_own("verbose", &json!(true));
        expected.main.reply_language = Some("French".to_owned());
        match (part, name) {
            ("", "main") => expected.main = MainSettings::default(),
            ("", "own") => expected.own.clear(),
            _ => {}
        }

        if part.is_empty() {
            saved[name] = json!("hunter2");
        } else {
            saved[part][name] = json!("hunter2");
        }

        let saved = RawJson::of(&saved).unwrap();
        let usable = usable(Harness::ClaudeCode, None, Some(&saved));

        assert_eq!((usable.left_out, usable.prevents), sentences, "{name}");
        assert_eq!(usable.settings, expected, "{name}");
        assert_eq!(usable.shared, MainSettings::default());
        let read = saved.read::<HarnessSettings>();
        let may_be_saved = read.is_ok_and(|read| check(Harness::ClaudeCode, &read).is_ok());
        assert!(!may_be_saved, "{name}");
    }
}

#[test]
fn shared_settings_are_judged_for_all_agents() {
    let shared = RawJson::of(&json!({
        "main": { "reply_language": "French", "newer": "hunter2", "tidy_up": "hunter2" },
        "own": { "made_up": "hunter2" },
        "harmless": ["main.newer"],
        "later": "hunter2",
    }));

    let usable = usable(Harness::ClaudeCode, Some(&shared.unwrap()), None);

    assert_eq!(usable.left_out, [left_out("newer", "all agents")]);
    let stopping = ["later", "tidy_up"].map(|name| prevents(name, "all agents"));
    assert_eq!(usable.prevents, stopping);
    assert_eq!(usable.shared.reply_language.as_deref(), Some("French"));
    assert_eq!(usable.settings, HarnessSettings::default());
}

#[test]
fn an_unknown_value_of_what_an_agent_cannot_do_says_nothing() {
    let saved = RawJson::of(&json!({ "main": { "updates": "hunter2" } })).unwrap();

    let usable = usable(Harness::Codex, Some(&saved), Some(&saved));

    assert_eq!(usable, Usable::default());
}

#[test]
fn marks_that_are_not_a_list_of_names_count_as_none() {
    let saved = json!({ "main": { "tidy_up": true }, "harmless": "main.tidy_up" });
    let saved = RawJson::of(&saved).unwrap();

    let usable = usable(Harness::ClaudeCode, None, Some(&saved));

    assert_eq!(usable.prevents, [prevents("tidy_up", "Claude Code")]);
    assert!(usable.left_out.is_empty(), "{:?}", usable.left_out);
}

#[test]
fn settings_that_this_version_knows_are_used_as_they_are() {
    let mut settings = with_own("verbose", &json!(true));
    settings.main.compaction = Some(Compaction::Off);
    settings.main.reply_language = Some("French".to_owned());
    let saved = RawJson::of(&settings).unwrap();
    assert!(!saved.as_str().contains("harmless"));

    let both = usable(Harness::ClaudeCode, Some(&saved), Some(&saved));

    assert_eq!(both.shared, settings.main);
    assert_eq!(both.settings, settings);
    assert!(both.left_out.is_empty(), "{:?}", both.left_out);
    assert!(both.prevents.is_empty(), "{:?}", both.prevents);
    assert_eq!(usable(Harness::ClaudeCode, None, None), Usable::default());

    settings.harmless = ["main.reply_language".to_owned()].into();
    let marked = RawJson::of(&settings).unwrap();
    assert_eq!(marked.read::<HarnessSettings>().unwrap(), settings);
}

#[test]
fn settings_that_are_not_an_object_keep_the_agent_off() {
    let saved = RawJson::of(&json!("hunter2")).unwrap();

    let usable = usable(Harness::ClaudeCode, None, Some(&saved));

    let sentence =
        "Update Mycelium Runtime on this machine: it cannot read the settings for Claude Code";
    assert_eq!(usable.prevents, [sentence]);
    assert_eq!(usable.settings, HarnessSettings::default());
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

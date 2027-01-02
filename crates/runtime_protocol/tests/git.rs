#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    command::{ChatSummary, Command, SecretChange, StartChat},
    git::{
        GIT_TOOL_NAMES, GIT_TOOLS, GitRules, GitTool, GitToolNames, GitTools, PushRule, Request,
    },
    id::{GitToolId, GroupId},
    log::ChatPaused,
    mcp::Secret,
    settings::{Rule, SettingId},
};
use serde_json::{Value, json};

const TOOL: &str = "0198a000-0000-7000-8000-000000000001";
const WORK: &str = "0198a000-0000-7000-8000-000000000002";
const HOME: &str = "0198a000-0000-7000-8000-000000000003";

fn gitlab() -> Value {
    json!({
        "forge": "gitlab",
        "address": "https://git.example.com",
        "ssh_addresses": ["ssh://git@git.example.com:2222/"],
        "rules": {
            WORK: { "fetch": "allow", "push": "ask_once_for_branch", "delete": "ask" }
        },
        "no_group_rules": { "fetch": "deny", "push": "deny", "delete": "deny" }
    })
}

#[test]
fn a_group_without_rules_of_its_own_is_denied_everything() {
    let tool: GitTool = serde_json::from_value(gitlab()).unwrap();
    let group = |id: &str| Some(id.parse::<GroupId>().unwrap());

    let work = GitRules {
        fetch: Rule::Allow,
        push: PushRule::AskOnceForBranch,
        delete: Rule::Ask,
    };
    assert_eq!(tool.rules_of(group(WORK)), work);
    assert_eq!(tool.rules_of(group(HOME)), GitRules::DENY);
    assert_eq!(tool.rules_of(None), GitRules::DENY);
}

#[test]
fn a_rule_from_a_newer_version_makes_the_tools_unreadable() {
    let mut tool = gitlab();
    tool["rules"][WORK]["force_push"] = json!("deny");

    assert!(serde_json::from_value::<GitTools>(json!({ TOOL: tool })).is_err());
}

#[test]
fn the_tools_are_a_setting_that_older_versions_pass_on() {
    let id = serde_json::to_value(SettingId::Named(GIT_TOOLS.to_owned())).unwrap();

    assert_eq!(id, json!({ "named": "git_tools" }));
    let id = serde_json::to_value(SettingId::Named(GIT_TOOL_NAMES.to_owned())).unwrap();
    assert_eq!(id, json!({ "named": "git_tool_names" }));
}

#[test]
fn a_tool_is_called_by_its_name_and_told_apart_by_its_address() {
    let other = "0198a000-0000-7000-8000-000000000004";
    let gone = "0198a000-0000-7000-8000-000000000005";
    let mut at_other = gitlab();
    at_other["address"] = json!("https://code.example.org");
    let tools = json!({ TOOL: gitlab(), other: at_other });
    let tools: GitTools = serde_json::from_value(tools).unwrap();
    let called = |names: Value| {
        let names: GitToolNames = serde_json::from_value(names).unwrap();
        let called = tools.called(&names, |_| "GitLab".to_owned());
        called.into_values().collect::<Vec<_>>()
    };

    let host = tools.0.values().next().unwrap().host();
    let both = |name: &str, of_other: &str| {
        vec![
            format!("{name} ({host})"),
            format!("{of_other} (code.example.org)"),
        ]
    };
    assert_eq!(called(json!({})), both("GitLab", "GitLab"));
    assert_eq!(
        called(json!({ TOOL: "Willow GitLab", gone: "GitLab" })),
        ["Willow GitLab", "GitLab"]
    );
    assert_eq!(
        called(json!({ TOOL: "Harbour", other: "harbour" })),
        both("Harbour", "harbour")
    );
}

#[test]
fn tools_on_one_host_are_told_apart_by_a_number() {
    let ids = [4, 5, 6].map(|last| format!("0198a000-0000-7000-8000-00000000000{last}"));
    let [first, second, third] = ids.each_ref().map(String::as_str);
    let tools = json!({ first: gitlab(), second: gitlab(), third: gitlab() });
    let tools: GitTools = serde_json::from_value(tools).unwrap();
    let host = tools.0.values().next().unwrap().host();
    let called = |names: Value, unnamed: &str| {
        let names: GitToolNames = serde_json::from_value(names).unwrap();
        let called = tools.called(&names, |_| unnamed.to_owned());
        called.into_values().collect::<Vec<_>>()
    };

    assert_eq!(
        called(json!({}), "GitLab"),
        ["GitLab", "GitLab 2", "GitLab 3"]
    );
    assert_eq!(
        called(json!({ third: "gitlab 2" }), "GitLab"),
        ["GitLab", "GitLab 3", "gitlab 2"]
    );
    assert_eq!(
        called(json!({ third: "Willow" }), host),
        [host.to_owned(), format!("{host} 2"), "Willow".to_owned()]
    );
}

#[test]
fn a_token_stays_hidden_when_its_command_is_printed() {
    let token = || Secret::new("glpat-made-up");
    let saved = Command::SetSecret(SecretChange::GitTool {
        tool: TOOL.parse::<GitToolId>().unwrap(),
        token: Some(token()),
    });
    let checked = Command::Git(Request::CheckToken {
        forge: runtime_protocol::git::Forge::GitLab,
        address: "https://git.example.com".to_owned(),
        token: token(),
    });

    for command in [saved, checked] {
        assert!(!format!("{command:?}").contains("made-up"));
    }
}

#[test]
fn chats_from_before_repositories_can_still_be_read() {
    let chat = "0198a000-0000-7000-8000-000000000004";
    let start = json!({ "chat": chat, "group": null, "folder": "throwaway", "tags": [] });
    let summary = json!({
        "chat": chat, "group": null, "machine": null, "title": null, "status": "idle",
        "place": { "machine": null, "policy": null }, "folder": "throwaway", "tags": [], "last_active": 0, "archived": false
    });
    let paused = json!({ "until": null, "detail": "Sign in again" });

    let start: StartChat = serde_json::from_value(start).unwrap();
    let summary: ChatSummary = serde_json::from_value(summary).unwrap();
    let read: ChatPaused = serde_json::from_value(paused.clone()).unwrap();

    assert_eq!(start.repository, None);
    assert_eq!(summary.repository, None);
    assert!(!read.clone_failed);
    assert_eq!(serde_json::to_value(read).unwrap(), paused);
}

#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    bao::{self, BAO_TOOLS, BaoRules, BaoTool, BaoTools, CheckedToken, RecordedAction, ToolStatus},
    command::{Command, SecretChange},
    git::{self, ActionFilter},
    id::{BaoToolId, GroupId},
    mcp::Secret,
    settings::{Rule, SettingId},
};
use serde_json::{Value, json};

const TOOL: &str = "0198a000-0000-7000-8000-000000000001";
const WORK: &str = "0198a000-0000-7000-8000-000000000002";
const HOME: &str = "0198a000-0000-7000-8000-000000000003";

fn openbao() -> Value {
    json!({
        "name": "Work OpenBao",
        "address": "https://bao.example.com",
        "rules": { WORK: { "read": "allow", "write": "ask", "delete": "ask" } },
        "no_group_rules": { "read": "deny", "write": "deny", "delete": "deny" }
    })
}

#[test]
fn a_group_without_rules_of_its_own_is_denied_everything() {
    let tool: BaoTool = serde_json::from_value(openbao()).unwrap();
    let group = |id: &str| Some(id.parse::<GroupId>().unwrap());

    let work = BaoRules {
        read: Rule::Allow,
        write: Rule::Ask,
        delete: Rule::Ask,
    };
    assert_eq!(tool.rules_of(group(WORK)), work);
    assert_eq!(tool.rules_of(group(HOME)), BaoRules::DENY);
    assert_eq!(tool.rules_of(None), BaoRules::DENY);
}

#[test]
fn a_rule_from_a_newer_version_makes_the_tools_unreadable() {
    let mut tool = openbao();
    tool["rules"][WORK]["seal"] = json!("deny");

    assert!(serde_json::from_value::<BaoTools>(json!({ TOOL: tool })).is_err());
}

#[test]
fn the_tools_are_a_setting_that_older_versions_pass_on() {
    let id = serde_json::to_value(SettingId::Named(BAO_TOOLS.to_owned())).unwrap();

    assert_eq!(id, json!({ "named": "bao_tools" }));
}

#[test]
fn a_token_stays_hidden_when_its_command_is_printed() {
    let token = || Secret::new("made-up");
    let saved = Command::SetSecret(SecretChange::BaoTool {
        tool: TOOL.parse::<BaoToolId>().unwrap(),
        token: Some(token()),
    });
    let checked = Command::Bao(bao::Request::CheckToken {
        address: "https://bao.example.com".to_owned(),
        token: token(),
    });

    for command in [saved, checked] {
        assert!(!format!("{command:?}").contains("made-up"));
    }
}

#[test]
fn answers_about_a_tool_are_read_as_they_are_sent() {
    let status = json!({
        "tool": TOOL, "state": "signed_in", "policies": ["work-agents"],
        "renewed_at": 7, "expires_at": null, "last_used_at": 8
    });
    let checked = json!({ "policies": ["work-agents"], "expires_at": 9 });

    let read: ToolStatus = serde_json::from_value(status.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), status);
    let read: CheckedToken = serde_json::from_value(checked.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), checked);
}

#[test]
fn only_a_list_that_was_asked_for_them_has_actions_at_openbao() {
    let from_before = json!({
        "group": "any", "worker": null, "chat": null, "tool": null, "limit": 100,
        "pages": { "network": null }
    });
    let filter: ActionFilter = serde_json::from_value(from_before.clone()).unwrap();
    assert!(!filter.with_bao);
    assert_eq!(serde_json::to_value(filter).unwrap(), from_before);

    let without = json!({ "actions": { "actions": [], "missing": [] } });
    let reply: git::Reply = serde_json::from_value(without.clone()).unwrap();
    assert_eq!(serde_json::to_value(reply).unwrap(), without);

    let action = json!({
        "id": 1, "at": 2, "chat": HOME, "group": WORK, "worker": "atlas", "tool": TOOL,
        "tool_name": "Work OpenBao", "action": "read", "path": "secret/data/harvest",
        "asked": false, "outcome": "succeeded", "node": "willow"
    });
    let read: RecordedAction = serde_json::from_value(action.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), action);
}

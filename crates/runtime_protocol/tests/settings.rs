#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use runtime_protocol::{
    account::ModelList,
    command::{Command, HarnessSummary, SecretChange},
    mcp::{McpSecrets, Secret},
    settings::{Group, GroupPolicy, Handover, LimitChoices, SummaryBy},
};
use serde_json::{Value, json};

fn group() -> Value {
    json!({
        "name": "Private", "icon": "lock", "colour": "green",
        "machines": [], "move_when_offline": true,
        "folder_policy": null, "throwaway_policy": "isolated",
        "routes": [], "default_route": null, "tools": {}, "readers": [],
    })
}

#[test]
fn a_rule_from_a_newer_version_makes_a_group_unreadable() {
    let mut newer = group();
    newer["forbidden_hours"] = json!([1, 2]);

    assert!(serde_json::from_value::<Group>(group()).is_ok());
    assert!(serde_json::from_value::<Group>(newer).is_err());
}

#[test]
fn a_group_without_a_rule_for_a_server_is_stored_as_before() {
    let server = "0198a000-0000-7000-8000-000000000002";
    let mut group = group();
    let without: Group = serde_json::from_value(group.clone()).unwrap();
    assert_eq!(serde_json::to_value(&without).unwrap(), group);

    group["server_rules"] = json!({ server: "allow" });
    let with: Group = serde_json::from_value(group.clone()).unwrap();
    assert_eq!(serde_json::to_value(&with).unwrap(), group);
}

#[test]
fn a_group_that_does_not_mention_its_policy_is_unreadable() {
    for policy in ["folder_policy", "throwaway_policy"] {
        let mut silent = group();
        silent.as_object_mut().unwrap().remove(policy);

        assert!(serde_json::from_value::<Group>(silent).is_err());
    }
}

#[test]
fn the_policy_for_folders_is_stored_as_older_versions_read_it() {
    let id = "0198a000-0000-7000-8000-000000000001";
    let own = GroupPolicy::Policy(serde_json::from_value(json!(id)).unwrap());
    for (stored, policy) in [
        (Value::Null, GroupPolicy::None),
        (json!(id), own),
        (json!("isolated"), GroupPolicy::Isolated),
    ] {
        let mut value = group();
        value["folder_policy"] = stored;

        let read: Group = serde_json::from_value(value.clone()).unwrap();

        assert_eq!(read.folder_policy, policy);
        assert_eq!(serde_json::to_value(&read).unwrap(), value);
    }
}

#[test]
fn an_unknown_policy_for_folders_makes_a_group_unreadable() {
    for unknown in [json!("open"), json!("none"), json!({ "policy": "open" })] {
        let mut newer = group();
        newer["folder_policy"] = unknown;

        assert!(serde_json::from_value::<Group>(newer).is_err());
    }
}

#[test]
fn an_agent_of_an_older_machine_counts_as_taking_images() {
    let older =
        json!({ "harness": "claude", "name": "Claude Code", "state": "ready", "models": [] });
    let summary: HarnessSummary = serde_json::from_value(older).unwrap();
    assert!(summary.takes_images);
}

#[test]
fn choosing_no_maximum_differs_from_not_choosing() {
    let none_chosen: LimitChoices = serde_json::from_value(json!({})).unwrap();
    let no_maximum: LimitChoices =
        serde_json::from_value(json!({ "memory_megabytes": null })).unwrap();

    assert_eq!(none_chosen.memory_megabytes, None);
    assert_eq!(no_maximum.memory_megabytes, Some(None));
    let stored = serde_json::to_value(&no_maximum).unwrap();
    assert_eq!(
        serde_json::from_value::<LimitChoices>(stored).unwrap(),
        no_maximum
    );
}

#[test]
fn a_command_that_enters_a_secret_hides_it_when_printed() {
    let secrets = McpSecrets {
        address: Some(Secret::new("https://tools.example.com/hidden-key")),
        headers: BTreeMap::from([("X-Key".into(), Secret::new("hidden-key"))]),
        ..McpSecrets::default()
    };
    let server = serde_json::from_value(json!("0198a000-0000-7000-8000-000000000001")).unwrap();
    let change = SecretChange::McpServer {
        server,
        secrets: Some(secrets),
    };

    let printed = format!("{:?}", Command::SetSecret(change));

    assert!(printed.contains("X-Key"));
    assert!(!printed.contains("hidden-key"));
}

#[test]
fn a_handover_that_keeps_the_usual_summary_is_readable_by_an_older_version() {
    let usual = serde_json::to_value(Handover::default()).unwrap();
    let changed = serde_json::to_value(Handover {
        summary_by: SummaryBy::NextModel,
        ..Handover::default()
    })
    .unwrap();

    assert_eq!(usual.get("summary_by"), None);
    assert_eq!(changed["summary_by"], json!("next_model"));
}

#[test]
fn a_list_of_models_from_an_older_version_is_read_as_confirmed() {
    let saved = json!({
        "models": [{
            "model": "large", "name": "Large", "context_tokens": null,
            "input_price": null, "output_price": null, "can_use_tools": null,
            "efforts": ["high"],
        }],
        "read_at": 1,
    });

    let list: ModelList = serde_json::from_value(saved).unwrap();

    assert!(!list.models[0].is_unconfirmed);
}

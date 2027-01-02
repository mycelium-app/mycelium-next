#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use runtime_protocol::{
    app::{Address, Change, Command, Expects, Kind, Manifest, OpenedBy, Scope},
    command::{self, ErrorReason, FromClient},
    id::{AppId, MachineId, McpServerId},
    raw::RawJson,
    settings::{Group, Rule},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const VALUE: &str = r#"{"z": 1.10, "a" : 12345678901234567890123}"#;

#[test]
fn a_record_reaches_the_store_byte_for_byte() {
    let sent = FromClient::Request {
        id: 1,
        command: command::Command::App(Command::Write {
            changes: vec![Change {
                address: Address {
                    scope: Scope::Group(None),
                    key: "duties/night".to_owned(),
                },
                value: Some(RawJson::parse(VALUE.to_owned()).unwrap()),
                expects: Expects::Nothing,
            }],
        }),
    };

    let line = serde_json::to_string(&sent).unwrap();

    assert!(line.contains(VALUE));
    assert_eq!(serde_json::from_str::<FromClient>(&line).unwrap(), sent);
}

#[test]
fn a_tool_of_an_unknown_kind_starts_as_denied() {
    let kind: Kind = serde_json::from_str(r#""launch""#).unwrap();

    assert_eq!(kind.start_rule(), Rule::Deny);
}

#[test]
fn a_description_of_an_app_with_a_field_nobody_knows_is_refused() {
    let known = r#"{ "app": "swarm", "name": "Swarm", "server": "swarm_server" }"#;
    let unknown = known.replace(" }", r#", "port": 80 }"#);

    assert!(serde_json::from_str::<Manifest>(known).is_ok());
    assert!(serde_json::from_str::<Manifest>(&unknown).is_err());
}

#[test]
fn an_internal_tool_starts_by_its_kind_until_the_group_has_a_rule() {
    let server = McpServerId::of_app(&AppId::new("swarm"));
    let mut group: Group = serde_json::from_value(serde_json::json!({
        "name": "Home", "icon": "home", "colour": "green", "machines": [],
        "move_when_offline": true, "folder_policy": null, "throwaway_policy": "isolated",
        "routes": [], "default_route": null, "tools": {}, "readers": [],
    }))
    .unwrap();
    let rule = |group: &Group, kind| group.tool_rule(server, "start_agent", kind);

    assert_eq!(rule(&group, Some(Kind::Start)), Rule::Ask);
    assert_eq!(rule(&group, Some(Kind::Read)), Rule::Allow);
    assert_eq!(rule(&group, None), Rule::Deny);

    group.server_rules.insert(server, Rule::Deny);
    assert_eq!(rule(&group, Some(Kind::Read)), Rule::Deny);

    let own = [("start_agent".to_owned(), Rule::Allow)].into();
    group.tools.insert(server, own);
    assert_eq!(rule(&group, Some(Kind::Start)), Rule::Allow);
}

#[test]
fn an_app_keeps_the_id_of_its_tools_in_every_version() {
    let id = |app| McpServerId::of_app(&AppId::new(app)).to_string();

    assert_eq!(id("swarm"), "ff77a1e6-b630-4b26-2d98-d0727e4fa4c2");
    assert_ne!(id("swarm"), id("memories"));
}

#[derive(Serialize, Deserialize)]
struct Duty {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ends: Option<u64>,
    rules: BTreeMap<String, Limit>,
}

#[derive(Serialize, Deserialize)]
struct Limit {
    most: u64,
}

fn kept(change: impl FnOnce(&mut Duty)) -> Value {
    let old = r#"{"name":"night","ends":7,"colour":"red","rules":{"a":{"most":1,"unit":"h"},"b":{"most":2}}}"#;
    let old = RawJson::parse(old.to_owned()).unwrap();
    let mut duty: Duty = old.read().unwrap();
    change(&mut duty);
    RawJson::keeping_unknown(&duty, &old)
        .unwrap()
        .read()
        .unwrap()
}

#[test]
fn a_change_keeps_the_fields_that_only_a_newer_version_knows() {
    let changed = kept(|duty| {
        duty.name = "day".to_owned();
        duty.rules.get_mut("a").unwrap().most = 3;
    });
    let expected = json!({
        "name": "day",
        "ends": 7,
        "colour": "red",
        "rules": { "a": { "most": 3, "unit": "h" }, "b": { "most": 2 } },
    });
    assert_eq!(changed, expected);
}

#[test]
fn what_this_version_removes_does_not_come_back() {
    let changed = kept(|duty| {
        duty.ends = None;
        duty.rules.remove("a");
    });
    let expected = json!({ "name": "night", "colour": "red", "rules": { "b": { "most": 2 } } });
    assert_eq!(changed, expected);
}

#[test]
fn the_server_of_an_app_hears_which_phone_opened_a_channel() {
    let by = OpenedBy::Phone {
        phone: MachineId::new("willow"),
        through: MachineId::new("atlas"),
    };

    assert_eq!(
        serde_json::to_value(by).unwrap(),
        json!({"phone": {"phone": "willow", "through": "atlas"}})
    );
}

#[test]
fn an_older_app_reads_an_unsure_write_as_an_unknown_reason() {
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OlderReason {
        Unavailable,
        #[serde(other)]
        Unknown,
    }

    let read = |reason: ErrorReason| {
        let sent = serde_json::to_string(&reason).unwrap();
        serde_json::from_str::<OlderReason>(&sent).unwrap()
    };

    assert_eq!(read(ErrorReason::Unavailable), OlderReason::Unavailable);
    assert_eq!(read(ErrorReason::Unsure), OlderReason::Unknown);
}

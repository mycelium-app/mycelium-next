#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    app::{Address, Change, Command, Expects, Kind, Manifest, Scope},
    command::{self, FromClient},
    id::{AppId, McpServerId},
    raw::RawJson,
    settings::{Group, Rule},
};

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

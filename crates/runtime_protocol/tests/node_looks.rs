#![allow(clippy::unwrap_used)]

use runtime_protocol::{
    id::MachineId,
    node_looks::{NodeLook, NodeLooks},
    settings::{Machine, Role, SettingId},
};
use serde::{Deserialize, Serialize};
use serde_json::{from_value, json, to_value};

/// A node as versions before 0.14.9 read it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OlderMachine {
    name: String,
    role: Role,
    can_change_settings: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    vnc: bool,
}

fn look(icon: &str, colour: &str) -> NodeLook {
    NodeLook {
        icon: icon.to_owned(),
        colour: colour.to_owned(),
    }
}

#[test]
fn an_older_version_still_reads_a_node_and_keeps_its_look() {
    let atlas = MachineId::new("atlas-id");
    let looks = NodeLooks([(atlas.clone(), look("laptop", "blue"))].into());
    let node = Machine {
        name: "atlas".to_owned(),
        role: Role::ControlPlane,
        can_change_settings: true,
        vnc: false,
    };
    let stored = json!([
        [SettingId::Machine(atlas.clone()), node],
        [NodeLooks::setting_id(), looks],
    ]);

    let mut known: Vec<(SettingId, serde_json::Value)> = from_value(stored).unwrap();
    let mut older: OlderMachine = from_value(known[0].1.clone()).unwrap();
    older.name = "orion".to_owned();
    known[0].1 = to_value(older).unwrap();

    let renamed: Machine = from_value(known[0].1.clone()).unwrap();
    assert_eq!(renamed.name, "orion");
    assert_eq!(known[1].0, NodeLooks::setting_id());
    let kept: NodeLooks = from_value(known[1].1.clone()).unwrap();
    assert_eq!(
        kept.of(&atlas, Some(Role::ControlPlane)),
        look("laptop", "blue")
    );
}

#[test]
fn looks_are_a_setting_with_a_name() {
    let id = to_value(NodeLooks::setting_id()).unwrap();
    assert_eq!(id, json!({ "named": "node_looks" }));

    let looks = NodeLooks([(MachineId::new("atlas-id"), look("box", "teal"))].into());
    let stored = json!({ "atlas-id": { "icon": "box", "colour": "teal" } });
    assert_eq!(to_value(looks).unwrap(), stored);
}

#[test]
fn a_node_without_a_choice_is_a_grey_server_and_a_phone_a_grey_phone() {
    let looks = NodeLooks::default();
    let atlas = MachineId::new("atlas-id");
    for role in [Role::ControlPlane, Role::Arbiter, Role::Worker] {
        assert_eq!(looks.of(&atlas, Some(role)), look("server", "grey"));
    }

    assert_eq!(looks.of(&atlas, None), look("server", "grey"));
    assert_eq!(looks.of(&atlas, Some(Role::Viewer)), look("phone", "grey"));
}

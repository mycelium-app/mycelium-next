//! The icon and colour that people give to the nodes of a network.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    id::MachineId,
    settings::{Role, SettingId},
};

/// The name of the setting that holds [`NodeLooks`].
const SETTING: &str = "node_looks";

/// The setting `node_looks`. It is a setting of its own, because a machine that does not
/// know it could not read a [`Machine`](crate::settings::Machine) with a look in it. A look
/// whose node is gone means nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeLooks(pub BTreeMap<MachineId, NodeLook>);

impl NodeLooks {
    pub fn setting_id() -> SettingId {
        SettingId::Named(SETTING.to_owned())
    }

    /// The one that a person chose, or the one that nodes with this role start with.
    pub fn of(&self, node: &MachineId, role: Option<Role>) -> NodeLook {
        let chosen = self.0.get(node).cloned();
        chosen.unwrap_or_else(|| NodeLook::unchosen(role))
    }
}

/// Names of an icon and a colour, as the apps know them. An app shows one that it does not
/// know as a grey server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeLook {
    pub icon: String,
    pub colour: String,
}

impl NodeLook {
    fn unchosen(role: Option<Role>) -> Self {
        let icon = match role {
            Some(Role::Viewer) => "phone",
            Some(Role::ControlPlane | Role::Arbiter | Role::Worker) | None => "server",
        };
        Self {
            icon: icon.to_owned(),
            colour: "grey".to_owned(),
        }
    }
}

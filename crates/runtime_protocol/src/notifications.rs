//! What a person hears about their chats on the desktop.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    id::{ChatId, GroupId},
    settings::SettingId,
};

/// The name of the setting that holds [`Notifications`].
const SETTING: &str = "notifications";

/// Asked by a window of an app, or by Runtime's settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The person has this window in front, with this chat open in it. Replaces
    /// what this connection said before.
    InFront { chat: Option<ChatId> },
    /// This connection's window is not in front any more. So does closing the
    /// connection.
    NotInFront,
    /// Shows one notification on this machine. Refused, with what to do, if it
    /// has no desktop.
    SendTest,
}

/// The setting `notifications`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct Notifications {
    pub groups: BTreeMap<GroupId, Level>,
    pub no_group: Level,
    pub sound: bool,
}

impl Notifications {
    pub fn setting_id() -> SettingId {
        SettingId::Named(SETTING.to_owned())
    }

    /// A group that is not listed has [`Level::Everything`].
    pub fn level(&self, group: Option<GroupId>) -> Level {
        match group {
            Some(group) => self.groups.get(&group).copied().unwrap_or_default(),
            None => self.no_group,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    #[default]
    Everything,
    OnlyWhenNeeded,
    Nothing,
}

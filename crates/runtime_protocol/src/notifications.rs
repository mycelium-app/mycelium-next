//! What a person hears about their chats on the desktop and on a phone.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    id::{ChatId, GroupId, Mark},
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

/// What one machine asks another about a notification, on a stream called `notice`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeQuestion {
    /// Answered with the milliseconds since a person last used an app there, if
    /// the asking machine runs the chat.
    WhenUsed(ChatId),
    /// Answered with [`Answered`].
    Show(Box<Show>),
    /// A person opened the chat on the asking machine.
    Seen(ChatId),
    /// What the asking machine had this one show of the chat is over. Only a phone is told.
    Withdraw(ChatId),
}

/// A notification as it travels. It never names a program.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Show {
    pub chat: ChatId,
    /// The tag that names the app.
    pub app: String,
    pub title: String,
    pub text: String,
    pub about: Mark,
    pub is_question: bool,
    /// Whether the chat waits for a person. An older version does not say it.
    #[serde(default)]
    pub needs_person: bool,
    /// Set if it can be answered with a button.
    pub question: Option<Answerable>,
    pub sound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answered {
    Shown,
    /// The chat is open in a window in front, so nothing is shown anywhere.
    IsOpen,
    CannotShow,
    /// It took too long, and it may be on the screen.
    MayBeShown,
}

/// A question that can be answered with a button.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answerable {
    pub request: Mark,
    /// The `optionId`s.
    pub allow: String,
    pub reject: String,
}

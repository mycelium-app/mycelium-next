//! OpenBao servers that chats of the network use, each with a token that a person gave it.
//!
//! Only control plane nodes hold a token. No setting, status, answer or error here has it,
//! and none has a value that OpenBao keeps.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    git::ToolState,
    id::{BaoToolId, ChatId, GroupId, MachineId, Timestamp},
    mcp::{Outcome, Secret},
    settings::Rule,
};

/// The name of the setting that holds [`BaoTools`].
pub const BAO_TOOLS: &str = "bao_tools";

/// The OpenBao tools of the network, and what each group may do with them. They are not
/// among the [`GitTools`](crate::git::GitTools), because a machine that does not know them
/// could not read those any more.
///
/// Several tools can have one address. No two tools have the same name, also not one here
/// and one in [`GitToolNames`](crate::git::GitToolNames).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BaoTools(pub BTreeMap<BaoToolId, BaoTool>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaoTool {
    /// At most [`LONGEST_TOOL_NAME`](crate::git::LONGEST_TOOL_NAME) characters.
    pub name: String,
    /// Its web address, such as `https://bao.example.com`, without a path.
    pub address: String,
    /// A group that is not listed is denied everything.
    pub rules: BTreeMap<GroupId, BaoRules>,
    pub no_group_rules: BaoRules,
}

impl BaoTool {
    /// `None` is No Group.
    pub fn rules_of(&self, group: Option<GroupId>) -> BaoRules {
        match group {
            Some(group) => self.rules.get(&group).copied().unwrap_or(BaoRules::DENY),
            None => self.no_group_rules,
        }
    }
}

/// What the policies of the token do not allow stays refused, whatever these say.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaoRules {
    /// Also for a list.
    pub read: Rule,
    /// Also for a signature, and for anything else that is neither a read nor a deletion.
    pub write: Rule,
    pub delete: Rule,
}

impl BaoRules {
    pub const DENY: Self = Self::same(Rule::Deny);

    /// The same rule for everything.
    pub const fn same(rule: Rule) -> Self {
        Self {
            read: rule,
            write: rule,
            delete: rule,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// The tools of the network and how each is doing. Answered by [`Reply::Tools`].
    ListTools,
    /// Whether a token works at an address, without saving either. Answered by
    /// [`Reply::Checked`], and refused with [`ErrorReason::SignInNeeded`] if the server
    /// refuses the token.
    ///
    /// [`ErrorReason::SignInNeeded`]: crate::command::ErrorReason::SignInNeeded
    CheckToken { address: String, token: Secret },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Tools(Vec<ToolStatus>),
    Checked(CheckedToken),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStatus {
    pub tool: BaoToolId,
    /// It needs a new token if it is [`ToolState::NoToken`] or [`ToolState::LoginExpired`].
    pub state: ToolState,
    /// The names of the token's policies.
    pub policies: Vec<String>,
    /// When Runtime last renewed the token.
    pub renewed_at: Option<Timestamp>,
    /// When the token stops working. `None` if Runtime keeps renewing it, or if it never ends.
    pub expires_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedToken {
    pub policies: Vec<String>,
    /// As [`ToolStatus::expires_at`].
    pub expires_at: Option<Timestamp>,
}

/// One action on one path. It is listed with those of the Git tools, in
/// [`git::Reply::Actions`](crate::git::Reply::Actions).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedAction {
    /// A node gives no action of a Git tool the same one.
    pub id: u64,
    pub at: Timestamp,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: MachineId,
    pub tool: BaoToolId,
    /// The tool's name when it was done.
    pub tool_name: String,
    pub action: Action,
    /// Such as `secret/data/harvest`, without a query.
    pub path: String,
    /// A person was asked.
    pub asked: bool,
    pub outcome: Outcome,
    /// The control plane node that recorded it.
    pub node: MachineId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Read,
    List,
    /// Also a signature.
    Write,
    Delete,
}

//! Git servers that chats of the network use with one login.
//!
//! Only control plane nodes hold a login. No status, answer or error here has it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    bao,
    id::{ChatId, GitToolId, GroupId, MachineId, Timestamp},
    mcp::{CallPages, GroupFilter, MissingCalls, Outcome, Secret},
    settings::Rule,
};

/// The name of the setting that holds [`GitTools`].
pub const GIT_TOOLS: &str = "git_tools";

/// The name of the setting that holds [`GitToolNames`].
pub const GIT_TOOL_NAMES: &str = "git_tool_names";

/// In characters. A longer name is refused.
pub const LONGEST_TOOL_NAME: usize = 100;

/// The Git servers of the network, and what each group may do with them. They are one
/// setting with a name, so that a machine that does not know it goes on without them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GitTools(pub BTreeMap<GitToolId, GitTool>);

impl GitTools {
    /// What people call each tool: its name, or what `unnamed` says for one without. Those
    /// that would be called the same have their host behind it, or a number if they are on
    /// one host. No two are called the same.
    pub fn called(
        &self,
        GitToolNames(names): &GitToolNames,
        unnamed: impl Fn(&GitTool) -> String,
    ) -> BTreeMap<GitToolId, String> {
        let plain = self.0.iter().map(|(id, tool)| {
            let name = names.get(id).cloned();
            (*id, name.unwrap_or_else(|| unnamed(tool)))
        });
        let plain: BTreeMap<_, _> = plain.collect();
        let mut hosts: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
        for (id, name) in &plain {
            let known = hosts.entry(name.to_lowercase()).or_default();
            known.insert(self.0[id].host());
        }

        let with_host = plain.into_iter().map(|(id, name)| {
            let host = self.0[&id].host();
            let is_told_apart = hosts[&name.to_lowercase()].len() == 1 || name == host;
            match is_told_apart {
                true => (id, name),
                false => (id, format!("{name} ({host})")),
            }
        });
        let mut called: BTreeMap<_, _> = with_host.collect();
        let mut free: BTreeSet<String> = called.values().map(|it| it.to_lowercase()).collect();
        let mut taken = free.clone();
        for name in called.values_mut() {
            if free.remove(&name.to_lowercase()) {
                continue;
            }

            let mut numbered = (2..).map(|number| format!("{name} {number}"));
            if let Some(numbered) = numbered.find(|it| taken.insert(it.to_lowercase())) {
                *name = numbered;
            }
        }

        called
    }
}

/// The names that people gave to tools. They are a setting of their own, because a machine
/// that does not know them could not read [`GitTools`] with a name in it. A name whose tool
/// is gone means nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GitToolNames(pub BTreeMap<GitToolId, String>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitTool {
    pub forge: Forge,
    /// Its web address, such as `https://git.example.com`, without a login.
    pub address: String,
    /// What the SSH addresses of its repositories start with, as [`CheckedToken`] gave it.
    pub ssh_addresses: BTreeSet<String>,
    /// A group that is not listed is denied everything.
    pub rules: BTreeMap<GroupId, GitRules>,
    pub no_group_rules: GitRules,
}

impl GitTool {
    /// Its address without the scheme, such as `git.example.com`.
    pub fn host(&self) -> &str {
        self.address.trim_start_matches("https://")
    }

    /// `None` is No Group.
    pub fn rules_of(&self, group: Option<GroupId>) -> GitRules {
        match group {
            Some(group) => self.rules.get(&group).copied().unwrap_or(GitRules::DENY),
            None => self.no_group_rules,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Forge {
    GitLab,
    GitHub,
}

/// A request that does several of these needs all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitRules {
    /// Denied means without the login: what everyone may read stays readable, and nothing
    /// tells a private repository from one that does not exist.
    pub fetch: Rule,
    /// Also for a push that replaces commits.
    pub push: PushRule,
    /// A branch or a tag.
    pub delete: Rule,
}

impl GitRules {
    pub const DENY: Self = Self {
        fetch: Rule::Deny,
        push: PushRule::Deny,
        delete: Rule::Deny,
    };
}

/// From loosest to strictest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushRule {
    Allow,
    /// Once for each branch in each chat. Each new tag asks.
    AskOnceForBranch,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub tool: GitToolId,
    /// Its HTTPS address, such as `https://git.example.com/sam/harvest`, without a login.
    pub address: String,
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
    CheckToken {
        forge: Forge,
        address: String,
        token: Secret,
    },
    /// Answered by [`Reply::Repositories`]. Refused with [`ErrorReason::SignInNeeded`]
    /// if the login is missing or has expired, with `Unavailable` if the server does not
    /// answer, and with `NotAllowed` if the group may not clone from it.
    ///
    /// [`ErrorReason::SignInNeeded`]: crate::command::ErrorReason::SignInNeeded
    ListRepositories(RepositorySearch),
    /// What chats did, newest first. Answered by [`Reply::Actions`].
    ListActions(ActionFilter),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Tools(Vec<ToolStatus>),
    Checked(CheckedToken),
    Repositories {
        found: Vec<FoundRepository>,
        /// Goes in [`RepositorySearch::after`] for more. `None` after the last.
        next: Option<String>,
    },
    /// Of all control plane nodes, or of the one that was asked.
    Actions {
        actions: Vec<RecordedAction>,
        /// Those at OpenBao, if [`ActionFilter::with_bao`] asks for them. Together with
        /// `actions` they are one list, in the order of [`CallPosition`](crate::mcp::CallPosition).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bao_actions: Vec<bao::RecordedAction>,
        missing: Vec<MissingCalls>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStatus {
    pub tool: GitToolId,
    pub state: ToolState,
    /// Whose login it is, as the server names them.
    pub account: Option<String>,
    /// `None` if the server does not say.
    pub expires_at: Option<Timestamp>,
    pub last_used_at: Option<Timestamp>,
    /// The permission that the token lacks for a list of repositories. Git works without it.
    pub missing_permission: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    /// Nobody has asked the server yet.
    Checking,
    SignedIn,
    NoToken,
    /// The server refuses the token.
    LoginExpired,
    /// Why, for a person to read. It is tried again on its own.
    Unreachable(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedToken {
    /// `None` if the token works for Git but may not say whose it is.
    pub account: Option<String>,
    pub expires_at: Option<Timestamp>,
    /// Goes in [`GitTool::ssh_addresses`].
    pub ssh_addresses: BTreeSet<String>,
    pub missing_permission: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositorySearch {
    /// Whose chat it is for. `None` is No Group.
    pub group: Option<GroupId>,
    pub tool: GitToolId,
    /// Empty lists all, the most recently active first.
    pub search: String,
    pub after: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundRepository {
    pub repository: Repository,
    /// With its owner, such as `sam/harvest`.
    pub name: String,
}

/// Every field that is set has to match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionFilter {
    pub group: GroupFilter,
    pub worker: Option<MachineId>,
    pub chat: Option<ChatId>,
    pub tool: Option<GitToolId>,
    /// At most [`MOST_CALLS_AT_ONCE`](crate::mcp::MOST_CALLS_AT_ONCE), for
    /// both kinds of tools together.
    pub limit: u32,
    pub pages: CallPages,
    /// Also those at OpenBao. They have no [`GitToolId`], so `tool` leaves them out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub with_bao: bool,
}

/// One action on one repository. A push that also deletes is two.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedAction {
    pub id: u64,
    pub at: Timestamp,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub worker: MachineId,
    pub tool: GitToolId,
    /// The tool's name when it was done.
    pub tool_name: String,
    pub action: Action,
    /// Such as `sam/harvest`.
    pub repository: String,
    /// The branches and tags of a push or a deletion.
    pub refs: Vec<GitRef>,
    /// A person was asked.
    pub asked: bool,
    pub outcome: Outcome,
    /// The control plane node that recorded it.
    pub node: MachineId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Clone,
    Fetch,
    Push,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitRef {
    Branch(String),
    Tag(String),
    /// Anything else, by its whole name, such as `refs/notes/commits`.
    Other(String),
}

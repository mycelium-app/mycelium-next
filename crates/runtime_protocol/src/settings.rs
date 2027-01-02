//! What a person sets for the whole network, as the ledger holds it.
//!
//! A machine must refuse what it does not understand, so these types reject
//! unknown fields and values instead of ignoring them. A field added later is
//! left out while it has its default, so that only a setting that uses it
//! becomes unreadable to an older version.
//!
//! A group is an `Option<GroupId>`, where `None` is No Group.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    agents,
    app::Kind,
    id::{
        AccountId, CommandSetId, GroupId, HarnessId, MachineId, McpServerId, ModelId, PolicyId,
        RouteId,
    },
};

/// Names something a person sets. What it holds is one of the types here,
/// stored as it was written, so that one this version cannot read only blocks
/// what needs it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingId {
    Machine(MachineId),
    /// `None` is No Group, which has a record like any other.
    Group(Option<GroupId>),
    Route(RouteId),
    Account(AccountId),
    Policy(PolicyId),
    CommandSet(CommandSetId),
    McpServer(McpServerId),
    /// A [`HarnessSettings`](crate::harness::HarnessSettings). `None` is shared by
    /// all harnesses.
    Harness(Option<HarnessId>),
    /// A [`ModelList`](crate::account::ModelList) that a machine read. Only the
    /// control plane writes it, and it goes with its account.
    Models(AccountId),
    Instructions(McpServerId),
    /// A setting there is one of: `bao_tools`, a [`BaoTools`](crate::bao::BaoTools),
    /// `git_tools`, a [`GitTools`](crate::git::GitTools),
    /// `git_tool_names`, a [`GitToolNames`](crate::git::GitToolNames),
    /// `handover`, a [`Handover`], `node_looks`, a [`NodeLooks`](crate::node_looks::NodeLooks),
    /// `notifications`, a [`Notifications`](crate::notifications::Notifications),
    /// `relays`, a [`Relays`],
    /// or `updates`, an [`Updates`](crate::updates::Updates).
    Named(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Machine {
    pub name: String,
    pub role: Role,
    pub can_change_settings: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub vnc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    ControlPlane,
    Arbiter,
    Worker,
    /// Shows chats and runs none, such as a phone.
    Viewer,
}

/// From loosest to strictest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub name: String,
    pub icon: String,
    pub colour: String,
    /// Where its chats may run, and where their transcripts may be copied.
    pub machines: BTreeSet<MachineId>,
    pub move_when_offline: bool,
    /// For chats with a folder. It has to be written out. Only `Isolated` is
    /// unreadable to versions up to protocol 5.
    #[serde(with = "folder_policy")]
    pub folder_policy: GroupPolicy,
    /// For chats without one.
    pub throwaway_policy: GroupPolicy,
    pub routes: BTreeSet<RouteId>,
    pub default_route: Option<RouteId>,
    /// The rules of single tools. They come before the server's.
    pub tools: BTreeMap<McpServerId, BTreeMap<String, Rule>>,
    /// For each tool of the server without a rule of its own, also one that the
    /// server adds later. Without it they are denied. A group that has one is
    /// unreadable to versions up to protocol 6, so they cannot save over it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub server_rules: BTreeMap<McpServerId, Rule>,
    /// The groups whose chats may read this group's transcripts. A new group
    /// lists itself, and No Group lists nobody.
    pub readers: BTreeSet<Option<GroupId>>,
}

impl Group {
    pub fn server_rule(&self, server: McpServerId) -> Rule {
        self.server_rules
            .get(&server)
            .copied()
            .unwrap_or(Rule::Deny)
    }

    /// `kind` is set for a tool of an internal server, and decides if the group
    /// has no rule for it.
    pub fn tool_rule(&self, server: McpServerId, tool: &str, kind: Option<Kind>) -> Rule {
        let own = self.tools.get(&server).and_then(|rules| rules.get(tool));
        let chosen = own.or_else(|| self.server_rules.get(&server)).copied();
        chosen.unwrap_or_else(|| kind.map_or(Rule::Deny, Kind::start_rule))
    }
}

/// What the chats of a group may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupPolicy {
    /// The policy that comes with Runtime.
    Isolated,
    /// No sandbox.
    None,
    Policy(PolicyId),
}

/// What a person chose for one chat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PlaceChoice {
    /// The chat runs on this machine only, and waits while it is offline. `None`
    /// lets Runtime choose.
    pub machine: Option<MachineId>,
    /// `None` follows the group.
    pub policy: Option<GroupPolicy>,
}

/// Writes no sandbox as `null` and a policy as its ID, as every version has.
mod folder_policy {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::GroupPolicy;
    use crate::id::PolicyId;

    #[derive(Serialize, Deserialize)]
    #[serde(untagged)]
    enum Stored {
        BuiltIn(BuiltIn),
        Own(PolicyId),
    }

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum BuiltIn {
        Isolated,
    }

    pub fn serialize<S: Serializer>(policy: &GroupPolicy, to: S) -> Result<S::Ok, S::Error> {
        let stored = match policy {
            GroupPolicy::Isolated => Some(Stored::BuiltIn(BuiltIn::Isolated)),
            GroupPolicy::None => None,
            GroupPolicy::Policy(id) => Some(Stored::Own(*id)),
        };
        stored.serialize(to)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<GroupPolicy, D::Error> {
        let stored = Option::<Stored>::deserialize(from)?;
        Ok(match stored {
            Some(Stored::BuiltIn(BuiltIn::Isolated)) => GroupPolicy::Isolated,
            None => GroupPolicy::None,
            Some(Stored::Own(id)) => GroupPolicy::Policy(id),
        })
    }
}

/// Serde reads a missing `Option` as `None`, which here would lift a limit.
fn required<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    T::deserialize(deserializer)
}

/// Steps are tried in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    pub name: String,
    pub steps: Vec<RouteStep>,
}

/// Choices that share work: the one with the most usage left is used.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteStep {
    pub choices: Vec<RouteChoice>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteChoice {
    pub harness: HarnessId,
    /// As the provider names it for an API key, and as the harness names it
    /// for a subscription.
    pub model: ModelId,
    pub account: AccountId,
    /// As the harness names it. `None` is the harness's own setting.
    pub effort: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    pub kind: AccountKind,
    /// The most that Runtime spends with an API key in a calendar month in UTC, in
    /// millionths of a US dollar and never 0. From there on the account counts as used
    /// up until the next month. An account that has one is unreadable to versions
    /// before 0.8.0, which then do not use it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_limit: Option<u64>,
}

impl Account {
    /// The account for the free models of OpenCode, which has the ID
    /// [`AccountId::OPENCODE_FREE`].
    pub fn opencode_free() -> Self {
        let harness = HarnessId::new(agents::OPENCODE.id);
        Self {
            name: agents::OPENCODE.name.to_owned(),
            kind: AccountKind::Free { harness },
            monthly_limit: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AccountKind {
    /// Signed in through this harness, on each machine that uses it.
    Subscription { harness: HarnessId },
    /// The models that this harness offers without signing in. It never uses a
    /// login or a key.
    Free { harness: HarnessId },
    /// The key is a secret of its own, and never leaves the control plane.
    ApiKey {
        address: String,
        formats: BTreeSet<ApiFormat>,
    },
}

impl AccountKind {
    /// The one harness that can use the account. `None` for an API key.
    pub fn harness(&self) -> Option<&HarnessId> {
        match self {
            Self::Subscription { harness } | Self::Free { harness } => Some(harness),
            Self::ApiKey { .. } => None,
        }
    }
}

/// A server whose tools groups may use. What it keeps secret is an
/// [`McpSecrets`](crate::mcp::McpSecrets), and is not among the settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    /// As the person typed it. Agents see a plain name made from it.
    pub name: String,
    pub kind: McpServerKind,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum McpServerKind {
    Http {
        /// The person confirmed that this server is on a private network.
        allow_private_addresses: bool,
        /// Entered by the person after registering Runtime with the server.
        client_id: Option<String>,
        /// Mentions from this router can start chats.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mentions: bool,
    },
    Program {
        command: String,
        arguments: Vec<String>,
    },
}

/// What a provider speaks and a harness accepts. Runtime never translates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiFormat {
    AnthropicMessages,
    OpenaiResponses,
    OpenaiChatCompletions,
}

/// When a chat leaves an account before it is used up.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handover {
    pub five_hours: Percent,
    pub week: Percent,
    /// Also when the largest recent step would not fit in what is left.
    pub if_next_step_may_not_fit: bool,
    #[serde(default, skip_serializing_if = "SummaryBy::is_default")]
    pub summary_by: SummaryBy,
}

/// Who sums a chat up for the model that takes over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryBy {
    /// The next model if the current one has no usage left.
    #[default]
    CurrentModel,
    NextModel,
}

impl SummaryBy {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Default for Handover {
    fn default() -> Self {
        Self {
            five_hours: Percent::whole(98),
            week: Percent::whole(99),
            if_next_step_may_not_fit: true,
            summary_by: SummaryBy::default(),
        }
    }
}

/// How machines that cannot reach each other directly are connected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relays {
    /// The network's own, tried in this order.
    pub addresses: Vec<String>,
    /// Whether public relays are used when none of these answer.
    pub use_public: bool,
}

/// The name of the question with which the ledger's leader tells an arbiter the
/// network's [`Relays`]. An empty answer means that the arbiter has saved them.
pub const RELAYS_FOR_ARBITER: &str = "relays_for_arbiter";

/// Hundredths of a percent, so 98% is 9800.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Percent(pub u32);

impl Percent {
    pub const fn whole(percent: u32) -> Self {
        Self(percent.saturating_mul(100))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub name: String,
    pub limits: Limits,
    /// Sites with a rule of their own, for [`Internet::Listed`].
    pub sites: BTreeMap<String, SiteRule>,
    pub other_sites: OtherSites,
    pub command_sets: BTreeSet<CommandSetId>,
}

impl Policy {
    /// The policy that comes with Runtime. The agent sees only the chat's folder.
    pub fn isolated() -> Self {
        Self {
            name: "Isolated".to_owned(),
            limits: Limits {
                web_search: Limit {
                    value: true,
                    choices: vec![false],
                },
                internet: fixed(Internet::Off),
                local_network: fixed(false),
                files: fixed(Files::FolderOnly),
                change_files: fixed(true),
                extra_folders: fixed(BTreeMap::new()),
                open_ports: fixed(false),
                containers: fixed(false),
                graphics_card: fixed(false),
                environment: fixed(Environment::Basic),
                memory_megabytes: fixed(Some(8 * 1024)),
                processes: fixed(Some(2_000)),
            },
            sites: BTreeMap::new(),
            other_sites: OtherSites::Deny,
            command_sets: BTreeSet::new(),
        }
    }
}

fn fixed<T>(value: T) -> Limit<T> {
    Limit {
        value,
        choices: Vec::new(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub web_search: Limit<bool>,
    pub internet: Limit<Internet>,
    pub local_network: Limit<bool>,
    pub files: Limit<Files>,
    pub change_files: Limit<bool>,
    pub extra_folders: Limit<BTreeMap<String, FolderUse>>,
    pub open_ports: Limit<bool>,
    pub containers: Limit<bool>,
    pub graphics_card: Limit<bool>,
    pub environment: Limit<Environment>,
    /// `None` is no maximum.
    pub memory_megabytes: Limit<Option<u64>>,
    pub processes: Limit<Option<u32>>,
}

/// A value, and the others a chat may choose instead. With none, it is fixed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit<T> {
    #[serde(deserialize_with = "required")]
    pub value: T,
    pub choices: Vec<T>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Internet {
    Any,
    Listed,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteRule {
    Allow,
    ReadOnly,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherSites {
    Ask,
    Deny,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    WholeMachine,
    ReadOnlyOutsideFolder,
    FolderOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderUse {
    Read,
    Change,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Environment {
    Basic,
    /// The basic ones, and these.
    Chosen(BTreeSet<String>),
    All,
}

/// What a chat chose for itself, stored in its log. `None` follows the policy.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LimitChoices {
    pub web_search: Option<bool>,
    pub internet: Option<Internet>,
    pub local_network: Option<bool>,
    pub files: Option<Files>,
    pub change_files: Option<bool>,
    pub extra_folders: Option<BTreeMap<String, FolderUse>>,
    pub open_ports: Option<bool>,
    pub containers: Option<bool>,
    pub graphics_card: Option<bool>,
    pub environment: Option<Environment>,
    #[serde(with = "nested_option", skip_serializing_if = "Option::is_none")]
    pub memory_megabytes: Option<Option<u64>>,
    #[serde(with = "nested_option", skip_serializing_if = "Option::is_none")]
    pub processes: Option<Option<u32>>,
}

mod nested_option {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<T: Serialize, S: Serializer>(
        value: &Option<Option<T>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.serialize(serializer)
    }

    pub fn deserialize<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Option<T>>, D::Error> {
        Option::deserialize(deserializer).map(Some)
    }
}

/// The rules for one tool, written once and added to any policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandSet {
    pub name: String,
    pub commands: BTreeMap<String, CommandRule>,
}

/// What one command may do. Anything not listed is refused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandRule {
    /// The exact program. `None` is the first one on the path.
    pub program: Option<String>,
    /// Nobody, if this is empty.
    pub run_by: BTreeSet<Runner>,
    /// `None` is no access.
    pub chat_folder: Option<FolderUse>,
    pub folders: BTreeMap<String, FolderUse>,
    /// The only sites it reaches.
    pub sites: BTreeSet<String>,
    /// Environment variables, on top of the basic ones.
    pub environment: BTreeSet<String>,
    pub login: Option<Login>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runner {
    Agent,
    Command(String),
}

/// A login that is already on the machine. Runtime stores where it is, and
/// never what it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Login {
    Token(TokenLogin),
    /// Opens the machine's SSH key agent to this command only.
    KeyAgent,
}

/// The command sees a placeholder. The real token is added to requests to
/// `address`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenLogin {
    pub source: LoginSource,
    /// The environment variable that holds the placeholder.
    pub variable: String,
    pub address: String,
    pub header: String,
    /// How the header holds the token.
    pub format: String,
    pub requests: Vec<RequestRule>,
    pub other_requests: Rule,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginSource {
    File(String),
    Variable(String),
    /// The output of a program, with its arguments.
    Command(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRule {
    pub method: String,
    pub path: String,
    pub rule: Rule,
}

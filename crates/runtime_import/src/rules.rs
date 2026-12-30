use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    id::{GroupId, McpServerId},
    mcp::Secret,
    settings::Rule,
};
use serde::Deserialize;
use url::Url;

/// The kinds of integration that an MCP router offers too, with the name that it gives
/// the service of such an account.
const SERVICES: [(&str, &str); 10] = [
    ("actual", "Actual"),
    ("caldav", "Calendar"),
    ("discord", "Discord"),
    ("email", "Email"),
    ("freeagent", "FreeAgent"),
    ("lastfm", "Last.fm"),
    ("paperless", "Paperless"),
    ("stoat", "Stoat"),
    ("tandoor", "Tandoor"),
    ("zulip", "Zulip"),
];

/// LiteLLM is an MCP server too.
const KINDS_WITH_ADDRESS: [&str; 2] = ["mcp", "litellm"];

/// Reads or writes, depending on the arguments of the call.
const API: &str = "api";
/// A router offers the calls of `api` that only read as a tool of their own.
const API_READ: &str = "api_read";
const KINDS_WITH_API: [&str; 2] = ["freeagent", "paperless"];

/// What Mycelium's setup export says about rules. It names every field, so an answer
/// without one is refused: the rules could then allow too much.
#[derive(Clone, Debug, Deserialize)]
pub struct Setup {
    groups: Vec<Group>,
    integrations: Vec<Integration>,
}

#[derive(Clone, Debug, Deserialize)]
struct Group {
    id: GroupId,
}

#[derive(Clone, Debug, Deserialize)]
struct Integration {
    name: String,
    kind: String,
    address: Secret,
    /// Mycelium cut off what could be a key.
    address_shortened: bool,
    enabled: bool,
    preset: Preset,
    ask: Level,
    edit: Level,
    tools: Vec<Tool>,
    blocks: Blocks,
}

/// What the preset, `ask` and `edit` come to for one tool.
#[derive(Clone, Debug, Deserialize)]
struct Tool {
    name: String,
    asks: bool,
    edits: bool,
    /// What it takes. Empty also if Mycelium does not know.
    fields: Option<BTreeSet<String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolKind {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Preset {
    AskWrites,
    AskAll,
    AskAllEdit,
    DontAsk,
}

#[derive(Clone, Debug, Deserialize)]
struct Level {
    #[serde(deserialize_with = "Option::deserialize")]
    read: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    write: Option<bool>,
    tools: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, Deserialize)]
struct Blocks {
    cloud: bool,
    zero_retention: bool,
    eu: bool,
    local: bool,
    blocked_groups: BTreeSet<GroupId>,
    #[serde(deserialize_with = "Option::deserialize")]
    only_groups: Option<BTreeSet<GroupId>>,
    limits: Vec<Limits>,
}

#[derive(Clone, Debug, Deserialize)]
struct Limits {
    group_id: GroupId,
    blocked_tools: BTreeSet<String>,
    fields: Vec<FieldLimit>,
}

#[derive(Clone, Debug, Deserialize)]
struct FieldLimit {
    field: String,
}

impl Setup {
    /// The address of each integration that is found by its address.
    pub fn addresses(&self) -> Vec<Secret> {
        let found = self
            .integrations
            .iter()
            .filter(|integration| integration.has_address() && !integration.address_shortened);
        found
            .map(|integration| integration.address.clone())
            .collect()
    }
}

/// A server that Runtime has. A router itself is not one of them, only its accounts are:
/// their tools have the rules.
#[derive(Clone, Debug)]
pub struct KnownServer {
    pub id: McpServerId,
    /// `None` for a program and for an account of a router.
    pub address: Option<Secret>,
    /// The name of the service, for an account of a router.
    pub service: Option<String>,
}

/// What one group gets, with nothing in it that Mycelium keeps secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GroupRules {
    pub servers: BTreeMap<McpServerId, ServerRules>,
    pub left_out: Vec<LeftOut>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerRules {
    /// What Mycelium calls the server.
    pub name: String,
    /// For each tool that has no rule of its own, also a later one.
    pub others: Rule,
    /// Every tool that Mycelium knows, also those with the same rule as the others.
    pub tools: BTreeMap<String, Rule>,
    /// How many of these rules, `others` among them, are stricter than in Mycelium.
    pub stricter: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    /// What Mycelium calls the server.
    pub server: String,
    pub reason: Reason,
    /// How many rules it concerns. The rule for a server's other tools counts as one.
    pub rules: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reason {
    /// Runtime does not have the server, so none of its rules are here.
    ServerMissing,
    /// Mycelium does not give the whole address, because it can hold a key, so none of its
    /// rules are here.
    AddressShortened,
    /// More than one server of Runtime fits, or more than one of Mycelium fits the same
    /// one, so none of its rules are here.
    SeveralServers,
    /// Only some values of a field are allowed. The rules are stricter instead.
    FieldLimits,
    /// A person edits the answer before the agent gets it. The rules are stricter instead.
    EditedAnswers,
    /// Blocked for some kinds of model. The rules are stricter instead.
    KindsOfModel,
}

/// The rules of each group and of No Group, by Mycelium's group IDs. No tool may do more
/// than in Mycelium: where a rule has no equal here, the next stricter one takes its place.
pub fn read_rules(setup: &Setup, known: &[KnownServer]) -> BTreeMap<Option<GroupId>, GroupRules> {
    let matches = find_matches(&setup.integrations, known);
    let groups = setup.groups.iter().map(|group| Some(group.id));
    let groups = groups.chain([None]);
    groups
        .map(|group| {
            let mut rules = GroupRules::default();
            for (integration, found) in setup.integrations.iter().zip(&matches) {
                rules.add(integration, *found, group);
            }

            (group, rules)
        })
        .collect()
}

fn find_matches(
    integrations: &[Integration],
    known: &[KnownServer],
) -> Vec<Result<McpServerId, Reason>> {
    let fitting: Vec<Vec<McpServerId>> = integrations
        .iter()
        .map(|integration| {
            let fitting = known.iter().filter(|known| integration.is(known));
            fitting.map(|known| known.id).collect()
        })
        .collect();
    let integrations = integrations.iter().zip(&fitting);
    integrations
        .map(|(integration, found)| match found.as_slice() {
            [] if integration.has_address() && integration.address_shortened => {
                Err(Reason::AddressShortened)
            }
            [] => Err(Reason::ServerMissing),
            [only] if fitting.iter().flatten().filter(|id| *id == only).count() == 1 => Ok(*only),
            _ => Err(Reason::SeveralServers),
        })
        .collect()
}

impl GroupRules {
    fn add(
        &mut self,
        integration: &Integration,
        found: Result<McpServerId, Reason>,
        group: Option<GroupId>,
    ) {
        let (rules, losses) = integration.rules_in(group);
        let losses = match found {
            Ok(id) => {
                self.servers.insert(id, rules);
                losses
            }
            Err(Reason::ServerMissing) if rules.deny_all() => return,
            Err(reason) => BTreeMap::from([(reason, rules.tools.len() + 1)]),
        };
        self.left_out
            .extend(losses.into_iter().map(|(reason, rules)| LeftOut {
                server: integration.name.clone(),
                reason,
                rules,
            }));
    }
}

impl ServerRules {
    fn deny_all(&self) -> bool {
        let mut rules = self.tools.values().chain([&self.others]);
        rules.all(|rule| *rule == Rule::Deny)
    }
}

impl Integration {
    fn has_address(&self) -> bool {
        KINDS_WITH_ADDRESS.contains(&self.kind.as_str())
    }

    fn has_api(&self) -> bool {
        KINDS_WITH_API.contains(&self.kind.as_str())
    }

    fn is(&self, known: &KnownServer) -> bool {
        if self.has_address() {
            let known = known.address.as_ref();
            let known = known.filter(|_| !self.address_shortened);
            return known.is_some_and(|known| is_same_server(&self.address, known));
        }

        let service = SERVICES.iter().find(|(kind, _)| *kind == self.kind);
        service.is_some_and(|(_, name)| {
            let shown = known.service.as_deref();
            shown.is_some_and(|shown| shown.trim().eq_ignore_ascii_case(name))
        })
    }

    fn rules_in(&self, group: Option<GroupId>) -> (ServerRules, BTreeMap<Reason, usize>) {
        let is_blocked = !self.enabled || self.blocks.is_blocked_in(group);
        let mut losses = BTreeMap::<Reason, usize>::new();
        let mut stricter = 0;
        let mut rule_of = |tool: Option<&str>| {
            if is_blocked {
                return Rule::Deny;
            }

            let (rule, reasons) = self.rule(tool, group);
            stricter += usize::from(!reasons.is_empty());
            for reason in reasons {
                *losses.entry(reason).or_default() += 1;
            }

            rule
        };
        let others = rule_of(None);
        let tools = self.tool_names().into_iter();
        let tools = tools
            .map(|tool| (tool.to_owned(), rule_of(Some(tool))))
            .collect();
        let name = self.name.clone();
        (
            ServerRules {
                name,
                others,
                tools,
                stricter,
            },
            losses,
        )
    }

    /// `None` stands for every tool that Mycelium does not name.
    fn rule(&self, tool: Option<&str>, group: Option<GroupId>) -> (Rule, Vec<Reason>) {
        let (tool, kinds) = match tool {
            Some(API_READ) if self.has_api() => (Some(API), &[ToolKind::Read][..]),
            _ => (tool, &[ToolKind::Read, ToolKind::Write][..]),
        };
        let limits = self.blocks.limits_in(group);
        if tool.is_some_and(|tool| limits.is_some_and(|limits| limits.blocked_tools.contains(tool)))
        {
            return (Rule::Deny, Vec::new());
        }

        let (asks, edits) = self.asks_and_edits(tool, kinds);
        let is_limited = limits.is_some_and(|limits| {
            let mut limits = limits.fields.iter();
            limits.any(|limit| self.can_take(tool, &limit.field))
        });
        let reasons: Vec<Reason> = [
            (is_limited, Reason::FieldLimits),
            (edits, Reason::EditedAnswers),
            (self.blocks.has_model_blocks(), Reason::KindsOfModel),
        ]
        .into_iter()
        .filter_map(|(applies, reason)| applies.then_some(reason))
        .collect();

        let rule = match (asks, reasons.is_empty()) {
            (false, true) => Rule::Allow,
            (true, false) => Rule::Deny,
            _ => Rule::Ask,
        };
        (rule, reasons)
    }

    fn listed(&self, tool: Option<&str>) -> Option<&Tool> {
        let mut listed = self.tools.iter();
        listed.find(|listed| Some(&*listed.name) == tool)
    }

    fn can_take(&self, tool: Option<&str>, field: &str) -> bool {
        let fields = self.listed(tool).and_then(|tool| tool.fields.as_ref());
        let fields = fields.filter(|fields| !fields.is_empty());
        fields.is_none_or(|fields| fields.contains(field))
    }

    /// `kinds` decides only for a tool whose calls can be of either.
    fn asks_and_edits(&self, tool: Option<&str>, kinds: &[ToolKind]) -> (bool, bool) {
        let listed = self.listed(tool);
        if let Some(listed) = listed.filter(|listed| !self.has_api() || listed.name != API) {
            return (listed.asks, listed.edits);
        }

        (
            kinds.iter().any(|kind| self.asks(tool, *kind)),
            kinds.iter().any(|kind| self.edits(tool, *kind)),
        )
    }

    /// Also the tools that only a rule names, because the server can offer them again.
    fn tool_names(&self) -> BTreeSet<&str> {
        let limits = self.blocks.limits.iter();
        let blocked = limits.flat_map(|limits| &limits.blocked_tools);
        let ruled = self.ask.tools.keys().chain(self.edit.tools.keys());
        let ruled = ruled.filter(|tool| !self.is_resource(tool));
        let listed = self.tools.iter().map(|tool| &tool.name);
        let names = listed.chain(ruled).chain(blocked).map(String::as_str);
        names.chain(self.has_api().then_some(API_READ)).collect()
    }

    /// Mycelium keeps a rule for some calls of `api` as `api POST applications`.
    fn is_resource(&self, tool: &str) -> bool {
        self.kind == "coolify" && tool.starts_with("api ")
    }

    fn asks(&self, tool: Option<&str>, kind: ToolKind) -> bool {
        self.ask.chosen(tool, kind).unwrap_or(match self.preset {
            Preset::AskWrites => kind == ToolKind::Write,
            Preset::AskAll | Preset::AskAllEdit => true,
            Preset::DontAsk => false,
        })
    }

    fn edits(&self, tool: Option<&str>, kind: ToolKind) -> bool {
        let chosen = self.edit.chosen(tool, kind);
        chosen.unwrap_or(self.preset == Preset::AskAllEdit)
    }
}

impl Level {
    fn chosen(&self, tool: Option<&str>, kind: ToolKind) -> Option<bool> {
        let own = tool.and_then(|tool| self.tools.get(tool)).copied();
        own.or(match kind {
            ToolKind::Read => self.read,
            ToolKind::Write => self.write,
        })
    }
}

impl Blocks {
    fn is_blocked_in(&self, group: Option<GroupId>) -> bool {
        let is_group_blocked = match (&self.only_groups, group) {
            (Some(chosen), group) => group.is_none_or(|group| !chosen.contains(&group)),
            (None, Some(group)) => self.blocked_groups.contains(&group),
            (None, None) => false,
        };
        let is_every_model_blocked = self.cloud && self.zero_retention && self.eu && self.local;
        is_group_blocked || is_every_model_blocked
    }

    fn has_model_blocks(&self) -> bool {
        self.cloud || self.zero_retention || self.eu || self.local
    }

    fn limits_in(&self, group: Option<GroupId>) -> Option<&Limits> {
        let mut limits = self.limits.iter();
        limits.find(|limits| Some(limits.group_id) == group)
    }
}

/// Whether both addresses lead to one server, whatever their logins and queries are. An
/// address that cannot be read is no server.
pub fn is_same_server(one: &Secret, other: &Secret) -> bool {
    let one = place(one);
    one.is_some() && one == place(other)
}

/// An address without its login, query and fragment.
fn place(address: &Secret) -> Option<(String, String, Option<u16>, String)> {
    let address = Url::parse(address.expose()).ok()?;
    let host = address.host_str()?.to_owned();
    let path = address.path().trim_end_matches('/').to_owned();
    let port = address.port_or_known_default();
    Some((address.scheme().to_owned(), host, port, path))
}

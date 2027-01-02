//! What a chat can run with: its group, and the routes, machines and policies of each.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use runtime_protocol::{
    account::AccountModels,
    git::{Forge, GIT_TOOL_NAMES, GIT_TOOLS, GitTool, GitToolNames, GitTools, Repository},
    id::{AccountId, GitToolId, GroupId, MachineId, McpServerId, ModelId, PolicyId, RouteId},
    log::{AgentChoice, ChatFolder},
    node_looks::{NodeLook, NodeLooks},
    raw::RawJson,
    settings::{
        Group, GroupPolicy, Limit, LimitChoices, Limits, Machine, McpServer, PlaceChoice, Policy,
        Role, Route, RouteChoice, Rule, SettingId,
    },
};

use crate::limits;

/// Parts of the address of a server that are a page of it, not its owner.
const PAGES: [&str; 19] = [
    "about",
    "admin",
    "apps",
    "collections",
    "dashboard",
    "explore",
    "features",
    "groups",
    "help",
    "login",
    "marketplace",
    "notifications",
    "orgs",
    "projects",
    "search",
    "settings",
    "sponsors",
    "topics",
    "users",
];

/// The sandbox of a chat.
#[derive(Clone)]
pub struct Sandbox {
    /// Those to choose from. The one of the chat's group comes first.
    pub policies: Vec<(String, GroupPolicy)>,
    pub used: GroupPolicy,
    pub limits: Limits,
    /// What the chat chooses of what the limits offer.
    pub choices: LimitChoices,
}

#[derive(Default)]
pub struct Network {
    /// By name, with No Group last.
    groups: Vec<(Option<GroupId>, Group)>,
    routes: BTreeMap<RouteId, Route>,
    policies: BTreeMap<PolicyId, Policy>,
    machines: BTreeMap<MachineId, Machine>,
    node_looks: NodeLooks,
    mcp_servers: BTreeMap<McpServerId, McpServer>,
    git_tools: GitTools,
    git_tool_names: GitToolNames,
}

impl Network {
    pub fn new(settings: Vec<(SettingId, RawJson)>) -> Self {
        let mut network = Self::default();
        for (id, value) in settings {
            match id {
                SettingId::Group(id) => {
                    network
                        .groups
                        .extend(value.read().ok().map(|group| (id, group)));
                }
                SettingId::Route(id) => {
                    network
                        .routes
                        .extend(value.read().ok().map(|route| (id, route)));
                }
                SettingId::Policy(id) => {
                    network
                        .policies
                        .extend(value.read().ok().map(|policy| (id, policy)));
                }
                SettingId::Machine(id) => {
                    network
                        .machines
                        .extend(value.read().ok().map(|machine| (id, machine)));
                }
                SettingId::McpServer(id) => {
                    network
                        .mcp_servers
                        .extend(value.read().ok().map(|server| (id, server)));
                }
                SettingId::Named(name) if name == GIT_TOOLS => {
                    network.git_tools = value.read().unwrap_or_default();
                }
                SettingId::Named(name) if name == GIT_TOOL_NAMES => {
                    network.git_tool_names = value.read().unwrap_or_default();
                }
                id if id == NodeLooks::setting_id() => {
                    network.node_looks = value.read().unwrap_or_default();
                }
                _ => {}
            }
        }

        network
            .groups
            .sort_by_key(|(id, group)| (id.is_none(), group.name.to_lowercase()));
        network
    }

    pub fn groups(&self) -> &[(Option<GroupId>, Group)] {
        &self.groups
    }

    pub fn group(&self, id: Option<GroupId>) -> Option<&Group> {
        let mut groups = self.groups.iter();
        groups
            .find(|(known, _)| *known == id)
            .map(|(_, group)| group)
    }

    /// `None` if Runtime does not know the machine.
    pub fn role(&self, machine: &MachineId) -> Option<Role> {
        self.machines.get(machine).map(|machine| machine.role)
    }

    /// What a machine is shown as.
    pub fn node_look(&self, machine: &MachineId) -> NodeLook {
        self.node_looks.of(machine, self.role(machine))
    }

    pub fn may_change_settings(&self, machine: &MachineId) -> bool {
        let known = self.machines.get(machine);
        known.is_some_and(|known| known.can_change_settings)
    }

    /// `None` for a server that is not among the settings.
    pub fn mcp_server_name(&self, server: McpServerId) -> Option<&str> {
        let known = self.mcp_servers.get(&server);
        known.map(|known| known.name.as_str())
    }

    pub fn has_routes(&self) -> bool {
        !self.routes.is_empty()
    }

    /// Whether chats of the group may use the route, and `only` is part of it.
    pub fn allows(
        &self,
        group: Option<GroupId>,
        route: RouteId,
        only: Option<&AgentChoice>,
    ) -> bool {
        let mut allowed = self.routes_of(group).into_iter();
        let route = allowed.find(|(id, _)| *id == route);
        route.is_some_and(|(_, route)| {
            only.is_none_or(|only| {
                choices(route).any(|choice| {
                    let model = only.model.as_ref();
                    choice.harness == only.harness
                        && model.is_none_or(|model| *model == choice.model)
                })
            })
        })
    }

    pub fn route(&self, id: RouteId) -> Option<&Route> {
        self.routes.get(&id)
    }

    /// Those that chats of the group may use, by name.
    pub fn routes_of(&self, group: Option<GroupId>) -> Vec<(RouteId, &Route)> {
        let allowed = self.group(group).into_iter();
        let allowed = allowed.flat_map(|group| &group.routes);
        let mut routes: Vec<_> = allowed
            .filter_map(|id| Some((*id, self.routes.get(id)?)))
            .collect();
        routes.sort_by_key(|(_, route)| route.name.to_lowercase());
        routes
    }

    /// The Git servers that chats of the group may clone from, by address.
    pub fn git_tools_of(&self, group: Option<GroupId>) -> Vec<(GitToolId, &GitTool)> {
        let mut tools: Vec<(GitToolId, &GitTool)> = self
            .git_tools
            .0
            .iter()
            .filter(|(_, tool)| tool.rules_of(group).fetch != Rule::Deny)
            .map(|(id, tool)| (*id, tool))
            .collect();
        tools.sort_by_key(|(_, tool)| tool.address.to_lowercase());
        tools
    }

    /// What people call each Git server: its name, or its host if it has none.
    pub fn git_tool_names(&self) -> BTreeMap<GitToolId, String> {
        self.git_tools
            .called(&self.git_tool_names, |tool| tool.host().to_owned())
    }

    /// The repository whose link the whole of `text` is, if chats of the group may
    /// clone from its server.
    pub fn repository_at(&self, group: Option<GroupId>, text: &str) -> Option<Repository> {
        let text = text.trim();
        let after_scheme = text.split_once("://").map_or(text, |(_, rest)| rest);
        let has_login = after_scheme
            .split_once('@')
            .is_some_and(|(before, _)| before.contains(':'));
        let is_plain = !text.contains(['?', '#']) && !text.contains(char::is_whitespace);
        if !is_plain || has_login {
            return None;
        }

        let mut tools = self.git_tools_of(group).into_iter();
        tools.find_map(|(tool, known)| {
            let after = |prefix: &str| {
                let (start, rest) = text.split_at_checked(prefix.len())?;
                start.eq_ignore_ascii_case(prefix).then_some(rest)
            };
            let address = known.address.trim_end_matches('/');
            let web = after(address).and_then(|rest| rest.strip_prefix('/'));
            let mut ssh = known.ssh_addresses.iter();
            let path = web.or_else(|| ssh.find_map(|ssh| after(ssh.as_str())))?;
            let path = path.strip_suffix('/').unwrap_or(path);
            let path = path.strip_suffix(".git").unwrap_or(path);
            let parts: Vec<&str> = path.split('/').collect();
            let is_named = parts.iter().all(|part| {
                let is_letter =
                    |letter: char| letter.is_ascii_alphanumeric() || "._-".contains(letter);
                !part.is_empty() && *part != "." && *part != ".." && part.chars().all(is_letter)
            });
            let has_enough = match known.forge {
                Forge::GitHub => parts.len() == 2,
                Forge::GitLab => parts.len() >= 2 && !parts.contains(&"-"),
            };
            let first = parts.first()?.to_lowercase();
            if !is_named || !has_enough || PAGES.contains(&first.as_str()) {
                return None;
            }

            Some(Repository {
                tool,
                address: format!("{address}/{path}"),
            })
        })
    }

    pub fn default_route(&self, group: Option<GroupId>) -> Option<RouteId> {
        let route = self.group(group)?.default_route?;
        self.routes.contains_key(&route).then_some(route)
    }

    /// Whether chats of the group may run on the machine.
    pub fn may_run_on(&self, group: Option<GroupId>, machine: &MachineId) -> bool {
        let known = self.machines.get(machine);
        let runs_chats =
            known.is_some_and(|known| matches!(known.role, Role::ControlPlane | Role::Worker));
        let group = self.group(group);
        runs_chats && group.is_some_and(|group| group.machines.contains(machine))
    }

    /// `None` if Runtime does not know the group.
    pub fn sandbox(
        &self,
        group: Option<GroupId>,
        folder: &ChatFolder,
        place: &PlaceChoice,
        choices: &LimitChoices,
    ) -> Option<Sandbox> {
        let group = self.group(group)?;
        let of_group = match folder {
            ChatFolder::Chosen(_) => group.folder_policy,
            ChatFolder::Throwaway => group.throwaway_policy,
        };
        let own = self.policies.iter();
        let mut own: Vec<_> = own
            .map(|(id, policy)| (policy.name.clone(), GroupPolicy::Policy(*id)))
            .collect();
        own.sort_by_key(|(name, _)| name.to_lowercase());
        let mut policies = vec![(Policy::isolated().name, GroupPolicy::Isolated)];
        policies.extend(own);
        policies.push(("No sandbox".to_owned(), GroupPolicy::None));
        policies.sort_by_key(|(_, policy)| *policy != of_group);

        let used = place.policy.unwrap_or(of_group);
        let limits = self.limits(used);
        let choices = limits::offered(&limits, choices.clone());
        Some(Sandbox {
            policies,
            used,
            limits,
            choices,
        })
    }

    /// A policy that is gone offers nothing. Without a sandbox, a chat can still do
    /// without web search.
    fn limits(&self, policy: GroupPolicy) -> Limits {
        let isolated = Policy::isolated().limits;
        let known = match policy {
            GroupPolicy::Isolated => return isolated,
            GroupPolicy::None => None,
            GroupPolicy::Policy(id) => self.policies.get(&id),
        };
        let is_open = policy == GroupPolicy::None;
        known.map_or_else(
            || Limits {
                web_search: Limit {
                    value: true,
                    choices: is_open.then_some(false).into_iter().collect(),
                },
                ..isolated
            },
            |known| known.limits.clone(),
        )
    }

    /// The accounts of models in routes whose names are not known.
    pub fn accounts_to_name(&self, known: &ModelNames) -> BTreeSet<AccountId> {
        self.routes
            .values()
            .flat_map(choices)
            .filter(|choice| known.get(choice.account, &choice.model).is_none())
            .map(|choice| choice.account)
            .collect()
    }
}

/// In the order in which they are tried.
pub fn choices(route: &Route) -> impl Iterator<Item = &RouteChoice> {
    route.steps.iter().flat_map(|step| &step.choices)
}

/// Limits a chat to this part of its route.
pub fn only(choice: &RouteChoice) -> AgentChoice {
    AgentChoice {
        harness: choice.harness.clone(),
        model: Some(choice.model.clone()),
    }
}

/// The names that accounts have for their models.
#[derive(Default)]
pub struct ModelNames(HashMap<(AccountId, ModelId), String>);

impl ModelNames {
    pub fn add(&mut self, read: AccountModels) {
        let models = read.models.into_iter().flatten();
        self.0
            .extend(models.map(|model| ((read.account, model.model), model.name)));
    }

    pub fn get(&self, account: AccountId, model: &ModelId) -> Option<&str> {
        self.0.get(&(account, model.clone())).map(String::as_str)
    }
}

#[cfg(test)]
mod tests {
    use runtime_protocol::{
        git::GIT_TOOLS,
        id::{GroupId, MachineId},
        node_looks::{NodeLook, NodeLooks},
        raw::RawJson,
        settings::SettingId,
    };
    use serde_json::json;

    use super::Network;

    fn network() -> Network {
        let tools = json!({
            "0198a000-0000-7000-8000-000000000001": {
                "forge": "gitlab",
                "address": "https://git.example.com",
                "ssh_addresses": [],
                "rules": {
                    "0198a000-0000-7000-8000-000000000002": {
                        "fetch": "ask",
                        "push": "ask",
                        "delete": "deny"
                    }
                },
                "no_group_rules": { "fetch": "deny", "push": "deny", "delete": "deny" }
            },
            "0198a000-0000-7000-8000-000000000004": {
                "forge": "github",
                "address": "https://git.test",
                "ssh_addresses": ["git@git.test:", "ssh://git@git.test/"],
                "rules": {
                    "0198a000-0000-7000-8000-000000000002": {
                        "fetch": "allow",
                        "push": "allow",
                        "delete": "allow"
                    }
                },
                "no_group_rules": { "fetch": "allow", "push": "deny", "delete": "deny" }
            },
            "0198a000-0000-7000-8000-000000000005": {
                "forge": "gitlab",
                "address": "https://git2.example.com",
                "ssh_addresses": [],
                "rules": {
                    "0198a000-0000-7000-8000-000000000002": {
                        "fetch": "deny",
                        "push": "deny",
                        "delete": "deny"
                    }
                },
                "no_group_rules": { "fetch": "deny", "push": "deny", "delete": "deny" }
            }
        });
        let setting = RawJson::of(&tools).unwrap();
        Network::new(vec![(SettingId::Named(GIT_TOOLS.to_owned()), setting)])
    }

    fn addresses(network: &Network, group: Option<&str>) -> Vec<String> {
        let group = group.map(|group| group.parse::<GroupId>().unwrap());
        let tools = network.git_tools_of(group);
        tools.iter().map(|(_, tool)| tool.address.clone()).collect()
    }

    #[test]
    fn a_git_server_is_offered_only_to_a_group_that_may_fetch_from_it() {
        let network = network();
        let work = Some("0198a000-0000-7000-8000-000000000002");
        assert_eq!(
            addresses(&network, work),
            ["https://git.example.com", "https://git.test"],
            "Ask and Allow, by address"
        );

        let home = Some("0198a000-0000-7000-8000-000000000003");
        assert_eq!(addresses(&network, home), [""; 0], "a group without rules");
        let no_group = addresses(&network, None);
        assert_eq!(no_group, ["https://git.test"], "No Group");
    }

    #[test]
    fn a_node_is_shown_as_a_person_chose_or_by_its_role() {
        let [atlas, orion, willow] = ["atlas", "orion", "willow"].map(MachineId::new);
        let node = |role: &str| {
            let node = json!({ "name": "node", "role": role, "can_change_settings": false });
            RawJson::of(&node).unwrap()
        };
        let looks = json!({ "atlas": { "icon": "laptop", "colour": "blue" } });
        let network = Network::new(vec![
            (SettingId::Machine(atlas.clone()), node("worker")),
            (SettingId::Machine(orion.clone()), node("worker")),
            (SettingId::Machine(willow.clone()), node("viewer")),
            (NodeLooks::setting_id(), RawJson::of(&looks).unwrap()),
        ]);
        let shown = [&atlas, &orion, &willow].map(|node| {
            let NodeLook { icon, colour } = network.node_look(node);
            format!("{colour} {icon}")
        });
        assert_eq!(shown, ["blue laptop", "grey server", "grey phone"]);
    }

    fn link(network: &Network, group: Option<&str>, text: &str) -> Option<String> {
        let group = group.map(|group| group.parse::<GroupId>().unwrap());
        network
            .repository_at(group, text)
            .map(|repository| repository.address)
    }

    #[test]
    fn only_a_whole_link_to_a_repository_of_the_group_is_one() {
        let network = network();
        let work = Some("0198a000-0000-7000-8000-000000000002");
        let accepted = [
            (
                "https://git.example.com/studio/harbour",
                "https://git.example.com/studio/harbour",
            ),
            (
                "https://git.example.com/studio/web/harbour",
                "https://git.example.com/studio/web/harbour",
            ),
            (
                "https://GIT.Example.com/studio/harbour.git",
                "https://git.example.com/studio/harbour",
            ),
            (
                "  https://git.example.com/studio/harbour/  ",
                "https://git.example.com/studio/harbour",
            ),
            (
                "https://git.test/sam/harvest",
                "https://git.test/sam/harvest",
            ),
            ("git@git.test:sam/harvest", "https://git.test/sam/harvest"),
            (
                "ssh://git@git.test/sam/harvest.git",
                "https://git.test/sam/harvest",
            ),
        ];
        for (text, address) in accepted {
            assert_eq!(
                link(&network, work, text).as_deref(),
                Some(address),
                "{text:?}"
            );
        }

        let refused = [
            "https://git.example.com/studio",
            "https://git.example.com/studio/-/harbour",
            "https://git.example.com/settings/profile",
            "https://git.example.com/studio/harbour?tab=readme",
            "https://git.example.com/studio/harbour#readme",
            "https://sam:token@git.example.com/studio/harbour",
            "Look at https://git.example.com/studio/harbour",
            "https://git.test/studio/web/harbour",
            "https://git.example.com/studio/har bour",
            "https://git.example.com/studio/../harbour",
            "harbour",
        ];
        for text in refused {
            assert_eq!(link(&network, work, text), None, "{text:?}");
        }

        assert_eq!(
            link(&network, work, "https://git2.example.com/studio/harbour"),
            None,
            "a server that the group may not clone from"
        );
        assert_eq!(
            link(&network, None, "https://git.example.com/studio/harbour"),
            None,
            "No Group may not clone from it"
        );
    }
}

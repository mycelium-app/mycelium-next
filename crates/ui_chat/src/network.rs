//! What a chat can run with: its group, and the routes, machines and policies of each.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use runtime_protocol::{
    account::AccountModels,
    id::{AccountId, GroupId, MachineId, McpServerId, ModelId, PolicyId, RouteId},
    log::{AgentChoice, ChatFolder},
    raw::RawJson,
    settings::{
        Group, GroupPolicy, Limit, LimitChoices, Limits, Machine, McpServer, PlaceChoice, Policy,
        Role, Route, RouteChoice, SettingId,
    },
};

use crate::limits;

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
    mcp_servers: BTreeMap<McpServerId, McpServer>,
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

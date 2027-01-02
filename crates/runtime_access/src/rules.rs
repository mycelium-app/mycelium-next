use std::collections::BTreeMap;

use runtime_protocol::{
    id::{CommandSetId, GroupId, MachineId, PolicyId, RouteId, Term},
    log::{AgentChoice, ChatFolder},
    raw::RawJson,
    settings::{
        CommandRule, CommandSet, Group, GroupPolicy, LimitChoices, Machine, PlaceChoice, Policy,
        Role, Route, RouteStep,
    },
};

use crate::{ChatAccess, ChatPolicy, OwnedChat, Refusal, Setting, policy::apply_choices};

/// The settings that decide access, as the ledger holds them.
#[derive(Clone, Debug, Default)]
pub struct StoredSettings {
    pub machines: BTreeMap<MachineId, RawJson>,
    /// `None` is No Group.
    pub groups: BTreeMap<Option<GroupId>, RawJson>,
    pub routes: BTreeMap<RouteId, RawJson>,
    pub policies: BTreeMap<PolicyId, RawJson>,
    pub command_sets: BTreeMap<CommandSetId, RawJson>,
}

/// Why a chat needs a machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move<'a> {
    /// It starts, or a person moves it.
    ByPerson,
    OutOfUsage {
        machine: &'a MachineId,
        keep_working_offline: bool,
    },
    MachineLost {
        keep_working_offline: bool,
    },
}

/// `None` is a setting this version cannot read.
type Settings<Id, Value> = BTreeMap<Id, Option<Value>>;

#[derive(Clone, Debug)]
pub struct Rules {
    machines: Settings<MachineId, Machine>,
    groups: Settings<Option<GroupId>, Group>,
    routes: Settings<RouteId, Route>,
    policies: Settings<PolicyId, Policy>,
    command_sets: Settings<CommandSetId, CommandSet>,
}

impl Rules {
    pub fn read(stored: &StoredSettings) -> Self {
        Self {
            machines: read_all(&stored.machines),
            groups: read_all(&stored.groups),
            routes: read_all(&stored.routes),
            policies: read_all(&stored.policies),
            command_sets: read_all(&stored.command_sets),
        }
    }

    /// Checks that `caller`, the machine the connection proved, runs the chat
    /// it speaks for. It still does after its group stopped allowing it, until the chat has
    /// moved.
    pub fn identify(
        &self,
        caller: &MachineId,
        chat: &OwnedChat,
        claimed_term: Term,
    ) -> Result<ChatAccess<'_>, Refusal> {
        self.can_run_chats(caller)?;
        if chat.owner != *caller {
            return Err(Refusal::NotTheOwner(caller.clone()));
        }

        if chat.term != claimed_term {
            return Err(Refusal::WrongTerm);
        }

        Ok(ChatAccess {
            rules: self,
            chat: chat.chat,
            group_id: chat.group,
            group: self.group(chat.group)?,
        })
    }

    /// Whether a machine may run a group's chats and hold copies of them.
    pub fn may_host(&self, group: Option<GroupId>, machine: &MachineId) -> Result<(), Refusal> {
        self.can_run_chats(machine)?;
        let allowed = self.group(group)?.machines.contains(machine);
        if allowed {
            Ok(())
        } else {
            Err(Refusal::MachineNotAllowed(machine.clone()))
        }
    }

    fn can_run_chats(&self, machine: &MachineId) -> Result<(), Refusal> {
        match self.machine(machine)?.role {
            Role::ControlPlane | Role::Worker => Ok(()),
            _ => Err(Refusal::CannotRunChats(machine.clone())),
        }
    }

    /// The machines a chat may go to, whether or not they are online. `only` is the
    /// machine that a person chose for it. It goes there when a turn starts,
    /// whatever the group says about moving, and nowhere else. A machine that the group
    /// stopped allowing keeps none of its chats, whatever the group says. After
    /// [`Move::MachineLost`] the lost machine can be among them.
    pub fn hosts(
        &self,
        group_id: Option<GroupId>,
        only: Option<&MachineId>,
        reason: Move<'_>,
    ) -> Result<Vec<MachineId>, Refusal> {
        let group = self.group(group_id)?;
        let mut hosts: Vec<MachineId> = group
            .machines
            .iter()
            .filter(|machine| only.is_none_or(|only| only == *machine))
            .filter(|machine| self.may_host(group_id, machine).is_ok())
            .cloned()
            .collect();
        match reason {
            Move::OutOfUsage {
                machine,
                keep_working_offline,
            } if only.is_none()
                && group.machines.contains(machine)
                && (keep_working_offline || !group.move_when_offline) =>
            {
                hosts.retain(|host| host == machine);
            }
            Move::MachineLost {
                keep_working_offline,
            } if keep_working_offline || !group.move_when_offline => {
                hosts.clear();
            }
            _ => {}
        }

        Ok(hosts)
    }

    /// Whether a person on this machine may read and use all of a group's chats.
    pub fn may_open(&self, group: Option<GroupId>, machine: &MachineId) -> Result<(), Refusal> {
        match self.machine(machine)?.role {
            Role::Viewer | Role::ControlPlane => self.group(group).map(drop),
            _ => self.may_host(group, machine),
        }
    }

    /// Whether a person on this machine may read and use one chat. The machine that runs it
    /// may until the chat has moved, also if the group stopped allowing that machine.
    pub fn may_open_chat(
        &self,
        group: Option<GroupId>,
        owner: &MachineId,
        machine: &MachineId,
    ) -> Result<(), Refusal> {
        if owner == machine {
            return self.can_run_chats(machine);
        }

        self.may_open(group, machine)
    }

    /// Whether a worker follows this machine's instructions as the control plane,
    /// such as to take a chat over. What a person asks of a chat needs
    /// [`Rules::may_open`] instead.
    pub fn may_instruct(&self, machine: &MachineId) -> Result<(), Refusal> {
        if self.machine(machine)?.role == Role::ControlPlane {
            Ok(())
        } else {
            Err(Refusal::NotControlPlane(machine.clone()))
        }
    }

    /// The steps of a route a chat may use, or of its group's default route.
    /// With `agent`, only the choices that match it. `None` is No Group
    /// without routes, whose chats use the login a harness already has on their
    /// machine.
    pub fn route_steps(
        &self,
        group: Option<GroupId>,
        route: Option<RouteId>,
        agent: Option<&AgentChoice>,
    ) -> Result<Option<Vec<RouteStep>>, Refusal> {
        let is_no_group = group.is_none();
        let group = self.group(group)?;
        let has_routes = !group.routes.is_empty() || group.default_route.is_some();
        if is_no_group && !has_routes && route.is_none() {
            return Ok(None);
        }

        let route = route
            .or(group.default_route)
            .ok_or(Refusal::NoDefaultRoute)?;
        if !group.routes.contains(&route) {
            return Err(Refusal::RouteNotAllowed(route));
        }

        let mut steps = self.route(route)?.steps.clone();
        if let Some(agent) = agent {
            for step in &mut steps {
                step.choices.retain(|choice| {
                    let model_matches = agent
                        .model
                        .as_ref()
                        .is_none_or(|model| *model == choice.model);
                    choice.harness == agent.harness && model_matches
                });
            }

            steps.retain(|step| !step.choices.is_empty());
            if steps.is_empty() {
                return Err(Refusal::NotInRoute);
            }
        }

        Ok(Some(steps))
    }

    /// The policy a chat runs with. `None` is no sandbox, where of `choices` only web
    /// search applies. `chosen` is what a person chose for this chat in place of the
    /// group's policy.
    pub fn policy(
        &self,
        group: Option<GroupId>,
        folder: &ChatFolder,
        chosen: Option<GroupPolicy>,
        choices: &LimitChoices,
    ) -> Result<Option<ChatPolicy>, Refusal> {
        let applied = self.apply_policy(group, folder, chosen, choices)?;
        Ok(applied.map(|(policy, _refused)| policy))
    }

    /// The policy for a chat of this group if nobody knows whether its folder was
    /// chosen. It is one that both kinds of chat have, or the one with a sandbox if the
    /// other has none. Between two different sandboxes it is `Isolated`, which opens
    /// neither the internet nor another folder.
    pub fn stricter_policy(&self, group: Option<GroupId>) -> Result<GroupPolicy, Refusal> {
        let group = self.group(group)?;
        let stricter = match (group.folder_policy, group.throwaway_policy) {
            (one, other) if one == other => one,
            (GroupPolicy::None, sandbox) | (sandbox, GroupPolicy::None) => sandbox,
            _ => GroupPolicy::Isolated,
        };
        Ok(stricter)
    }

    /// Whether a person may give a chat these limits.
    pub fn may_choose(
        &self,
        group: Option<GroupId>,
        folder: &ChatFolder,
        chosen: Option<GroupPolicy>,
        choices: &LimitChoices,
    ) -> Result<(), Refusal> {
        let Some((_policy, refused)) = self.apply_policy(group, folder, chosen, choices)? else {
            let only_web_search = LimitChoices {
                web_search: choices.web_search,
                ..LimitChoices::default()
            };
            return if *choices == only_web_search {
                Ok(())
            } else {
                Err(Refusal::NoPolicy)
            };
        };

        match refused.first() {
            Some(limit) => Err(Refusal::LimitNotOffered(limit)),
            None => Ok(()),
        }
    }

    /// Whether a person on `caller` may change a chat's place from `before`, which is
    /// the default for a new chat, to `after`. A policy can be looser than the group's,
    /// so a machine that cannot change settings changes it only for a chat that runs
    /// nowhere else, and such a choice never goes to a machine that did not make it.
    ///
    /// A policy is protected once a machine that can change settings saved it, also if
    /// another one chose it first. Then only such a machine replaces or removes it,
    /// wherever the chat runs. The answer is
    /// whether the policy in `after` is protected, to be kept with it and given as
    /// `is_protected` at the next change. It is `false` for a new chat.
    pub fn may_place(
        &self,
        caller: &MachineId,
        group: Option<GroupId>,
        before: &PlaceChoice,
        is_protected: bool,
        after: &PlaceChoice,
    ) -> Result<bool, Refusal> {
        if let Some(machine) = &after.machine {
            self.may_host(group, machine)?;
        }

        if let Some(GroupPolicy::Policy(id)) = after.policy {
            self.own_policy(id)?;
        }

        let refusal = match self.may_change_settings(caller) {
            Ok(()) => return Ok(after.policy.is_some()),
            Err(Refusal::CannotChangeSettings(_)) if is_protected => Refusal::PolicyProtected,
            Err(Refusal::CannotChangeSettings(_)) => Refusal::PolicyNeedsThisMachine,
            Err(other) => other,
        };
        let here = Some(caller);
        let runs_only_here = after.machine.as_ref() == here;
        let follows_group = after.policy.is_none();
        let stays_on_its_machine = before.machine.is_none() || before.machine == after.machine;
        let keeps_policy = after.policy == before.policy
            && (follows_group || stays_on_its_machine || runs_only_here);
        let returns_to_group = follows_group && before.machine.as_ref() == here;
        let may_replace = !is_protected && (runs_only_here || returns_to_group);
        if keeps_policy || may_replace {
            Ok(is_protected)
        } else {
            Err(refusal)
        }
    }

    pub fn may_change_settings(&self, machine: &MachineId) -> Result<(), Refusal> {
        if can_change_settings(self.machine(machine)?) {
            Ok(())
        } else {
            Err(Refusal::CannotChangeSettings(machine.clone()))
        }
    }

    /// Whether `caller` may replace these settings with `after`.
    pub fn may_save(&self, caller: &MachineId, after: &Self) -> Result<(), Refusal> {
        self.may_change_settings(caller)?;
        let somebody_can = after.machines.values().flatten().any(can_change_settings);
        if !somebody_can {
            return Err(Refusal::NobodyCanChangeSettings);
        }

        let before = self.problems();
        let added = after
            .problems()
            .into_iter()
            .find(|problem| !before.contains(problem));
        match added {
            Some((_setting, problem)) => Err(problem),
            None => Ok(()),
        }
    }

    pub(crate) fn group(&self, id: Option<GroupId>) -> Result<&Group, Refusal> {
        find(&self.groups, &id, Setting::Group(id))
    }

    pub(crate) fn route(&self, id: RouteId) -> Result<&Route, Refusal> {
        find(&self.routes, &id, Setting::Route(id))
    }

    fn machine(&self, id: &MachineId) -> Result<&Machine, Refusal> {
        find(&self.machines, id, Setting::Machine(id.clone()))
    }

    fn apply_policy(
        &self,
        group: Option<GroupId>,
        folder: &ChatFolder,
        chosen: Option<GroupPolicy>,
        choices: &LimitChoices,
    ) -> Result<Option<(ChatPolicy, Vec<&'static str>)>, Refusal> {
        let group = self.group(group)?;
        let of_group = match folder {
            ChatFolder::Chosen(_) => group.folder_policy,
            ChatFolder::Throwaway => group.throwaway_policy,
        };
        match chosen.unwrap_or(of_group) {
            GroupPolicy::Isolated => {
                let policy = Policy::isolated();
                Ok(Some(apply_choices(&policy, choices, BTreeMap::new())))
            }
            GroupPolicy::None => Ok(None),
            GroupPolicy::Policy(id) => {
                let (policy, commands) = self.own_policy(id)?;
                Ok(Some(apply_choices(policy, choices, commands)))
            }
        }
    }

    fn own_policy(
        &self,
        id: PolicyId,
    ) -> Result<(&Policy, BTreeMap<String, CommandRule>), Refusal> {
        let policy = find(&self.policies, &id, Setting::Policy(id))?;
        let commands = self.commands(id, policy)?;
        Ok((policy, commands))
    }

    fn commands(
        &self,
        id: PolicyId,
        policy: &Policy,
    ) -> Result<BTreeMap<String, CommandRule>, Refusal> {
        let mut covered_by: BTreeMap<&String, CommandSetId> = BTreeMap::new();
        let mut commands = BTreeMap::new();
        for set_id in &policy.command_sets {
            let set = find(&self.command_sets, set_id, Setting::CommandSet(*set_id))?;
            for (command, rule) in &set.commands {
                if let Some(first) = covered_by.insert(command, *set_id) {
                    return Err(Refusal::CommandInTwoSets {
                        policy: Setting::Policy(id),
                        command: command.clone(),
                        first: Setting::CommandSet(first),
                        second: Setting::CommandSet(*set_id),
                    });
                }

                commands.insert(command.clone(), rule.clone());
            }
        }

        Ok(commands)
    }

    /// Everything that would make a chat fail later, each with the setting
    /// that has the problem.
    fn problems(&self) -> Vec<(Setting, Refusal)> {
        let machines = self.machines.keys().map(|id| {
            let problems = self.machine(id).err().into_iter().collect();
            (Setting::Machine(id.clone()), problems)
        });
        let groups = self
            .groups
            .keys()
            .map(|id| (Setting::Group(*id), self.group_problems(*id)));
        let routes = self.routes.keys().map(|id| {
            let problems = self.route(*id).err().into_iter().collect();
            (Setting::Route(*id), problems)
        });
        let policies = self.policies.keys().map(|id| {
            let problems = self.own_policy(*id).err().into_iter().collect();
            (Setting::Policy(*id), problems)
        });
        let command_sets = self.command_sets.keys().map(|id| {
            let setting = Setting::CommandSet(*id);
            let problems = find(&self.command_sets, id, setting.clone())
                .err()
                .into_iter()
                .collect();
            (setting, problems)
        });
        machines
            .chain(groups)
            .chain(routes)
            .chain(policies)
            .chain(command_sets)
            .flat_map(|(setting, problems)| {
                problems
                    .into_iter()
                    .map(move |problem| (setting.clone(), problem))
            })
            .collect()
    }

    fn group_problems(&self, id: Option<GroupId>) -> Vec<Refusal> {
        let group = match self.group(id) {
            Ok(group) => group,
            Err(problem) => return vec![problem],
        };
        let routes = group
            .routes
            .iter()
            .filter_map(|route| self.route(*route).err());
        let policies = [group.folder_policy, group.throwaway_policy]
            .into_iter()
            .filter_map(|policy| match policy {
                GroupPolicy::Isolated | GroupPolicy::None => None,
                GroupPolicy::Policy(id) => find(&self.policies, &id, Setting::Policy(id)).err(),
            });
        let mut problems: Vec<Refusal> = routes.chain(policies).collect();
        let default_is_allowed = group
            .default_route
            .is_none_or(|route| group.routes.contains(&route));
        if !default_is_allowed {
            problems.push(Refusal::DefaultRouteNotAllowed(Setting::Group(id)));
        }

        problems
    }
}

fn can_change_settings(machine: &Machine) -> bool {
    machine.can_change_settings && machine.role != Role::Arbiter
}

fn read_all<Id: Clone + Ord, Value: serde::de::DeserializeOwned>(
    stored: &BTreeMap<Id, RawJson>,
) -> Settings<Id, Value> {
    stored
        .iter()
        .map(|(id, json)| (id.clone(), json.read().ok()))
        .collect()
}

fn find<'a, Id: Ord, Value>(
    settings: &'a Settings<Id, Value>,
    id: &Id,
    setting: Setting,
) -> Result<&'a Value, Refusal> {
    match settings.get(id) {
        Some(Some(value)) => Ok(value),
        Some(None) => Err(Refusal::Unreadable(setting)),
        None => Err(Refusal::Missing(setting)),
    }
}

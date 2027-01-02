//! What Runtime says about the network. Every change shows at once, and Runtime
//! confirms it or it is taken back.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    rc::Rc,
};

use gpui_kit::{App, Context, Entity, EventEmitter};
use runtime_client::{Answer, Connection, Lost, Remedy, Update};
use runtime_protocol::{
    account::{
        AccountModels, AccountStatus, ChoiceStatus, Login, LoginState, RouteStatus, SignInEvent,
    },
    bao::{self, BAO_TOOLS, BaoTool, BaoTools},
    client::RequestError,
    command::{
        Command, ErrorReason, FromServer, HarnessSummary, MachineSummary, Picture, RelayStatus,
        Reply, SecretChange,
    },
    git::{
        self, CheckedToken, Forge, GIT_TOOL_NAMES, GIT_TOOLS, GitTool, GitToolNames, GitTools,
        ToolState, ToolStatus,
    },
    harness::{HarnessSettingList, HarnessSettings},
    id::{
        AccountId, BaoToolId, CommandSetId, GitToolId, GroupId, HarnessId, MachineId, McpServerId,
        ModelId, PolicyId, RouteId,
    },
    mcp::{self, AccountStatus as RouterAccount, McpSecrets, PersonAccess, Secret, ServerStatus},
    node_looks::{NodeLook, NodeLooks},
    notifications::Notifications,
    raw::RawJson,
    settings::{
        Account, AccountKind, CommandRule, CommandSet, Group, Handover, Machine, McpServer,
        McpServerKind, Policy, Relays, Role, Route, RouteChoice, Rule, Runner, SettingId,
    },
    updates::{UpdateState, UpdateStatus, Updates},
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::sync::{mpsc, oneshot};
use ui_appearance::short_model_name;

use crate::{
    mcp::account_name,
    mcp_person::{signed_in, where_to_remove},
    tool_rules::set_server_rule,
};

pub type Changes = Vec<(SettingId, Option<RawJson>)>;

/// Settings as Runtime gave them.
pub type Known = BTreeMap<SettingId, RawJson>;

/// Works a change out from the settings as they are. `None` if it no longer
/// makes sense with them.
pub type Edit = Rc<dyn Fn(&Network) -> Option<Changes>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolId {
    Git(GitToolId),
    Bao(BaoToolId),
}

/// One of the Tools.
#[derive(Clone)]
pub enum Tool {
    Git(GitToolId, GitTool),
    Bao(BaoToolId, BaoTool),
}

impl Tool {
    pub fn id(&self) -> ToolId {
        match self {
            Self::Git(id, _) => ToolId::Git(*id),
            Self::Bao(id, _) => ToolId::Bao(*id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Connected,
    Lost(Lost),
}

/// A machine used the invitation of this app.
#[derive(Clone, Debug)]
pub struct Joining {
    pub machine: MachineId,
    pub name: Option<String>,
    pub pictures: Vec<Picture>,
}

/// Runtime refused something, and it no longer shows.
#[derive(Clone)]
pub struct Refused {
    pub title: String,
    pub message: String,
    pub again: Option<Again>,
}

/// What a refused action would have done.
#[derive(Clone)]
pub enum Again {
    /// With the settings as the person saw them, or `None` if they have to be looked at
    /// again because somebody else changed them.
    Save(Edit, Option<Known>),
    SignOut(Login),
    ReplaceKey(AccountId, Secret),
    AddMcpServer(NewMcpServer),
    SetMcpSecrets(McpServerId, McpSecrets),
    ReplaceMcpAddress(McpServerId, Secret),
    CloseSignInNotice(McpServerId),
    TryMcpServerAgain(McpServerId),
    UpdateMachine(MachineId),
    /// Something that a page asked for by itself.
    Ask(Rc<dyn Fn(&mut App)>),
}

#[derive(Clone, Debug)]
pub struct NewMcpServer {
    pub id: McpServerId,
    pub server: McpServer,
    pub secrets: McpSecrets,
    /// For every tool of the server. A group that is not here is denied them.
    pub rules: BTreeMap<Option<GroupId>, Rule>,
}

/// What an account offers, as far as Runtime could say.
#[derive(Clone, Debug)]
pub enum Models {
    Reading,
    Read(AccountModels),
    /// The text is for a person to read.
    Failed(String),
}

/// What a harness lets people set, as far as Runtime could say.
#[derive(Clone, Debug)]
pub enum Offered {
    Reading,
    Read(Box<HarnessSettingList>),
    /// The text is for a person to read.
    Failed(String),
}

/// MCP servers among the settings.
pub type ServersByName = Vec<(McpServerId, McpServer)>;

struct Saving {
    edit: Edit,
    changes: Changes,
    /// The settings as the person saw them. Nothing is saved over newer ones.
    shown: Known,
    again: Again,
    done: Option<Done>,
}

/// Hears how a save went.
enum Done {
    /// Whether Runtime saved it.
    Always(oneshot::Sender<bool>),
    /// Only that somebody else changed the settings first, and why nothing was saved.
    /// It tells the person.
    IfChanged(oneshot::Sender<String>),
}

pub struct Network {
    connection: Connection,
    link: Link,
    other_server: Option<Lost>,
    machines: Option<Vec<MachineSummary>>,
    /// Those that were told to update and have not agreed yet, each with the version.
    told_to_update: HashMap<MachineId, String>,
    settings: Option<Known>,
    /// Runtime saves the first one now.
    saving: VecDeque<Saving>,
    accounts: Vec<AccountStatus>,
    open_sign_in: Option<Login>,
    routes: Vec<RouteStatus>,
    relays: Vec<RelayStatus>,
    harnesses: Vec<HarnessSummary>,
    models: HashMap<AccountId, Models>,
    offered: HashMap<HarnessId, Offered>,
    mcp_servers: Vec<ServerStatus>,
    git_tools: Vec<ToolStatus>,
    bao_tools: Vec<bao::ToolStatus>,
    /// The servers whose new address Runtime took, until a page has used them.
    new_addresses: HashSet<McpServerId>,
    /// Those whose sign-in is ended before they are removed.
    removing: HashSet<McpServerId>,
    /// Something changed while it was being read.
    is_outdated: bool,
    /// How many answers about the network are due.
    reading: usize,
}

impl EventEmitter<Refused> for Network {}
impl EventEmitter<SignInEvent> for Network {}
impl EventEmitter<Joining> for Network {}

impl Network {
    pub fn new(
        connection: Connection,
        mut updates: mpsc::UnboundedReceiver<Update>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let handled = this.update(cx, |this, cx| this.handle(update, cx));
                if handled.is_err() {
                    return;
                }
            }
        })
        .detach();

        Self {
            connection,
            link: Link::Connecting,
            other_server: None,
            machines: None,
            told_to_update: HashMap::new(),
            settings: None,
            saving: VecDeque::new(),
            accounts: Vec::new(),
            open_sign_in: None,
            routes: Vec::new(),
            relays: Vec::new(),
            harnesses: Vec::new(),
            models: HashMap::new(),
            offered: HashMap::new(),
            mcp_servers: Vec::new(),
            git_tools: Vec::new(),
            bao_tools: Vec::new(),
            new_addresses: HashSet::new(),
            removing: HashSet::new(),
            is_outdated: false,
            reading: 0,
        }
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// Set while Runtime can be used, but is not the one of this app.
    pub fn other_server(&self) -> Option<&Lost> {
        self.other_server.as_ref()
    }

    /// Empty if this machine is in no network. `None` until Runtime has said.
    pub fn machines(&self) -> Option<&[MachineSummary]> {
        self.machines.as_deref()
    }

    pub fn this_machine(&self) -> Option<&MachineSummary> {
        let mut machines = self.machines.iter().flatten();
        machines.find(|machine| machine.is_this_machine)
    }

    /// The name of a machine that is still in the network.
    pub fn machine_name(&self, machine: &MachineId) -> Option<&str> {
        let mut machines = self.machines.iter().flatten();
        let machine = machines.find(|known| known.machine == *machine)?;
        Some(&machine.name)
    }

    pub fn machine(&self, machine: &MachineId) -> Option<Machine> {
        self.setting(&SettingId::Machine(machine.clone()))
    }

    /// The icons and colours that people gave to nodes.
    pub fn node_looks(&self) -> NodeLooks {
        self.setting(&NodeLooks::setting_id()).unwrap_or_default()
    }

    /// What a machine is shown as.
    pub fn node_look(&self, machine: &MachineId) -> NodeLook {
        let role = self.machine(machine).map(|machine| machine.role);
        self.node_looks().of(machine, role)
    }

    /// What a machine says about new versions. It counts as updating from the moment it
    /// was told to. `None` if it does not say anything about them.
    pub fn updates_of(&self, machine: &MachineSummary) -> Option<UpdateStatus> {
        let mut updates = machine.updates.clone()?;
        if let Some(version) = self.told_to_update.get(&machine.machine) {
            updates.state = UpdateState::Updating {
                to: version.clone(),
            };
        }

        Some(updates)
    }

    /// Whether the machine installs new versions without being told to.
    pub fn updates_by_itself(&self, machine: &MachineId) -> bool {
        let updates: Updates = self.setting(&Updates::setting_id()).unwrap_or_default();
        !updates.by_hand.contains(machine)
    }

    /// What to do before the machines that vote can agree on anything again.
    /// `None` while enough of them are online.
    pub fn voting_stopped(&self) -> Option<String> {
        let machines = self.machines.iter().flatten();
        let (online, offline): (Vec<_>, Vec<_>) = machines
            .filter(|machine| {
                let role = self.machine(&machine.machine).map(|machine| machine.role);
                matches!(role, Some(Role::ControlPlane | Role::Arbiter))
            })
            .partition(|machine| machine.is_online);
        let majority = usize::midpoint(online.len(), offline.len()) + 1;
        let majority = majority.min(online.len() + offline.len());
        let missing = majority
            .checked_sub(online.len())
            .filter(|missing| *missing > 0)?;
        let names: Vec<_> = offline
            .iter()
            .map(|machine| machine.name.as_str())
            .collect();
        Some(match missing {
            1 => names.join(" or "),
            _ if missing == names.len() => names.join(" and "),
            _ => format!("{missing} of {}", names.join(", ")),
        })
    }

    /// The network's own relays, and whether public ones are used after them.
    pub fn relays(&self) -> Relays {
        let relays = self.setting(&relays_id());
        relays.unwrap_or(Relays {
            addresses: Vec::new(),
            use_public: true,
        })
    }

    /// `None` until Runtime has said.
    pub fn reaches_relay(&self, address: &str) -> Option<bool> {
        let mut relays = self.relays.iter();
        let relay = relays.find(|relay| relay.address == address)?;
        Some(relay.is_online)
    }

    /// Whether the settings of the network were read at least once.
    pub fn is_read(&self) -> bool {
        self.settings.is_some()
    }

    /// The machines that may change settings, if this one may not.
    pub fn use_instead(&self) -> Option<Vec<String>> {
        let own = SettingId::Machine(self.this_machine()?.machine.clone());
        if self.setting::<Machine>(&own)?.can_change_settings {
            return None;
        }

        let machines = self.pick(|id| matches!(id, SettingId::Machine(_)).then_some(()));
        let may = machines
            .into_iter()
            .filter(|((), machine): &((), Machine)| machine.can_change_settings);
        Some(may.map(|((), machine)| machine.name).collect())
    }

    /// As [`Self::use_instead`], with those of them that are online.
    pub fn reachable_instead(&self) -> Option<Vec<String>> {
        self.use_instead()?;
        let machines = self.machines.iter().flatten();
        let online = machines.filter(|machine| {
            let setting = self.machine(&machine.machine);
            machine.is_online && setting.is_some_and(|setting| setting.can_change_settings)
        });
        Some(online.map(|machine| machine.name.clone()).collect())
    }

    /// By name.
    pub fn accounts(&self) -> Vec<(AccountId, Account)> {
        let mut accounts = self.pick(|id| match id {
            SettingId::Account(id) => Some(*id),
            _ => None,
        });
        accounts.sort_by_key(|(_, account): &(_, Account)| account.name.to_lowercase());
        accounts
    }

    /// The accounts whose models a route can use. OpenCode's free models need no account
    /// before they are chosen, so they are always among them.
    pub fn accounts_with_models(&self) -> Vec<(AccountId, Account)> {
        let mut accounts = self.accounts();
        let free = AccountId::OPENCODE_FREE;
        if accounts.iter().all(|(id, _)| *id != free) {
            accounts.push((free, Account::opencode_free()));
        }

        accounts
    }

    /// By name, and No Group last.
    pub fn groups(&self) -> Vec<(Option<GroupId>, Group)> {
        let mut groups = self.pick(|id| match id {
            SettingId::Group(id) => Some(*id),
            _ => None,
        });
        groups.sort_by_key(|(id, group): &(_, Group)| (id.is_none(), group.name.to_lowercase()));
        groups
    }

    /// By name.
    pub fn routes(&self) -> Vec<(RouteId, Route)> {
        let mut routes = self.pick(|id| match id {
            SettingId::Route(id) => Some(*id),
            _ => None,
        });
        routes.sort_by_key(|(_, route): &(_, Route)| route.name.to_lowercase());
        routes
    }

    /// By name.
    pub fn policies(&self) -> Vec<(PolicyId, Policy)> {
        let mut policies = self.pick(|id| match id {
            SettingId::Policy(id) => Some(*id),
            _ => None,
        });
        policies.sort_by_key(|(_, policy): &(_, Policy)| policy.name.to_lowercase());
        policies
    }

    /// By name.
    pub fn command_sets(&self) -> Vec<(CommandSetId, CommandSet)> {
        let mut sets = self.pick(|id| match id {
            SettingId::CommandSet(id) => Some(*id),
            _ => None,
        });
        sets.sort_by_key(|(_, set): &(_, CommandSet)| set.name.to_lowercase());
        sets
    }

    /// The rules of a policy for each command, from all of its sets.
    pub fn rules_of(&self, policy: &Policy) -> BTreeMap<String, CommandRule> {
        let sets = self.command_sets().into_iter();
        let used = sets.filter(|(id, _)| policy.command_sets.contains(id));
        used.flat_map(|(_, set)| set.commands).collect()
    }

    /// By name.
    pub fn mcp_servers(&self) -> Vec<(McpServerId, McpServer)> {
        let mut servers = self.pick(|id| match id {
            SettingId::McpServer(id) => Some(*id),
            _ => None,
        });
        servers.sort_by_key(|(_, server): &(_, McpServer)| server.name.to_lowercase());
        servers
    }

    /// The servers that are no router, and the routers, each by name.
    pub fn servers_and_routers(&self) -> (ServersByName, ServersByName) {
        let servers = self.mcp_servers().into_iter();
        servers.partition(|(id, _)| {
            let status = self.mcp_status(*id);
            status.is_none_or(|status| status.router.is_none())
        })
    }

    /// The accounts of the routers among the settings, by the name to show.
    pub fn router_accounts(&self) -> Vec<(McpServerId, String, &RouterAccount)> {
        let statuses = self.mcp_servers.iter();
        let accounts = statuses.filter_map(|status| {
            let id = status.server;
            let account = self.router_account(id)?.account.as_ref()?;
            Some((id, account_name(account), account))
        });
        let mut accounts: Vec<_> = accounts.collect();
        accounts.sort_by_key(|(_, name, _)| name.to_lowercase());
        accounts
    }

    pub fn accounts_of(&self, router: McpServerId) -> usize {
        let accounts = self.router_accounts().into_iter();
        let accounts = accounts.filter(|(.., account)| account.router == router);
        accounts.count()
    }

    /// `None` if Runtime names no such account, or its router is not among the settings.
    pub fn router_account(&self, id: McpServerId) -> Option<&ServerStatus> {
        let status = self.mcp_status(id)?;
        let router = SettingId::McpServer(status.account.as_ref()?.router);
        self.setting::<McpServer>(&router).map(|_| status)
    }

    /// The servers of the apps on Runtime, in its order. They are not among the
    /// settings.
    pub fn internal_servers(&self) -> Vec<(McpServerId, String)> {
        let servers = self.mcp_servers.iter();
        let internal = servers.filter_map(|status| {
            let app = status.app.as_ref()?;
            Some((status.server, app.name.clone()))
        });
        internal.collect()
    }

    /// `None` until Runtime has said how it is doing.
    pub fn mcp_status(&self, server: McpServerId) -> Option<&ServerStatus> {
        let mut servers = self.mcp_servers.iter();
        servers.find(|known| known.server == server)
    }

    /// Whether this server gives instructions for the agents of a whole network. One that
    /// cannot be reached now still counts if it sent some before.
    pub fn offers_instructions(&self, server: McpServerId) -> bool {
        let status = self.mcp_status(server);
        status.is_some_and(|status| status.offers_instructions || status.has_saved_instructions)
    }

    /// Set for a server that a person can use as themselves.
    pub fn person(&self, server: McpServerId) -> Option<&PersonAccess> {
        self.mcp_status(server)?.person.as_ref()
    }

    pub fn is_removing(&self, server: McpServerId) -> bool {
        self.removing.contains(&server)
    }

    /// Whether the address was entered just now, and the server has not answered yet.
    pub fn has_new_address(&self, server: McpServerId) -> bool {
        self.new_addresses.contains(&server)
    }

    pub fn forget_new_addresses(&mut self) {
        self.new_addresses.clear();
    }

    /// With what each is called, and by that.
    pub fn tools(&self) -> Vec<(String, Tool)> {
        let tools: GitTools = self.setting(&git_tools_id()).unwrap_or_default();
        let mut called = tools.called(&self.git_tool_names(), |tool| {
            forge_name(tool.forge).to_owned()
        });
        let git = tools.0.into_iter();
        let git = git.filter_map(|(id, tool)| Some((called.remove(&id)?, Tool::Git(id, tool))));
        let bao = self.bao_tools().0.into_iter();
        let bao = bao.map(|(id, tool)| (tool.name.clone(), Tool::Bao(id, tool)));
        let mut named: Vec<_> = git.chain(bao).collect();
        named.sort_by_key(|(name, _)| name.to_lowercase());
        named
    }

    pub fn tool(&self, id: ToolId) -> Option<(String, Tool)> {
        let mut tools = self.tools().into_iter();
        tools.find(|(_, tool)| tool.id() == id)
    }

    pub fn bao_tools(&self) -> BaoTools {
        self.setting(&bao_tools_id()).unwrap_or_default()
    }

    /// The names that people gave to tools, also to some that are gone.
    pub fn git_tool_names(&self) -> GitToolNames {
        self.setting(&git_tool_names_id()).unwrap_or_default()
    }

    pub fn git_status(&self, tool: GitToolId) -> Option<&ToolStatus> {
        self.git_tools.iter().find(|status| status.tool == tool)
    }

    pub fn bao_status(&self, tool: BaoToolId) -> Option<&bao::ToolStatus> {
        self.bao_tools.iter().find(|status| status.tool == tool)
    }

    pub fn read_tools(&mut self, cx: &mut Context<Self>) {
        self.read_from_runtime(Command::Git(git::Request::ListTools), cx);
        self.read_from_runtime(Command::Bao(bao::Request::ListTools), cx);
    }

    /// Shows what the server said about a token that Runtime has just taken.
    pub fn took_git_token(&mut self, tool: GitToolId, checked: CheckedToken) {
        let last_used_at = self.git_status(tool).and_then(|status| status.last_used_at);
        self.git_tools.retain(|status| status.tool != tool);
        self.git_tools.push(ToolStatus {
            tool,
            state: ToolState::SignedIn,
            account: checked.account,
            expires_at: checked.expires_at,
            last_used_at,
            missing_permission: checked.missing_permission,
        });
    }

    /// As [`Self::took_git_token`].
    pub fn took_bao_token(&mut self, tool: BaoToolId, checked: bao::CheckedToken) {
        let last_used_at = self.bao_status(tool).and_then(|status| status.last_used_at);
        self.bao_tools.retain(|status| status.tool != tool);
        self.bao_tools.push(bao::ToolStatus {
            tool,
            state: ToolState::SignedIn,
            policies: checked.policies,
            renewed_at: None,
            expires_at: checked.expires_at,
            last_used_at,
        });
    }

    /// The names of the machines with this role.
    pub fn machines_with(&self, role: Role) -> Vec<String> {
        let machines = self.pick(|id| matches!(id, SettingId::Machine(_)).then_some(()));
        let machines = machines.into_iter();
        let machines = machines.filter(|((), machine): &((), Machine)| machine.role == role);
        let mut names: Vec<String> = machines.map(|((), machine)| machine.name).collect();
        names.sort_by_key(|name| name.to_lowercase());
        names
    }

    /// `None` until Runtime has said how it is doing.
    pub fn account_status(&self, account: AccountId) -> Option<&AccountStatus> {
        let mut accounts = self.accounts.iter();
        accounts.find(|known| known.account == account)
    }

    pub fn is_signing_in(&self, account: AccountId, machine: &MachineSummary) -> bool {
        self.open_sign_in.as_ref().is_some_and(|login| {
            let is_there = match &login.machine {
                Some(known) => *known == machine.machine,
                None => machine.is_this_machine,
            };
            is_there && login.account == Some(account)
        })
    }

    /// `None` once it has finished or was cancelled.
    pub fn set_open_sign_in(&mut self, login: Option<Login>, cx: &mut Context<Self>) {
        self.open_sign_in = login;
        cx.notify();
    }

    /// `None` until Runtime has said how it is doing.
    pub fn choice_status(&self, route: RouteId, choice: &RouteChoice) -> Option<&ChoiceStatus> {
        let mut routes = self.routes.iter();
        let route = routes.find(|known| known.route == route)?;
        let mut choices = route.choices.iter();
        choices.find(|known| known.choice == *choice)
    }

    /// Those Runtime knows, whether or not they can be used.
    pub fn harnesses(&self) -> Vec<(HarnessId, String)> {
        let mut known: Vec<(HarnessId, String)> = Vec::new();
        for harness in &self.harnesses {
            if !known.iter().any(|(id, _)| *id == harness.harness) {
                known.push((harness.harness.clone(), harness.name.clone()));
            }
        }

        known
    }

    /// The name people know it by, or its ID until Runtime has sent the names.
    pub fn harness_name(&self, harness: &HarnessId) -> String {
        let mut known = self.harnesses.iter();
        let known = known.find(|known| known.harness == *harness);
        known.map_or_else(|| harness.to_string(), |known| known.name.clone())
    }

    /// `None` until they were asked for.
    pub fn models(&self, account: AccountId) -> Option<&Models> {
        self.models.get(&account)
    }

    /// `None` until it was asked for.
    pub fn offered_settings(&self, harness: &HarnessId) -> Option<&Offered> {
        self.offered.get(harness)
    }

    /// Those of one harness, or the ones shared by all.
    pub fn harness_settings(&self, harness: Option<&HarnessId>) -> HarnessSettings {
        let settings = self.setting(&SettingId::Harness(harness.cloned()));
        settings.unwrap_or_default()
    }

    pub fn handover(&self) -> Handover {
        self.setting(&handover_id()).unwrap_or_default()
    }

    /// The name the account's list has for this model, or its ID.
    pub fn model_name(&self, choice: &RouteChoice) -> String {
        let listed = match self.models.get(&choice.account) {
            Some(Models::Read(read)) => read.models.iter().flatten().collect(),
            _ => Vec::new(),
        };
        let mut listed = listed.into_iter();
        let model = listed.find(|offered| offered.model == choice.model);
        model.map_or_else(
            || choice.model.to_string(),
            |model| short_model_name(&model.name).to_owned(),
        )
    }

    /// The name of the model that a usage limit of the account counts. An agent may
    /// give a short form of the ID, such as `fable`. `None` if no list names exactly
    /// one such model, or only repeats the ID.
    pub fn name_of_limited_model(
        &self,
        account: AccountId,
        harness: &HarnessId,
        model: &ModelId,
    ) -> Option<String> {
        let of_account = match self.models.get(&account) {
            Some(Models::Read(read)) => read.models.as_deref().unwrap_or_default(),
            _ => &[],
        };
        let of_account = of_account.iter().map(|it| (&it.model, &it.name));
        let harnesses = self.harnesses.iter().filter(|it| it.harness == *harness);
        let of_harness = harnesses.flat_map(|it| &it.models);
        let of_harness = of_harness.map(|it| (&it.model, &it.name));
        let named: Vec<_> = of_account
            .chain(of_harness)
            .filter(|(id, name)| id.as_str() != name.as_str())
            .collect();
        if let Some((_, name)) = named.iter().find(|(id, _)| *id == model) {
            return Some(short_model_name(name).to_owned());
        }

        let short = letters_and_digits(model.as_str());
        let alike = named
            .iter()
            .filter(|(id, _)| letters_and_digits(id.as_str()).contains(&short));
        let alike: BTreeSet<&String> = alike.map(|(_, name)| *name).collect();
        let only = alike.first().filter(|_| alike.len() == 1);
        only.map(|name| short_model_name(name).to_owned())
    }

    pub fn bring_back_runtime(&mut self, remedy: Remedy, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.other_server = None;
        match remedy {
            Remedy::Start => self.connection.start_runtime(),
            Remedy::Restart => self.connection.restart_runtime(),
        }

        cx.notify();
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Sends a command whose answer only the caller needs.
    pub fn request(&self, command: Command) -> impl Future<Output = Answer> + use<> {
        self.connection.request(command)
    }

    /// The address the browser comes back to from a sign-in page.
    pub fn browser_return(&self) -> impl Future<Output = Option<Secret>> + use<> {
        self.connection.browser_return()
    }

    /// Reads everything again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.reading > 0 {
            self.is_outdated = true;
            return;
        }

        self.is_outdated = false;
        for command in [
            Command::ListMachines,
            Command::ReadSettings,
            Command::ListAccounts,
            Command::ListRoutes,
            Command::ListRelays,
            Command::ListMcpServers,
            Command::Git(git::Request::ListTools),
            Command::Bao(bao::Request::ListTools),
        ] {
            self.read_from_runtime(command, cx);
        }
    }

    pub fn load_models(&mut self, account: AccountId, refresh: bool, cx: &mut Context<Self>) {
        if !refresh && !matches!(self.models.get(&account), None | Some(Models::Failed(_))) {
            return;
        }

        self.models.insert(account, Models::Reading);
        let answer = self
            .connection
            .request(Command::ListModels { account, refresh });
        cx.spawn(async move |this, cx| {
            let models = match answer.await {
                Ok(Reply::Models(models)) => Models::Read(models),
                Ok(_) => return,
                Err(error) => Models::Failed(error.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.models.insert(account, models);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn load_offered_settings(&mut self, harness: HarnessId, cx: &mut Context<Self>) {
        self.offered.insert(harness.clone(), Offered::Reading);
        let answer = self.connection.request(Command::ListHarnessSettings {
            harness: harness.clone(),
        });
        cx.spawn(async move |this, cx| {
            let offered = match answer.await {
                Ok(Reply::HarnessSettings(list)) => Offered::Read(Box::new(list)),
                Ok(_) => return,
                Err(error) => Offered::Failed(error.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.offered.insert(harness, offered);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows what an edit changes, and has Runtime save all of it or nothing. The
    /// edit runs again whenever the settings under it have changed.
    pub fn save(
        &mut self,
        edit: impl Fn(&Self) -> Option<Changes> + 'static,
        cx: &mut Context<Self>,
    ) {
        let edit: Edit = Rc::new(edit);
        let shown = self.settings.clone().unwrap_or_default();
        self.start(edit.clone(), Again::Save(edit, None), shown, None, cx);
    }

    /// As [`Self::save`], for a form that shows the settings as they were when it was
    /// opened. If somebody else changed them since, nothing is saved and the form hears
    /// why.
    pub fn save_form(
        &mut self,
        edit: Edit,
        shown: Known,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<String> {
        let (changed, hears) = oneshot::channel();
        let done = Some(Done::IfChanged(changed));
        self.start(edit.clone(), Again::Save(edit, None), shown, done, cx);
        hears
    }

    /// As [`Self::save`], but offers `again` if Runtime refuses it, and says
    /// whether it was saved.
    fn save_or(
        &mut self,
        edit: impl Fn(&Self) -> Option<Changes> + 'static,
        again: Again,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<bool> {
        let (done, saved) = oneshot::channel();
        let shown = self.settings.clone().unwrap_or_default();
        self.start(Rc::new(edit), again, shown, Some(Done::Always(done)), cx);
        saved
    }

    fn start(
        &mut self,
        edit: Edit,
        again: Again,
        shown: Known,
        done: Option<Done>,
        cx: &mut Context<Self>,
    ) {
        let is_idle = self.saving.is_empty();
        let saving = Saving {
            edit,
            changes: Changes::new(),
            shown,
            again,
            done,
        };
        self.queue(saving, cx);
        if is_idle {
            self.send_next(cx);
        }
    }

    /// Changes a part of one setting, and leaves the rest as it is by then.
    pub fn change<T: Serialize + DeserializeOwned>(
        &mut self,
        id: SettingId,
        change: impl Fn(&mut T) + 'static,
        cx: &mut Context<Self>,
    ) {
        let edit = changing(id, change);
        self.save(move |network| edit(network), cx);
    }

    fn queue(&mut self, saving: Saving, cx: &mut Context<Self>) {
        match (saving.edit)(self) {
            Some(changes) if changes.is_empty() => {
                if let Some(Done::Always(done)) = saving.done {
                    let _ = done.send(true);
                }
            }
            Some(changes) if self.would_lose_a_setting(&changes) => {
                let message =
                    "This version of Mycelium Runtime cannot read these settings. Update it first";
                Self::tell_changed(saving.done, message.to_owned(), None, cx);
            }
            Some(changes) => self.saving.push_back(Saving { changes, ..saving }),
            None => {
                let message = "The settings have changed meanwhile. Check them and try again";
                Self::tell_changed(saving.done, message.to_owned(), None, cx);
            }
        }

        cx.notify();
    }

    /// Whether one of the changes replaces a setting that the window shows defaults for,
    /// because it cannot read what a newer version wrote.
    fn would_lose_a_setting(&self, changes: &Changes) -> bool {
        let mut replaced = changes.iter().filter(|(_, value)| value.is_some());
        replaced.any(|(id, _)| {
            let known = self.settings.as_ref().and_then(|known| known.get(id));
            known.is_some_and(|known| !is_readable(id, known))
        })
    }

    fn tell_changed(
        done: Option<Done>,
        message: String,
        again: Option<Again>,
        cx: &mut Context<Self>,
    ) {
        if let Some(Done::IfChanged(form)) = done {
            let _ = form.send(message);
            return;
        }

        if let Some(Done::Always(done)) = done {
            let _ = done.send(false);
        }

        cx.emit(Refused {
            title: "The change was not saved".to_owned(),
            message,
            again,
        });
    }

    fn send_next(&mut self, cx: &mut Context<Self>) {
        let Some(next) = self.saving.front() else {
            return;
        };

        let changes = next.changes.clone();
        let based_on = changes.iter();
        let based_on = based_on.map(|(id, _)| (id.clone(), next.shown.get(id).cloned()));
        let answer = self.connection.request(Command::ChangeSettings {
            based_on: based_on.collect(),
            changes,
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| this.saved(answer, cx));
        })
        .detach();
    }

    fn saved(&mut self, answer: Answer, cx: &mut Context<Self>) {
        let Some(saved) = self.saving.pop_front() else {
            return;
        };

        match answer {
            Ok(_) => {
                let waiting = self.saving.iter_mut().map(|waiting| &mut waiting.shown);
                let known = self.settings.get_or_insert_default();
                for settings in waiting.chain([known]) {
                    follow(&saved, settings);
                }

                if let Some(Done::Always(done)) = saved.done {
                    let _ = done.send(true);
                }
            }
            Err(RequestError::Refused(error)) if error.reason == ErrorReason::Changed => {
                Self::tell_changed(saved.done, error.message, Some(saved.again), cx);
                self.refresh(cx);
            }
            Err(error) => {
                if let Some(Done::Always(done)) = saved.done {
                    let _ = done.send(false);
                }

                let again = match saved.again {
                    Again::Save(edit, _) => Again::Save(edit, Some(saved.shown)),
                    again => again,
                };
                cx.emit(Refused {
                    title: "The change was not saved".to_owned(),
                    message: error.to_string(),
                    again: Some(again),
                });
            }
        }

        self.edit_again(0, cx);
        self.send_next(cx);
    }

    /// Runs the edits from this one on again, on what the settings are now.
    fn edit_again(&mut self, from: usize, cx: &mut Context<Self>) {
        let from = from.min(self.saving.len());
        for waiting in self.saving.split_off(from) {
            self.queue(waiting, cx);
        }
    }

    /// Has a machine install the newest version that it knows of.
    pub fn update_machine(&mut self, id: MachineId, cx: &mut Context<Self>) {
        let mut machines = self.machines.iter().flatten();
        let Some(machine) = machines.find(|machine| machine.machine == id) else {
            return;
        };
        let updates = machine.updates.as_ref();
        let Some(version) = updates.and_then(|updates| updates.newer.clone()) else {
            return;
        };

        let title = format!("{} was not updated", machine.name);
        self.told_to_update.insert(id.clone(), version.clone());
        let command = Command::UpdateMachine {
            machine: id.clone(),
        };
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.told_to_update.remove(&id);
                match answer {
                    Ok(_) => {
                        let mut machines = this.machines.iter_mut().flatten();
                        let machine = machines.find(|machine| machine.machine == id);
                        if let Some(updates) = machine.and_then(|it| it.updates.as_mut()) {
                            updates.state = UpdateState::Updating { to: version };
                        }
                    }
                    Err(error) => cx.emit(Refused {
                        title,
                        message: error.to_string(),
                        again: Some(Again::UpdateMachine(id)),
                    }),
                }

                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn sign_out(&mut self, login: Login, cx: &mut Context<Self>) {
        let own = self.this_machine().map(|machine| machine.machine.clone());
        let machine = login.machine.clone().or(own);
        let mut accounts = self.accounts.iter_mut();
        let status = accounts.find(|status| Some(status.account) == login.account);
        for known in status.into_iter().flat_map(|status| &mut status.logins) {
            if Some(&known.machine) == machine.as_ref() && known.sandboxed == login.sandboxed {
                known.state = LoginState::SignedOut;
            }
        }

        let command = Command::SignOut(login.clone());
        self.ask(
            command,
            "The account was not signed out",
            Again::SignOut(login),
            cx,
        );
    }

    pub fn replace_key(&mut self, account: AccountId, key: Secret, cx: &mut Context<Self>) {
        self.models.remove(&account);
        let mut accounts = self.accounts.iter_mut();
        if let Some(status) = accounts.find(|status| status.account == account) {
            status.key_works = None;
        }

        let command = Command::SetSecret(SecretChange::Account {
            account,
            key: Some(key.clone()),
        });
        let again = Again::ReplaceKey(account, key);
        self.ask(command, "The key was not saved", again, cx);
    }

    pub fn add_mcp_server(&mut self, new: NewMcpServer, cx: &mut Context<Self>) {
        let (server, rules) = (new.server.clone(), new.rules.clone());
        let add = move |network: &Self| {
            let mut changes = vec![set(SettingId::McpServer(new.id), &server)];
            for (id, rule) in &rules {
                let id = SettingId::Group(*id);
                if let Some(mut group) = network.setting::<Group>(&id) {
                    set_server_rule(&mut group, new.id, *rule);
                    changes.push(set(id, &group));
                }
            }

            Some(changes)
        };
        let again = Again::AddMcpServer(new.clone());
        let saved = self.save_or(add, again, cx);
        cx.spawn(async move |this, cx| {
            if saved.await == Ok(true) {
                let _ = this.update(cx, |this, cx| {
                    this.set_mcp_secrets(new.id, new.secrets, cx);
                });
            }
        })
        .detach();
    }

    /// Removes a server. A sign-in of a person is ended first, as far as the server can
    /// be told.
    pub fn remove_mcp_server(&mut self, server: McpServerId, cx: &mut Context<Self>) {
        if self.removing.contains(&server) {
            return;
        }

        let person = self.person(server).cloned();
        let status = self.mcp_status(server);
        let is_signed_in_for = status.is_some_and(|status| status.signed_in_for.is_some());
        if person.is_none() && !is_signed_in_for {
            self.save(move |network| Some(without_mcp_server(network, server)), cx);
            return;
        }

        let was_signed_in = is_signed_in_for || status.and_then(signed_in).is_some();
        let setting = self.setting::<McpServer>(&SettingId::McpServer(server));
        let name = setting.map(|setting| setting.name).unwrap_or_default();
        self.removing.insert(server);
        let command = Command::Mcp(mcp::Request::EndSignIn { server });
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.removing.remove(&server);
                this.save(move |network| Some(without_mcp_server(network, server)), cx);
                let remaining = match answer {
                    Ok(Reply::Mcp(mcp::Reply::SignInEnded { remains })) => {
                        remains.map(|remains| person.and(remains.removed_at))
                    }
                    Ok(_) => None,
                    Err(_) => was_signed_in.then(|| person.and_then(|person| person.removed_at)),
                };
                if let Some(removed_at) = remaining {
                    cx.emit(Refused {
                        title: format!("{name} could not be reached"),
                        message: where_to_remove(removed_at.as_deref()),
                        again: None,
                    });
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn close_sign_in_notice(&mut self, server: McpServerId, cx: &mut Context<Self>) {
        let command = Command::Mcp(mcp::Request::CloseSignInNotice { server });
        let again = Again::CloseSignInNotice(server);
        self.ask(command, "The notice was not closed", again, cx);
    }

    /// Connects to a server that is out of reach at once.
    pub fn try_mcp_server_again(&mut self, server: McpServerId, cx: &mut Context<Self>) {
        let command = Command::Mcp(mcp::Request::TryAgain { server });
        let again = Again::TryMcpServerAgain(server);
        self.ask(command, "The server was not tried again", again, cx);
    }

    /// The person confirmed that this server is on a private network.
    pub fn allow_private_address(&mut self, id: McpServerId, cx: &mut Context<Self>) {
        let allow = |server: &mut McpServer| {
            if let McpServerKind::Http {
                allow_private_addresses,
                ..
            } = &mut server.kind
            {
                *allow_private_addresses = true;
            }
        };
        self.change(SettingId::McpServer(id), allow, cx);
    }

    /// Saves the ID that a server gave this app, and says whether it was saved.
    pub fn set_client_id(
        &mut self,
        id: McpServerId,
        client_id: String,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<bool> {
        let edit: Edit = Rc::new(move |network: &Self| {
            let setting = SettingId::McpServer(id);
            let mut server: McpServer = network.setting(&setting)?;
            let McpServerKind::Http {
                client_id: known, ..
            } = &mut server.kind
            else {
                return None;
            };
            *known = Some(client_id.clone());
            Some(vec![set(setting, &server)])
        });
        let again = Again::Save(edit.clone(), None);
        self.save_or(move |network| edit(network), again, cx)
    }

    /// Forgets everything that belongs to the old address. If Runtime refuses the
    /// new one, the server gets its client ID back. It does not get the permission
    /// to use a private network back, as nobody can tell which address it has.
    pub fn replace_mcp_address(
        &mut self,
        id: McpServerId,
        address: Secret,
        cx: &mut Context<Self>,
    ) {
        let setting = SettingId::McpServer(id);
        let Some(before) = self.setting::<McpServer>(&setting) else {
            return;
        };
        let client_id = match before.kind {
            McpServerKind::Http { client_id, .. } => client_id,
            _ => None,
        };

        let forget = move |network: &Self| {
            let setting = SettingId::McpServer(id);
            let mut server: McpServer = network.setting(&setting)?;
            server.kind = McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
                mentions: false,
            };
            Some(vec![set(setting, &server)])
        };
        self.mcp_servers.retain(|status| status.server != id);
        let again = Again::ReplaceMcpAddress(id, address.clone());
        let saved = self.save_or(forget, again.clone(), cx);
        cx.spawn(async move |this, cx| {
            if saved.await != Ok(true) {
                let _ = this.update(cx, |this, cx| this.refresh(cx));
                return;
            }

            let secrets = McpSecrets {
                address: Some(address),
                ..McpSecrets::default()
            };
            let title = "The address was not replaced";
            let _ = this.update(cx, |this, cx| {
                this.enter_mcp_secrets(id, secrets, title, again, client_id, cx);
            });
        })
        .detach();
    }

    fn set_mcp_secrets(
        &mut self,
        server: McpServerId,
        secrets: McpSecrets,
        cx: &mut Context<Self>,
    ) {
        let again = Again::SetMcpSecrets(server, secrets.clone());
        let title = "The server's address was not saved";
        self.enter_mcp_secrets(server, secrets, title, again, None, cx);
    }

    /// Has Runtime keep what was entered for a server, which gets `client_id` back
    /// if nothing was kept.
    fn enter_mcp_secrets(
        &mut self,
        id: McpServerId,
        secrets: McpSecrets,
        title: &'static str,
        again: Again,
        client_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let command = Command::SetSecret(SecretChange::McpServer {
            server: id,
            secrets: Some(secrets),
        });
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match answer {
                    Ok(_) => {
                        this.mcp_servers.retain(|status| status.server != id);
                        this.new_addresses.insert(id);
                    }
                    Err(error) => {
                        if client_id.is_some() && was_refused_outright(&error) {
                            let restore = move |server: &mut McpServer| {
                                if let McpServerKind::Http {
                                    client_id: known, ..
                                } = &mut server.kind
                                {
                                    *known = known.take().or_else(|| client_id.clone());
                                }
                            };
                            this.change(SettingId::McpServer(id), restore, cx);
                        }

                        cx.emit(Refused {
                            title: title.to_owned(),
                            message: error.to_string(),
                            again: Some(again),
                        });
                    }
                }

                this.refresh(cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub fn try_again(&mut self, again: Again, cx: &mut Context<Self>) {
        match again {
            Again::Save(edit, shown) => {
                let shown = shown.or_else(|| self.settings.clone()).unwrap_or_default();
                self.start(edit.clone(), Again::Save(edit, None), shown, None, cx);
            }
            Again::SignOut(login) => self.sign_out(login, cx),
            Again::ReplaceKey(account, key) => self.replace_key(account, key, cx),
            Again::Ask(ask) => cx.defer(move |cx| ask(cx)),
            Again::AddMcpServer(new) => self.add_mcp_server(new, cx),
            Again::ReplaceMcpAddress(server, address) => {
                self.replace_mcp_address(server, address, cx);
            }
            Again::SetMcpSecrets(server, secrets) => self.set_mcp_secrets(server, secrets, cx),
            Again::CloseSignInNotice(server) => self.close_sign_in_notice(server, cx),
            Again::TryMcpServerAgain(server) => self.try_mcp_server_again(server, cx),
            Again::UpdateMachine(machine) => self.update_machine(machine, cx),
        }
    }

    fn ask(&mut self, command: Command, title: &str, again: Again, cx: &mut Context<Self>) {
        let title = title.to_owned();
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = answer {
                    cx.emit(Refused {
                        title,
                        message: error.to_string(),
                        again: Some(again),
                    });
                }

                this.refresh(cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn handle(&mut self, update: Update, cx: &mut Context<Self>) {
        if !matches!(update, Update::Message(_)) {
            self.other_server = None;
        }

        match update {
            Update::Connected => self.connected(cx),
            Update::OtherServer(other) => self.other_server = Some(other),
            Update::Connecting => self.lose(Link::Connecting, cx),
            Update::Disconnected(lost) => self.lose(Link::Lost(lost), cx),
            Update::Message(FromServer::NetworkChanged) => self.refresh(cx),
            Update::Message(FromServer::SignIn(event)) => cx.emit(event),
            Update::Message(FromServer::MachineJoining {
                machine,
                name,
                pictures,
            }) => cx.emit(Joining {
                machine,
                name,
                pictures,
            }),
            Update::Message(_) => {}
        }

        cx.notify();
    }

    fn lose(&mut self, link: Link, cx: &mut Context<Self>) {
        if self.link == Link::Connected {
            cx.emit(SignInEvent::Failed(RequestError::Disconnected.to_string()));
        }

        self.link = link;
    }

    fn connected(&mut self, cx: &mut Context<Self>) {
        self.link = Link::Connected;
        self.models.clear();
        self.offered.clear();
        drop(self.connection.request(Command::FollowNetwork));
        self.refresh(cx);
        let harnesses = self.connection.request(Command::ListHarnesses);
        cx.spawn(async move |this, cx| {
            if let Ok(Reply::Harnesses(harnesses)) = harnesses.await {
                let _ = this.update(cx, |this, cx| {
                    this.harnesses = harnesses;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn read_from_runtime(&mut self, command: Command, cx: &mut Context<Self>) {
        self.reading += 1;
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.reading -= 1;
                match answer {
                    Ok(Reply::Machines(machines)) => this.machines = Some(machines),
                    Ok(Reply::Settings(settings)) => {
                        this.settings = Some(settings.into_iter().collect());
                        this.edit_again(1, cx);
                    }
                    Ok(Reply::Accounts(accounts)) => this.accounts = accounts,
                    Ok(Reply::Routes(routes)) => this.routes = routes,
                    Ok(Reply::Relays(relays)) => this.relays = relays,
                    Ok(Reply::McpServers(servers)) => {
                        this.mcp_servers = servers;
                    }
                    Ok(Reply::Git(git::Reply::Tools(tools))) => this.git_tools = tools,
                    Ok(Reply::Bao(bao::Reply::Tools(tools))) => this.bao_tools = tools,
                    Ok(_) | Err(_) => {}
                }

                if this.reading == 0 && this.is_outdated {
                    this.refresh(cx);
                }

                cx.notify();
            });
        })
        .detach();
    }

    /// All of them, with the changes that Runtime has not confirmed yet.
    pub fn shown_settings(&self) -> Known {
        let mut shown = self.settings.clone().unwrap_or_default();
        for saving in &self.saving {
            apply(&saving.changes, &mut shown);
        }

        shown
    }

    fn pick<K, T: DeserializeOwned>(&self, key: impl Fn(&SettingId) -> Option<K>) -> Vec<(K, T)> {
        let settings = self.settings.iter().flatten();
        let mut picked: BTreeMap<&SettingId, &RawJson> = settings.collect();
        for (id, value) in self.saving.iter().flat_map(|save| &save.changes) {
            match value {
                Some(value) => drop(picked.insert(id, value)),
                None => drop(picked.remove(id)),
            }
        }

        let picked = picked.into_iter();
        picked
            .filter_map(|(id, value)| Some((key(id)?, value.read().ok()?)))
            .collect()
    }

    /// With the changes that Runtime has not confirmed yet.
    pub fn setting<T: DeserializeOwned>(&self, id: &SettingId) -> Option<T> {
        self.pick(|known| (known == id).then_some(()))
            .pop()
            .map(|((), value)| value)
    }
}

/// Whether Runtime certainly changed nothing.
fn was_refused_outright(error: &RequestError) -> bool {
    let RequestError::Refused(error) = error else {
        return false;
    };
    matches!(
        error.reason,
        ErrorReason::Conflict | ErrorReason::NotAllowed | ErrorReason::InvalidRequest
    )
}

/// Changes a part of one setting, and leaves the rest as it is by then.
pub fn changing<T: Serialize + DeserializeOwned>(
    id: SettingId,
    change: impl Fn(&mut T) + 'static,
) -> Edit {
    Rc::new(move |network| {
        let mut value = network.setting(&id)?;
        change(&mut value);
        Some(vec![set(id.clone(), &value)])
    })
}

fn is_readable(id: &SettingId, value: &RawJson) -> bool {
    match id {
        SettingId::Machine(_) => value.read::<Machine>().is_ok(),
        SettingId::Group(_) => value.read::<Group>().is_ok(),
        SettingId::Route(_) => value.read::<Route>().is_ok(),
        SettingId::Account(_) => value.read::<Account>().is_ok(),
        SettingId::Policy(_) => value.read::<Policy>().is_ok(),
        SettingId::CommandSet(_) => value.read::<CommandSet>().is_ok(),
        SettingId::McpServer(_) => value.read::<McpServer>().is_ok(),
        SettingId::Harness(_) => value.read::<HarnessSettings>().is_ok(),
        SettingId::Named(_) if *id == relays_id() => value.read::<Relays>().is_ok(),
        SettingId::Named(_) if *id == git_tools_id() => value.read::<GitTools>().is_ok(),
        SettingId::Named(_) if *id == git_tool_names_id() => value.read::<GitToolNames>().is_ok(),
        SettingId::Named(_) if *id == bao_tools_id() => value.read::<BaoTools>().is_ok(),
        SettingId::Named(_) if *id == handover_id() => value.read::<Handover>().is_ok(),
        SettingId::Named(_) if *id == NodeLooks::setting_id() => value.read::<NodeLooks>().is_ok(),
        SettingId::Named(_) if *id == Notifications::setting_id() => {
            value.read::<Notifications>().is_ok()
        }
        SettingId::Named(_) if *id == Updates::setting_id() => value.read::<Updates>().is_ok(),
        SettingId::Models(_) | SettingId::Instructions(_) | SettingId::Named(_) => false,
    }
}

/// Brings settings up to date with a save, except those that were read at another time.
fn follow(saved: &Saving, settings: &mut Known) {
    let changes = saved.changes.iter();
    let changes = changes.filter(|(id, _)| settings.get(id) == saved.shown.get(id));
    let changes = changes.cloned().collect();
    apply(&changes, settings);
}

fn apply(changes: &Changes, settings: &mut Known) {
    for (id, value) in changes.clone() {
        match value {
            Some(value) => drop(settings.insert(id, value)),
            None => drop(settings.remove(&id)),
        }
    }
}

/// A setting with a new value.
pub fn set<T: Serialize>(id: SettingId, value: &T) -> (SettingId, Option<RawJson>) {
    let value = RawJson::of(value).expect("settings are always valid JSON");
    (id, Some(value))
}

/// The setting that holds [`Relays`].
pub fn relays_id() -> SettingId {
    SettingId::Named("relays".to_owned())
}

/// The setting that holds [`GitTools`].
pub fn git_tools_id() -> SettingId {
    SettingId::Named(GIT_TOOLS.to_owned())
}

/// The setting that holds [`GitToolNames`].
pub fn git_tool_names_id() -> SettingId {
    SettingId::Named(GIT_TOOL_NAMES.to_owned())
}

/// The setting that holds [`BaoTools`].
pub fn bao_tools_id() -> SettingId {
    SettingId::Named(BAO_TOOLS.to_owned())
}

pub fn forge_name(forge: Forge) -> &'static str {
    match forge {
        Forge::GitLab => "GitLab",
        Forge::GitHub => "GitHub",
    }
}

/// Changes one tool, and nothing if it was removed.
pub fn changing_git_tool(id: GitToolId, change: impl Fn(&mut GitTool) + 'static) -> Edit {
    Rc::new(move |network| {
        let mut tools: GitTools = network.setting(&git_tools_id())?;
        change(tools.0.get_mut(&id)?);
        Some(vec![set(git_tools_id(), &tools)])
    })
}

/// As [`changing_git_tool`].
pub fn changing_bao_tool(id: BaoToolId, change: impl Fn(&mut BaoTool) + 'static) -> Edit {
    Rc::new(move |network| {
        let mut tools: BaoTools = network.setting(&bao_tools_id())?;
        change(tools.0.get_mut(&id)?);
        Some(vec![set(bao_tools_id(), &tools)])
    })
}

/// Gives one tool a name, and nothing if it was removed.
pub fn naming_tool(id: ToolId, name: String) -> Edit {
    let id = match id {
        ToolId::Git(id) => id,
        ToolId::Bao(id) => return changing_bao_tool(id, move |tool| tool.name.clone_from(&name)),
    };
    Rc::new(move |network| {
        let GitTools(tools) = network.setting(&git_tools_id())?;
        tools.get(&id)?;
        let mut names = network.git_tool_names();
        names.0.retain(|known, _| tools.contains_key(known));
        names.0.insert(id, name.clone());
        Some(vec![set(git_tool_names_id(), &names)])
    })
}

/// The setting that holds a [`Handover`].
pub fn handover_id() -> SettingId {
    SettingId::Named("handover".to_owned())
}

/// Removes a machine, its place in every group, how it updates, and its look.
pub fn without_machine(network: &Network, machine: &MachineId) -> Changes {
    let mut changes: Changes = vec![(SettingId::Machine(machine.clone()), None)];
    for (id, mut group) in network.groups() {
        if group.machines.remove(machine) {
            changes.push(set(SettingId::Group(id), &group));
        }
    }

    let id = Updates::setting_id();
    let mut updates: Updates = network.setting(&id).unwrap_or_default();
    if updates.by_hand.remove(machine) {
        changes.push(set(id, &updates));
    }

    let mut looks = network.node_looks();
    if looks.0.remove(machine).is_some() {
        changes.push(set(NodeLooks::setting_id(), &looks));
    }

    changes
}

/// Adds the account for OpenCode's free models, if `account` is that one and it is not
/// there yet.
pub fn with_free_account(network: &Network, account: AccountId) -> Changes {
    let id = SettingId::Account(account);
    let is_missing = network.setting::<Account>(&id).is_none();
    let is_needed = account == AccountId::OPENCODE_FREE && is_missing;
    is_needed
        .then(|| set(id, &Account::opencode_free()))
        .into_iter()
        .collect()
}

/// Removes an account, and every use of it.
pub fn without_account(network: &Network, account: AccountId) -> Changes {
    let mut changes: Changes = vec![(SettingId::Account(account), None)];
    for (id, mut route) in network.routes() {
        let before = route.clone();
        for step in &mut route.steps {
            step.choices.retain(|choice| choice.account != account);
        }

        route.steps.retain(|step| !step.choices.is_empty());
        if route != before {
            changes.push(set(SettingId::Route(id), &route));
        }
    }

    changes
}

/// Removes a route, and every use of it.
pub fn without_route(network: &Network, route: RouteId) -> Changes {
    let mut changes: Changes = vec![(SettingId::Route(route), None)];
    for (id, mut group) in network.groups() {
        if group.routes.remove(&route) {
            if group.default_route == Some(route) {
                group.default_route = group.routes.first().copied();
            }

            changes.push(set(SettingId::Group(id), &group));
        }
    }

    changes
}

/// Removes a policy, and the command sets that only it uses. Runtime refuses this
/// while a group uses it.
pub fn without_policy(network: &Network, policy: PolicyId) -> Changes {
    let mut changes: Changes = vec![(SettingId::Policy(policy), None)];
    let (own, others): (Vec<_>, Vec<_>) = network
        .policies()
        .into_iter()
        .partition(|(id, _)| *id == policy);
    let own = own.into_iter().flat_map(|(_, policy)| policy.command_sets);
    let is_unused = |id: &CommandSetId| {
        let mut others = others.iter();
        !others.any(|(_, other)| other.command_sets.contains(id))
    };
    let unused = own.filter(is_unused);
    changes.extend(unused.map(|id| (SettingId::CommandSet(id), None)));
    changes
}

/// Removes the rules for a command from a set, and the set itself if they were
/// its last. Nothing else in the policies that use it runs the command any more.
pub fn without_command(network: &Network, id: CommandSetId, command: &str) -> Option<Changes> {
    let set_id = SettingId::CommandSet(id);
    let known: CommandSet = network.setting(&set_id)?;
    if !known.commands.contains_key(command) {
        return None;
    }

    let runner = Runner::Command(command.to_owned());
    let policies = network.policies().into_iter();
    let users: Vec<_> = policies
        .filter(|(_, policy)| policy.command_sets.contains(&id))
        .collect();
    let mut changes = Changes::new();
    for (other, mut changed) in network.command_sets() {
        let before = changed.clone();
        if other == id {
            changed.commands.remove(command);
        }

        let mut users = users.iter();
        if users.any(|(_, policy)| policy.command_sets.contains(&other)) {
            for rule in changed.commands.values_mut() {
                rule.run_by.remove(&runner);
            }
        }

        if changed.commands.is_empty() {
            changes.push((SettingId::CommandSet(other), None));
        } else if changed != before {
            changes.push(set(SettingId::CommandSet(other), &changed));
        }
    }

    let is_deleted = changes.contains(&(set_id, None));
    for (user, mut policy) in users.into_iter().filter(|_| is_deleted) {
        policy.command_sets.remove(&id);
        changes.push(set(SettingId::Policy(user), &policy));
    }

    Some(changes)
}

/// Removes an MCP server, and every rule about its tools.
pub fn without_mcp_server(network: &Network, server: McpServerId) -> Changes {
    let mut changes: Changes = vec![(SettingId::McpServer(server), None)];
    for (id, mut group) in network.groups() {
        let had_rules = group.tools.remove(&server).is_some();
        let had_rule = group.server_rules.remove(&server).is_some();
        if had_rules || had_rule {
            changes.push(set(SettingId::Group(id), &group));
        }
    }

    changes
}

/// Removes a tool, with its name and rules. Runtime forgets its token.
pub fn without_tool(network: &Network, tool: ToolId) -> Changes {
    let tool = match tool {
        ToolId::Git(tool) => tool,
        ToolId::Bao(tool) => {
            let mut tools = network.bao_tools();
            let removed = tools.0.remove(&tool);
            let changes = removed.map(|_| vec![set(bao_tools_id(), &tools)]);
            return changes.unwrap_or_default();
        }
    };
    let Some(mut tools) = network.setting::<GitTools>(&git_tools_id()) else {
        return Changes::new();
    };
    if tools.0.remove(&tool).is_none() {
        return Changes::new();
    }

    let mut changes = vec![set(git_tools_id(), &tools)];
    let mut names = network.git_tool_names();
    if names.0.remove(&tool).is_some() {
        changes.push(set(git_tool_names_id(), &names));
    }

    changes
}

/// Removes a group, its rules for tools, and its right to read the chats of others.
pub fn without_group(network: &Network, group: GroupId) -> Changes {
    let mut changes: Changes = vec![(SettingId::Group(Some(group)), None)];
    for (id, mut other) in network.groups() {
        if id != Some(group) && other.readers.remove(&Some(group)) {
            changes.push(set(SettingId::Group(id), &other));
        }
    }

    let tools = network.setting::<GitTools>(&git_tools_id());
    if let Some(mut tools) = tools {
        let rules = tools.0.values_mut().map(|tool| tool.rules.remove(&group));
        if rules.flatten().count() > 0 {
            changes.push(set(git_tools_id(), &tools));
        }
    }

    let mut tools = network.bao_tools();
    let rules = tools.0.values_mut().map(|tool| tool.rules.remove(&group));
    if rules.flatten().count() > 0 {
        changes.push(set(bao_tools_id(), &tools));
    }

    changes
}

/// The harness that signs in to the account, unless it is used with a key.
/// Asks for the models of these accounts, apart from those that were asked for
/// before.
pub fn load_missing_models(network: &Entity<Network>, accounts: BTreeSet<AccountId>, cx: &mut App) {
    let known = network.read(cx);
    let missing: Vec<_> = accounts
        .into_iter()
        .filter(|account| known.models(*account).is_none())
        .collect();
    if missing.is_empty() {
        return;
    }

    let network = network.downgrade();
    cx.defer(move |cx| {
        let _ = network.update(cx, |network, cx| {
            for account in missing {
                network.load_models(account, false, cx);
            }
        });
    });
}

fn letters_and_digits(text: &str) -> String {
    let kept = text.chars().filter(char::is_ascii_alphanumeric);
    kept.map(|it| it.to_ascii_lowercase()).collect()
}

/// Whether these are models that need no sign-in and no key. Such an account is only
/// for routes, and people do not see it among their accounts.
pub fn is_free(account: &Account) -> bool {
    matches!(account.kind, AccountKind::Free { .. })
}

pub fn subscription(account: &Account) -> Option<&HarnessId> {
    match &account.kind {
        AccountKind::Subscription { harness } => Some(harness),
        AccountKind::Free { .. } | AccountKind::ApiKey { .. } => None,
    }
}

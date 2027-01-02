//! The app beside a stand-in for Runtime, for every test that works its window.
#![allow(dead_code, reason = "each test program uses its own part of this")]

use std::{
    collections::{BTreeMap, BTreeSet},
    iter,
    time::Duration,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Entity, Role as ElementRole, ScrollDelta, TestAppContext,
    Window,
    base::Root,
    point, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Changes, Network, set},
    theme,
    window::{Page, SettingsWindow},
};
use runtime_client::{Answer, Connection, Request, Update};
use runtime_protocol::{
    account::{AccountModels, AccountStatus, OfferedModel, RouteStatus, SignInEvent},
    backup, bao,
    client::RequestError,
    command::{
        Command, CommandError, ErrorReason, FromServer, HarnessSummary, MachineSummary,
        RelayStatus, Reply,
    },
    git::{self, ActionFilter, RecordedAction, ToolStatus},
    harness::HarnessSettingList,
    id::{AccountId, GroupId, HarnessId, MachineId, ModelId, Timestamp},
    import,
    mcp::{
        self, CallFilter, CallPages, GroupFilter, MissingCalls, RecordedCall, Secret, ServerStatus,
    },
    raw::RawJson,
    settings::{
        Account, AccountKind, Group, GroupPolicy, Machine, Role, Route, RouteChoice, RouteStep,
        SettingId,
    },
};
use serde::Serialize;
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};

pub type Asked = (Command, oneshot::Sender<Answer>);

/// Stands in for Runtime: answers what the app reads, and hands on the rest.
pub struct Runtime {
    pub requests: mpsc::UnboundedReceiver<Request>,
    /// Its other connections with the app.
    pub apart: Vec<mpsc::UnboundedReceiver<Request>>,
    pub updates: mpsc::UnboundedSender<Update>,
    pub machines: Vec<MachineSummary>,
    pub settings: BTreeMap<SettingId, RawJson>,
    pub accounts: Vec<AccountStatus>,
    pub routes: Vec<RouteStatus>,
    pub models: Vec<OfferedModel>,
    pub may_have_more_models: bool,
    pub relays: Vec<RelayStatus>,
    pub harnesses: Vec<HarnessSummary>,
    pub harness_settings: Vec<HarnessSettingList>,
    pub mcp_servers: Vec<ServerStatus>,
    pub calls: Vec<RecordedCall>,
    pub git_tools: Vec<ToolStatus>,
    /// What chats did on Git servers.
    pub actions: Vec<RecordedAction>,
    pub bao_tools: Vec<bao::ToolStatus>,
    pub bao_actions: Vec<bao::RecordedAction>,
    /// The nodes that a list of all nodes says it has no calls of.
    pub missing: Vec<MissingCalls>,
    /// Leaves questions for calls to the test.
    pub holds_calls: bool,
    pub backup: backup::Status,
    pub import: import::Status,
}

impl Runtime {
    fn next_request(&mut self) -> Option<Request> {
        let mut connections = iter::once(&mut self.requests).chain(&mut self.apart);
        connections.find_map(|requests| requests.try_recv().ok())
    }

    fn list_calls(&self, filter: &CallFilter) -> mcp::Reply {
        let older_than = match &filter.pages {
            Some(CallPages::Network(last)) => last.as_ref(),
            _ => None,
        };
        let start = older_than.map_or(0, |last| {
            let mut calls = self.calls.iter();
            let found =
                calls.position(|call| call.id == last.id && call.node.as_ref() == Some(&last.node));
            found.map_or(self.calls.len(), |place| place + 1)
        });
        let calls = self.calls.iter().skip(start).filter(|call| {
            let of_group = is_of(filter.group, call.group);
            let of_worker = filter.worker.as_ref().is_none_or(|it| *it == call.worker);
            let of_server = filter.server.is_none_or(|it| it == call.tool.server);
            of_group && of_worker && of_server
        });
        let most = usize::try_from(filter.limit).unwrap();
        let mut calls: Vec<RecordedCall> = calls.take(most).cloned().collect();
        if filter.pages.is_some() {
            let missing = self.missing.clone();
            return mcp::Reply::NetworkCalls { calls, missing };
        }

        for call in &mut calls {
            call.node = None;
        }

        mcp::Reply::Calls(calls)
    }

    fn list_actions(&self, filter: &ActionFilter) -> git::Reply {
        let is_wanted = |group, worker: &MachineId| {
            let of_worker = filter.worker.as_ref().is_none_or(|it| it == worker);
            is_of(filter.group, group) && of_worker
        };
        let actions = self.actions.iter();
        let actions = actions.filter(|it| is_wanted(it.group, &it.worker));
        let bao_actions = self.bao_actions.iter().filter(|_| filter.with_bao);
        let bao_actions = bao_actions.filter(|it| is_wanted(it.group, &it.worker));
        git::Reply::Actions {
            actions: actions.cloned().collect(),
            bao_actions: bao_actions.cloned().collect(),
            missing: self.missing.clone(),
        }
    }

    /// What the settings in a change are now.
    fn values_of(&self, changes: &Changes) -> Changes {
        let ids = changes.iter().map(|(id, _)| id);
        let values = ids.map(|id| (id.clone(), self.settings.get(id).cloned()));
        values.collect()
    }

    fn answer(&self, command: &Command) -> Option<Reply> {
        let settings = self.settings.clone().into_iter();
        let told =
            |id: &SettingId| !matches!(id, SettingId::Models(_) | SettingId::Instructions(_));
        let settings = settings.filter(|(id, _)| told(id)).collect();
        Some(match command {
            Command::FollowNetwork => Reply::Done,
            Command::ListMachines => Reply::Machines(self.machines.clone()),
            Command::ReadSettings => Reply::Settings(settings),
            Command::ListAccounts => Reply::Accounts(self.accounts.clone()),
            Command::ListRoutes => Reply::Routes(self.routes.clone()),
            Command::ListRelays => Reply::Relays(self.relays.clone()),
            Command::ListHarnesses => Reply::Harnesses(self.harnesses.clone()),
            Command::ListHarnessSettings { harness } => {
                let mut known = self.harness_settings.iter();
                Reply::HarnessSettings(known.find(|list| list.harness == *harness)?.clone())
            }
            Command::ListModels { account, .. } => Reply::Models(AccountModels {
                account: *account,
                harnesses: vec![HarnessId::new("opencode"), HarnessId::new("claude")],
                models: Some(self.models.clone()),
                may_have_more: self.may_have_more_models,
                read_at: Some(Timestamp(0)),
            }),
            Command::ListMcpServers => Reply::McpServers(self.mcp_servers.clone()),
            Command::Mcp(mcp::Request::ListCalls(filter)) if !self.holds_calls => {
                Reply::Mcp(self.list_calls(filter))
            }
            Command::Git(git::Request::ListTools) => {
                Reply::Git(git::Reply::Tools(self.git_tools.clone()))
            }
            Command::Bao(bao::Request::ListTools) => {
                Reply::Bao(bao::Reply::Tools(self.bao_tools.clone()))
            }
            Command::Git(git::Request::ListActions(filter)) => {
                Reply::Git(self.list_actions(filter))
            }
            Command::Backup(backup::Request::Read) => Reply::Backup(self.backup.clone()),
            Command::ImportChats(import::Request::Read) => Reply::ChatImport(self.import.clone()),
            _ => return None,
        })
    }
}

fn is_of(filter: GroupFilter, group: Option<GroupId>) -> bool {
    match filter {
        GroupFilter::Any => true,
        GroupFilter::NoGroup => group.is_none(),
        GroupFilter::Group(wanted) => group == Some(wanted),
    }
}

pub const CHANGED_ELSEWHERE: &str = "Somebody else changed these settings first";

pub struct Screen {
    pub runtime: Runtime,
    pub view: Entity<SettingsWindow>,
    pub window: AnyWindowHandle,
    /// Where the choice of how the app looks is kept.
    pub folder: TempDir,
    browser: Option<oneshot::Sender<Secret>>,
}

impl Screen {
    /// The app, connected to a Runtime with these settings.
    pub fn open(page: Page, settings: Changes, cx: &mut TestAppContext) -> Self {
        Self::open_with(page, settings, |_| {}, cx)
    }

    /// Like [`Self::open`], where Runtime has more to tell from the start.
    pub fn open_with(
        page: Page,
        settings: Changes,
        prepare: impl FnOnce(&mut Runtime),
        cx: &mut TestAppContext,
    ) -> Self {
        let settings: BTreeMap<_, _> = settings
            .into_iter()
            .filter_map(|(id, value)| Some((id, value?)))
            .collect();
        let machines = settings.contains_key(&own_machine().0);
        let machines = machines.then(atlas_summary);
        let (connection, requests) = Connection::new();
        let (updates, received) = mpsc::unbounded_channel();
        cx.update(gpui_kit::init);
        let folder = tempfile::tempdir().unwrap();
        let look = folder.path().join("appearance.json");
        cx.update(|cx| ui_appearance::init(look, theme::SIZES, cx));
        let network: Entity<Network> = cx.new(|cx| Network::new(connection, received, cx));
        let mut shown = None;
        let window = cx.open_window(size(px(1120.), px(720.)), |window, cx| {
            let view = cx.new(|cx| SettingsWindow::new(network, page, window, cx));
            shown = Some(view.clone());
            Root::new(view, window, cx)
        });
        let mut screen = Self {
            view: shown.unwrap(),
            runtime: Runtime {
                requests,
                apart: Vec::new(),
                updates,
                machines: machines.into_iter().collect(),
                settings,
                accounts: Vec::new(),
                routes: Vec::new(),
                models: Vec::new(),
                may_have_more_models: false,
                relays: Vec::new(),
                harnesses: Vec::new(),
                harness_settings: Vec::new(),
                mcp_servers: Vec::new(),
                calls: Vec::new(),
                git_tools: Vec::new(),
                actions: Vec::new(),
                bao_tools: Vec::new(),
                bao_actions: Vec::new(),
                missing: Vec::new(),
                holds_calls: false,
                backup: backup::Status::default(),
                import: import::Status::default(),
            },
            window: window.into(),
            folder,
            browser: None,
        };
        prepare(&mut screen.runtime);
        screen.tell(Update::Connected);
        assert!(screen.asked(cx).is_empty());
        screen
    }

    pub fn tell(&self, update: Update) {
        self.runtime.updates.send(update).unwrap();
    }

    /// Has the app read everything again, as when Runtime says it changed.
    pub fn read_again(&mut self, cx: &mut TestAppContext) {
        self.tell(Update::Message(FromServer::NetworkChanged));
        assert!(self.asked(cx).is_empty());
    }

    /// Chooses from the menu that a control opens.
    pub fn choose(&self, control: &str, item: &str, cx: &mut TestAppContext) {
        self.click(control, cx);
        self.click(item, cx);
    }

    pub fn sign_in(&self, event: SignInEvent) {
        self.tell(Update::Message(FromServer::SignIn(event)));
    }

    /// Answers all that the app reads, and returns what else it asked for.
    pub fn asked(&mut self, cx: &mut TestAppContext) -> Vec<Asked> {
        let mut others = Vec::new();
        cx.run_until_parked();
        while let Some(request) = self.runtime.next_request() {
            let (command, answer) = match request {
                Request::Command { command, answer } => (command, answer),
                Request::Apart(requests) => {
                    self.runtime.apart.push(requests);
                    continue;
                }
                Request::AwaitBrowser { answer } => {
                    self.browser = Some(answer);
                    continue;
                }
                Request::StartRuntime | Request::RestartRuntime | Request::Desktop(_) => {
                    panic!("not a command")
                }
            };
            match self.runtime.answer(&command) {
                Some(reply) => drop(answer.send(Ok(reply))),
                None => others.push((command, answer)),
            }

            cx.run_until_parked();
        }

        others
    }

    /// Where to send the address that the browser ends on.
    pub fn asked_for_browser(&mut self, cx: &mut TestAppContext) -> oneshot::Sender<Secret> {
        assert!(self.asked(cx).is_empty());
        self.browser.take().unwrap()
    }

    pub fn asked_one(&mut self, cx: &mut TestAppContext) -> Asked {
        let mut asked = self.asked(cx);
        assert_eq!(asked.len(), 1, "{asked:?}");
        asked.remove(0)
    }

    /// The changes that the app wants saved, which Runtime then saves.
    pub fn saved(&mut self, cx: &mut TestAppContext) -> Changes {
        let (command, answer) = self.asked_one(cx);
        let Command::ChangeSettings { changes, based_on } = command else {
            panic!("not a change: {command:?}");
        };
        assert_eq!(based_on, self.runtime.values_of(&changes));
        for (id, value) in changes.clone() {
            match value {
                Some(value) => drop(self.runtime.settings.insert(id, value)),
                None => drop(self.runtime.settings.remove(&id)),
            }
        }

        answer.send(Ok(Reply::Done)).unwrap();
        cx.run_until_parked();
        changes
    }

    /// Somebody else changes a setting.
    pub fn change_elsewhere<T: Serialize>(&mut self, id: SettingId, value: &T) {
        let (id, value) = set(id, value);
        self.runtime.settings.insert(id, value.unwrap());
    }

    /// Runtime saves nothing, because the app wants to change settings that are no longer
    /// what it showed.
    pub fn refuse_changed(&mut self, cx: &mut TestAppContext) {
        let (command, answer) = self.asked_one(cx);
        let Command::ChangeSettings { changes, based_on } = command else {
            panic!("not a change: {command:?}");
        };
        assert_ne!(based_on, self.runtime.values_of(&changes));
        let refusal = refused_for(ErrorReason::Changed, CHANGED_ELSEWHERE);
        answer.send(refusal).unwrap();
        assert!(self.asked(cx).is_empty());
        cx.executor().advance_clock(Duration::from_secs(1));
    }

    pub fn act<R>(
        &self,
        cx: &mut TestAppContext,
        act: impl FnOnce(&mut Window, &mut App) -> R,
    ) -> R {
        cx.run_until_parked();
        let result = cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        });
        cx.run_until_parked();
        result.unwrap()
    }

    pub fn sees(&self, label: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| !window.find_all_by_label(label).is_empty())
    }

    /// Whether something, such as a dialog, has this as its description.
    pub fn is_described(&self, text: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| {
            let mut elements = window.elements().into_iter();
            elements.any(|element| element.description() == Some(text))
        })
    }

    pub fn click(&self, label: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            window.drag(place, place, cx);
        });
    }

    /// Clicks the entry of a list, and not the title of its page.
    pub fn click_link(&self, label: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            let named = window.find_all_by_label(label).into_iter();
            let mut links = named.filter(|named| named.role() == Some(ElementRole::Link));
            let place = links.next().unwrap().bounds().center();
            window.drag(place, place, cx);
        });
    }

    /// Scrolls the list with this ID by this many pixels.
    pub fn scroll(&self, id: &'static str, by: f32, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            window.scroll(id, ScrollDelta::Pixels(point(px(0.), px(by))), cx);
        });
    }

    pub fn write(&self, text: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    pub fn press(&self, key: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.press(key, cx));
    }
}

pub fn atlas() -> MachineId {
    MachineId::new("atlas-id")
}

pub fn atlas_summary() -> MachineSummary {
    MachineSummary {
        machine: atlas(),
        name: "atlas".to_owned(),
        is_this_machine: true,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
        updates: None,
    }
}

pub fn own_machine() -> (SettingId, Option<RawJson>) {
    let machine = Machine {
        name: "atlas".to_owned(),
        role: Role::ControlPlane,
        can_change_settings: true,
        vnc: false,
    };
    set(SettingId::Machine(atlas()), &machine)
}

pub fn no_group() -> Group {
    Group {
        name: "No Group".to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: BTreeSet::from([atlas()]),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

/// What a network has just after it was started.
pub fn new_network() -> Changes {
    vec![own_machine(), set(SettingId::Group(None), &no_group())]
}

pub fn subscription(name: &str) -> (AccountId, Changes) {
    let id = AccountId::generate();
    let account = Account {
        name: name.to_owned(),
        kind: AccountKind::Subscription {
            harness: HarnessId::new("claude"),
        },
        monthly_limit: None,
    };
    (id, vec![set(SettingId::Account(id), &account)])
}

pub fn choice(account: AccountId, model: &str) -> RouteChoice {
    RouteChoice {
        harness: HarnessId::new("claude"),
        model: ModelId::new(model),
        account,
        effort: None,
    }
}

pub fn route(name: &str, steps: Vec<Vec<RouteChoice>>) -> Route {
    let steps = steps.into_iter().map(|choices| RouteStep { choices });
    Route {
        name: name.to_owned(),
        steps: steps.collect(),
    }
}

pub fn read<T: serde::de::DeserializeOwned>(changes: &Changes, id: &SettingId) -> T {
    let mut changes = changes.iter();
    let (_, value) = changes.find(|(known, _)| known == id).unwrap();
    value.as_ref().unwrap().read().unwrap()
}

pub fn refused(message: &str) -> Answer {
    refused_for(ErrorReason::Conflict, message)
}

pub fn refused_for(reason: ErrorReason, message: &str) -> Answer {
    Err(RequestError::Refused(CommandError {
        reason,
        message: message.to_owned(),
    }))
}

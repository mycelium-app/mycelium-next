//! What the router has to know: the agents on each machine and the usage of
//! each account. Every machine reports its own part to the control plane, which
//! tells the others.

use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use anyhow::Result;
use runtime_access::{Move, Refusal, Setting};
use runtime_harness::harness::Harness;
use runtime_log::ChatState;
use runtime_protocol::{
    account::{
        AccountStatus, ChoiceState, ChoiceStatus, Login, LoginState, LoginStatus, ModelList,
        MonthSpending, RouteStatus, Spending,
    },
    command::{CommandError, ErrorReason, HarnessState, HarnessSummary, MachineChat, MachineLink},
    id::{
        AccountId, ChatId, GroupId, HarnessId, MachineId, McpServerId, ModelId, RouteId, Timestamp,
    },
    log::{AgentChoice, AgentStarting, MoveReason},
    raw::RawJson,
    settings::{
        Account, AccountKind, ApiFormat, Group, GroupPolicy, Handover, Machine, Role, Route,
        RouteChoice, RouteStep, SettingId, SummaryBy,
    },
    updates::UpdateStatus,
    usage::{RefusalReason, UsageReading, UsageRefusal},
};
use runtime_proxy::messages::Counted;
use runtime_router::{
    Current, MachineState, Obstacle, Placement, Request, Router, RunningChat, Usage, Verdict, Wait,
    When,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use tokio::sync::watch;

use crate::{
    blocking::blocking,
    clock::{now, since_boot},
    files::write_private,
    harness_settings::{cannot_start, usable_settings},
    network::{Network, not_allowed, out_of_contact},
    refusal::refusal,
    spending::month_of,
};

/// A machine that was not heard of for this long counts as offline.
const FRESH: Duration = Duration::from_secs(30);
const MODEL_REFUSED_FOR_MS: u64 = 60 * 60 * 1000;
const DELETED_ROUTE: &str = "This chat's route was deleted. Choose another route to continue.";
const NO_ROUTES: &str = "There are no routes yet. Set one up in Runtime settings to continue.";
const LOST_ROUTE: &str =
    "This chat's group can no longer use its route. Choose another route to continue.";
const UNREAD_REASON: &str = "The machine has another version of Mycelium Runtime, and this one cannot read whether it can enforce policies. Update Mycelium Runtime on all machines";
const MOST_USABLE_FIRST: [ChoiceState; 6] = [
    ChoiceState::Available,
    ChoiceState::NearLimit,
    ChoiceState::UsedUp,
    ChoiceState::NoLongerOffered,
    ChoiceState::SignedOut,
    ChoiceState::NoMachine,
];

/// What this machine found out itself, and what the others reported.
#[derive(Clone)]
pub struct Routing(Arc<Shared>);

struct Shared {
    file: PathBuf,
    version: String,
    known: Mutex<Known>,
    /// Whether the file may be written, which it may not outside a network. Held
    /// while it is written, so that the newest content stays.
    is_kept: tokio::sync::Mutex<bool>,
    /// Told when another choice may be right.
    changed: watch::Sender<()>,
    /// Told when this machine has something new to report.
    own_changed: watch::Sender<()>,
}

#[derive(Default)]
struct Known {
    own: Report,
    /// Whether `own` says if policies can be enforced.
    has_looked_at_sandbox: bool,
    agents: BTreeMap<ChatId, RunningAgent>,
    joined_at: Option<Timestamp>,
    sandbox_gaps: Vec<String>,
    reached_servers: Vec<McpServerId>,
    harness_versions: BTreeMap<HarnessId, String>,
    updates: Option<UpdateStatus>,
    server_changes: u64,
    others: BTreeMap<MachineId, Heard>,
    /// What of the reports of each machine was logged as left out.
    left_out: BTreeMap<MachineId, BTreeSet<&'static str>>,
    usage: Usage,
}

struct Heard {
    report: Report,
    /// Since this machine started.
    at: Duration,
}

/// One machine's part.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    harnesses: BTreeMap<HarnessId, FoundHarness>,
    /// Why the machine cannot enforce any policy.
    no_policies: Option<String>,
    /// The newest of each account.
    readings: BTreeMap<AccountId, UsageReading>,
    /// The newest of each kind.
    refusals: Vec<UsageRefusal>,
    /// Those that an agent of this machine refused.
    refused_models: Vec<RefusedModel>,
    keys: BTreeMap<AccountId, KnownKey>,
    /// Grows when an MCP server that runs there has another status.
    server_changes: u64,
    /// The MCP servers that the machine reaches.
    reached_servers: Vec<McpServerId>,
    spending: BTreeMap<AccountId, KnownSpending>,
    /// Those of the chats with a turn in progress.
    running: Vec<RunningAs>,
    about: About,
}

impl Report {
    /// Reads what arrived, so that a newer version can say things that this one
    /// does not know. Each entry of a map or list, and each single value, that
    /// cannot be read is left out by itself. If that is why the machine cannot
    /// enforce policies, it still counts as unable to. Also names the fields of
    /// which something was left out.
    fn read(arrived: Value) -> (Self, BTreeSet<&'static str>) {
        let Value::Object(mut fields) = arrived else {
            return (Self::default(), BTreeSet::from(["everything"]));
        };
        let mut left_out = BTreeSet::new();
        let out = &mut left_out;
        let mut about: Map<String, Value> = value_of(&mut fields, "about", out);
        let mut report = Self {
            harnesses: map_of(&mut fields, "harnesses", out),
            no_policies: value_of(&mut fields, "no_policies", out),
            readings: map_of(&mut fields, "readings", out),
            refusals: list_of(&mut fields, "refusals", out),
            refused_models: list_of(&mut fields, "refused_models", out),
            keys: map_of(&mut fields, "keys", out),
            server_changes: value_of(&mut fields, "server_changes", out),
            reached_servers: list_of(&mut fields, "reached_servers", out),
            spending: map_of(&mut fields, "spending", out),
            running: list_of(&mut fields, "running", out),
            about: About {
                version: value_of(&mut about, "version", out),
                joined_at: value_of(&mut about, "joined_at", out),
                chats: list_of(&mut about, "chats", out),
                links: list_of(&mut about, "links", out),
                sandbox_gaps: list_of(&mut about, "sandbox_gaps", out),
                harness_versions: map_of(&mut about, "harness_versions", out),
                updates: value_of(&mut about, "updates", out),
                knows_repositories: value_of(&mut about, "knows_repositories", out),
            },
        };
        if left_out.contains("no_policies") {
            report.no_policies = Some(UNREAD_REASON.to_owned());
        }

        (report, left_out)
    }

    /// A round trip takes a little longer or shorter each time. That is no news.
    fn says_the_same_as(&self, other: &Self) -> bool {
        let [one, other] = [self, other].map(|report| {
            let mut report = report.clone();
            for link in &mut report.about.links {
                link.took_ms = None;
            }

            report
        });
        one == other
    }
}

/// What a machine tells about itself, for people to see.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct About {
    pub version: Option<String>,
    pub joined_at: Option<Timestamp>,
    pub chats: Vec<MachineChat>,
    pub links: Vec<MachineLink>,
    pub sandbox_gaps: Vec<String>,
    pub harness_versions: BTreeMap<HarnessId, String>,
    pub updates: Option<UpdateStatus>,
    /// Whether it knows chats with a repository.
    pub knows_repositories: bool,
}

/// An agent of this machine.
#[derive(PartialEq, Eq)]
struct RunningAgent {
    chat: MachineChat,
    /// `None` between turns, and without an account.
    turn: Option<RunningAs>,
}

/// What the provider said about the API key that was set at this time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KnownKey {
    works: Option<bool>,
    at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct KnownSpending {
    /// `None` if there is nothing to go by.
    spending: Option<Spending>,
    /// `None` from a version before 0.8.0 too.
    #[serde(default)]
    counted: Option<Counted>,
    #[serde(default)]
    credits_left: Option<u64>,
    at: Timestamp,
}

impl KnownSpending {
    fn counted(&self) -> Option<Counted> {
        self.counted.or(match self.spending {
            Some(Spending::ThroughRuntime { used, since }) => Some(Counted { used, since }),
            _ => None,
        })
    }
}

/// A model that an agent did not offer when it was started with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedModel {
    pub harness: HarnessId,
    pub account: AccountId,
    /// Whether it used the login for chats with a policy.
    pub sandboxed: bool,
    pub model: ModelId,
    pub at: Timestamp,
}

/// What an agent that uses an account was started with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RunningAs {
    account: AccountId,
    harness: HarnessId,
    model: Option<ModelId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FoundHarness {
    is_installed: bool,
    /// The harness's own login, which people also use outside Runtime.
    own_login: FoundLogin,
    /// The login folders of its accounts.
    accounts: BTreeMap<AccountId, FoundLogin>,
    /// Those for chats with a policy.
    sandboxed_accounts: BTreeMap<AccountId, FoundLogin>,
    /// Why the settings keep its agent from starting on this version.
    #[serde(default)]
    cannot_start: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct FoundLogin {
    is_signed_in: bool,
    /// Empty if the agent did not name any.
    models: BTreeSet<ModelId>,
    /// Why nobody knows whether it is signed in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_checked: Option<String>,
}

/// A report, and how long ago its machine made it.
#[derive(Clone, Debug, Serialize)]
pub struct Told {
    machine: MachineId,
    report: Report,
    age_ms: u64,
}

impl Routing {
    /// Goes on with what this machine knew before a restart. It tells the others
    /// that it runs `version`.
    pub async fn open(file: PathBuf, version: &str) -> Self {
        let path = file.clone();
        let saved = blocking(move || std::fs::read(path).ok()).await;
        let saved = saved.and_then(|saved| serde_json::from_slice(&saved).ok());
        let (own, _) = saved.map(Report::read).unwrap_or_default();
        let mut known = Known::default();
        known.count_news(&Report::default(), &own);
        known.has_looked_at_sandbox = !own.harnesses.is_empty();
        known.own = own;
        Self(Arc::new(Shared {
            file,
            version: version.to_owned(),
            known: Mutex::new(known),
            is_kept: tokio::sync::Mutex::default(),
            changed: watch::Sender::default(),
            own_changed: watch::Sender::default(),
        }))
    }

    /// Lets what is found out from now on be saved with the network.
    pub async fn keep(&self) {
        *self.0.is_kept.lock().await = true;
    }

    /// Forgets everything about a network that this machine leaves. Nothing is
    /// saved again until [`Routing::keep`].
    pub async fn forget(&self) {
        let mut is_kept = self.0.is_kept.lock().await;
        *is_kept = false;
        let mut known = self.lock();
        *known = Known {
            sandbox_gaps: mem::take(&mut known.sandbox_gaps),
            harness_versions: mem::take(&mut known.harness_versions),
            updates: known.updates.take(),
            ..Known::default()
        };
        drop(known);
        self.0.changed.send_replace(());
    }

    /// Wakes when a chat may have another place to go.
    pub fn follow(&self) -> watch::Receiver<()> {
        self.0.changed.subscribe()
    }

    /// Wakes when there is something new for [`Routing::report`].
    pub fn follow_own(&self) -> watch::Receiver<()> {
        self.0.own_changed.subscribe()
    }

    /// `settings` are those that this machine follows, and `links` the connections
    /// that it has now.
    pub fn report(&self, settings: &[(SettingId, RawJson)], links: Vec<MachineLink>) -> Report {
        let known = self.lock();
        let agents = known.agents.values();
        let mut report = Report {
            running: agents.filter_map(|agent| agent.turn.clone()).collect(),
            about: known.about(&self.0.version, links),
            server_changes: known.server_changes,
            reached_servers: known.reached_servers.clone(),
            ..known.own.clone()
        };
        drop(known);
        for (harness, found) in &mut report.harnesses {
            let harness = Harness::from_id(harness);
            found.cannot_start = harness.and_then(|harness| cannot_start(settings, harness));
        }

        report
    }

    pub fn version(&self) -> &str {
        &self.0.version
    }

    pub fn about_this_machine(&self, links: Vec<MachineLink>) -> About {
        self.lock().about(&self.0.version, links)
    }

    /// What another machine last told. `None` if it has not told anything yet.
    pub fn about(&self, machine: &MachineId) -> Option<About> {
        let known = self.lock();
        known.others.get(machine).map(|it| it.report.about.clone())
    }

    /// Everything `asker` may not know yet, on a control plane node, with `own`
    /// as the report of this machine, which is `me`. Leaves out
    /// the chats of groups that it may not open.
    pub fn tell(
        &self,
        asker: &MachineId,
        me: &MachineId,
        own: Report,
        may_open: impl Fn(Option<GroupId>) -> bool,
    ) -> Vec<Told> {
        let own = Told {
            machine: me.clone(),
            report: own,
            age_ms: 0,
        };
        let known = self.lock();
        let others = known.others.iter().filter(|(machine, _)| *machine != asker);
        let others = others.map(|(machine, heard)| Told {
            machine: machine.clone(),
            report: heard.report.clone(),
            age_ms: since_boot().saturating_sub(heard.at).as_millis() as u64,
        });
        let told = others.chain([own]).map(|mut told| {
            let chats = &mut told.report.about.chats;
            chats.retain(|chat| may_open(chat.group));
            told
        });
        told.collect()
    }

    /// Takes in a list as [`Routing::tell`] makes it. An entry that does not say
    /// whose report it is, or how old, is left out.
    pub fn hear_all(&self, told: Vec<Value>, me: &MachineId) {
        for told in told {
            let Value::Object(mut told) = told else {
                continue;
            };
            let machine = told.remove("machine");
            let machine =
                machine.and_then(|machine| serde_json::from_value::<MachineId>(machine).ok());
            let age_ms = told.remove("age_ms").and_then(|age| age.as_u64());
            let (Some(machine), Some(age_ms)) = (machine, age_ms) else {
                continue;
            };
            if machine != *me {
                let report = told.remove("report").unwrap_or_default();
                self.hear(machine, report, Duration::from_millis(age_ms));
            }
        }
    }

    /// Counts the machine as heard of, however much of the report can be read.
    pub fn hear(&self, machine: MachineId, report: Value, age: Duration) {
        let (report, left_out) = Report::read(report);
        let not_logged = self.lock().not_logged(&machine, left_out);
        if !not_logged.is_empty() {
            let names = not_logged.join(", ");
            eprintln!(
                "Machine {machine} reported something that this version cannot read. Left out: {names}"
            );
        }

        let at = since_boot().saturating_sub(age);
        let mut known = self.lock();
        let earlier = known.others.get(&machine);
        if earlier.is_some_and(|earlier| earlier.at >= at) {
            return;
        }

        let is_news = earlier
            .is_none_or(|earlier| !earlier.report.says_the_same_as(&report) || !earlier.is_fresh());
        let before = known.others.remove(&machine);
        let before = before.map(|before| before.report).unwrap_or_default();
        known.count_news(&before, &report);
        known.others.insert(machine, Heard { report, at });
        drop(known);
        if is_news {
            self.0.changed.send_replace(());
        }
    }

    /// Takes in whether this machine has an agent, whose logins with `accounts` are looked
    /// at next.
    pub async fn found_harness(
        &self,
        harness: &HarnessId,
        is_installed: bool,
        accounts: &[AccountId],
    ) {
        self.change_own(|known| {
            let found = known.own.harnesses.entry(harness.clone()).or_default();
            found.is_installed = is_installed;
            let is_kept = |account: &AccountId| is_installed && accounts.contains(account);
            found.accounts.retain(|account, _| is_kept(account));
            found
                .sandboxed_accounts
                .retain(|account, _| is_kept(account));
            if !is_installed {
                found.own_login = FoundLogin::default();
            }
        })
        .await;
    }

    /// Takes in why this machine can enforce no policy.
    pub async fn found_sandbox(&self, no_policies: Option<&str>) {
        let mut is_first = false;
        self.change_own(|known| {
            known.own.no_policies = no_policies.map(str::to_owned);
            is_first = !mem::replace(&mut known.has_looked_at_sandbox, true);
        })
        .await;
        if is_first {
            self.0.changed.send_replace(());
        }
    }

    /// Takes in one login of an agent that [`Routing::found_harness`] has named.
    /// `not_checked` says why nobody knows whether it is signed in. Returns whether the
    /// login was found otherwise before.
    pub async fn found_login(&self, summary: &HarnessSummary, not_checked: Option<String>) -> bool {
        let mut is_new = false;
        let login = FoundLogin {
            not_checked,
            ..FoundLogin::from(summary)
        };
        self.change_own(|known| {
            let Some(harness) = known.own.harnesses.get_mut(&summary.harness) else {
                return;
            };
            let before = match summary.account {
                Some(account) if summary.sandboxed => {
                    harness.sandboxed_accounts.insert(account, login.clone())
                }
                Some(account) => harness.accounts.insert(account, login.clone()),
                None if summary.sandboxed => return,
                None => Some(mem::replace(&mut harness.own_login, login.clone())),
            };
            is_new = before.as_ref() != Some(&login);
            if !is_new {
                return;
            }

            known.own.refused_models.retain(|refused| {
                let is_of_login = refused.harness == summary.harness
                    && refused.sandboxed == summary.sandboxed
                    && summary.account.is_none_or(|it| it == refused.account);
                !is_of_login
            });
        })
        .await;
        is_new
    }

    /// Whether an earlier check of the login said how it is.
    pub fn knows_login(&self, login: &Login) -> bool {
        let known = self.lock();
        let Some(found) = known.own.harnesses.get(&login.harness) else {
            return false;
        };
        let found = match login.account {
            Some(account) if login.sandboxed => found.sandboxed_accounts.get(&account),
            Some(account) => found.accounts.get(&account),
            None => Some(&found.own_login).filter(|it| **it != FoundLogin::default()),
        };
        found.is_some_and(|found| found.not_checked.is_none())
    }

    /// Whether the newest check of a login of this agent did not say how it is.
    pub fn has_unchecked_logins(&self, harness: Harness) -> bool {
        let known = self.lock();
        let found = known.own.harnesses.get(&HarnessId::new(harness.id()));
        found.is_some_and(|found| {
            let accounts = found.accounts.values();
            let mut logins = accounts.chain(found.sandboxed_accounts.values());
            logins.any(|login| login.not_checked.is_some())
        })
    }

    /// Whether somebody signed in to the account's own folder on this machine.
    pub fn has_login_folder(&self, harness: &HarnessId, account: AccountId) -> bool {
        let known = self.lock();
        let found = known.own.harnesses.get(harness);
        let login = found.and_then(|found| found.accounts.get(&account));
        login.is_some_and(|login| login.is_signed_in)
    }

    pub async fn record_reading(&self, reading: UsageReading) {
        self.change_own(|known| {
            known.usage.record_reading(reading.clone());
            known.own.readings.insert(reading.account, reading);
        })
        .await;
    }

    pub async fn record_refusal(&self, refusal: UsageRefusal) {
        self.change_own(|known| {
            known.usage.record_refusal(refusal.clone());
            known.own.refusals.retain(|kept| {
                (kept.account, &kept.model, kept.reason)
                    != (refusal.account, &refusal.model, refusal.reason)
            });
            known.own.refusals.push(refusal);
        })
        .await;
    }

    /// Has the router leave the model out for chats that would use the same login, until
    /// the login changes or an hour has passed.
    pub async fn record_refused_model(&self, refused: RefusedModel) {
        self.change_own(|known| {
            known.own.refused_models.retain(|kept| {
                let is_same = RefusedModel {
                    at: refused.at,
                    ..kept.clone()
                } == refused;
                !is_same && kept.counts_at(refused.at)
            });
            known.own.refused_models.push(refused);
        })
        .await;
    }

    /// Forgets what any machine knew about the account's API key before `at`.
    pub async fn replace_key(&self, account: AccountId, at: Timestamp) {
        self.change_own(|known| {
            known.own.keys.insert(account, KnownKey { works: None, at });
        })
        .await;
    }

    /// Changes nothing if the account has another key by now.
    pub async fn record_key(&self, account: AccountId, set_at: Timestamp, works: bool) {
        self.change_own(|known| {
            let key = known.own.keys.get_mut(&account);
            if let Some(key) = key.filter(|key| key.at == set_at) {
                key.works = Some(works);
            }
        })
        .await;
    }

    /// Takes in what the provider of the account's key said when it was asked at
    /// `at`. A key that was entered since keeps what is known about it.
    pub async fn record_spending(
        &self,
        account: AccountId,
        at: Timestamp,
        works: Option<bool>,
        spending: Option<Spending>,
        counted: Option<Counted>,
        credits_left: Option<u64>,
    ) {
        self.change_own(|known| {
            if known.key(account).is_some_and(|key| key.at > at) {
                return;
            }

            let reading = KnownSpending {
                spending,
                counted,
                credits_left,
                at,
            };
            known.own.spending.insert(account, reading);
            if works.is_some() && works != known.key_works(account) {
                known.own.keys.insert(account, KnownKey { works, at });
            }
        })
        .await;
    }

    /// Whether what goes through the account's key can be counted in dollars.
    pub fn has_prices(&self, account: AccountId) -> bool {
        self.lock().through_runtime(account, now()).is_some()
    }

    /// Says whether an agent of the chat runs here, and how it was started.
    pub fn set_agent(&self, chat: ChatId, agent: Option<(&ChatState, &AgentStarting)>) {
        let agent = agent.map(|(state, started)| RunningAgent {
            chat: MachineChat {
                chat,
                group: state.group,
                harness: started.harness.clone(),
                account: started.account,
                status: state.status(),
            },
            turn: state.turn.as_ref().and_then(|_| RunningAs::of(started)),
        });
        let mut known = self.lock();
        let is_new = known.agents.get(&chat) != agent.as_ref();
        match agent {
            Some(agent) => known.agents.insert(chat, agent),
            None => known.agents.remove(&chat),
        };
        drop(known);
        if is_new {
            self.0.own_changed.send_replace(());
        }
    }

    /// Tells whoever follows the network, on any machine, that an MCP server has
    /// another status.
    pub fn server_changed(&self) {
        self.lock().server_changes += 1;
        self.0.own_changed.send_replace(());
    }

    pub fn set_joined(&self, at: Option<Timestamp>) {
        self.lock().joined_at = at;
        self.0.own_changed.send_replace(());
    }

    pub fn tell_updates(&self, updates: UpdateStatus) {
        let updates = Some(updates);
        let is_new = {
            let mut known = self.lock();
            let is_new = known.updates != updates;
            known.updates = updates;
            is_new
        };

        if is_new {
            self.0.own_changed.send_replace(());
        }
    }

    /// What the sandboxes of this machine cannot do, for people to see on every machine.
    pub fn tell_sandbox_gaps(&self, gaps: Vec<String>) {
        let is_new = {
            let mut known = self.lock();
            let is_new = known.sandbox_gaps != gaps;
            known.sandbox_gaps = gaps;
            is_new
        };

        if is_new {
            self.0.own_changed.send_replace(());
        }
    }

    /// The MCP servers that this machine reaches, so that each router can be told by which
    /// machines.
    pub fn tell_reached_servers(&self, servers: Vec<McpServerId>) {
        let is_new = {
            let mut known = self.lock();
            let is_new = known.reached_servers != servers;
            known.reached_servers = servers;
            is_new
        };

        if is_new {
            self.0.own_changed.send_replace(());
        }
    }

    /// Whether this other machine last said that it reaches the MCP server.
    pub fn reaches(&self, machine: &MachineId, server: McpServerId) -> bool {
        let known = self.lock();
        let heard = known.others.get(machine);
        heard.is_some_and(|heard| heard.report.reached_servers.contains(&server))
    }

    /// The installed version of an agent of this machine, for people to see on every machine.
    /// `None` if it is not known.
    pub fn tell_harness_version(&self, harness: Harness, version: Option<String>) {
        let harness = HarnessId::new(harness.id());
        let is_new = {
            let mut known = self.lock();
            let earlier = match version.clone() {
                Some(version) => known.harness_versions.insert(harness, version),
                None => known.harness_versions.remove(&harness),
            };
            earlier != version
        };

        if is_new {
            self.0.own_changed.send_replace(());
        }
    }

    async fn change_own(&self, change: impl FnOnce(&mut Known)) {
        let is_new = {
            let mut known = self.lock();
            let before = known.own.clone();
            change(&mut known);
            known.own != before
        };
        if !is_new {
            return;
        }

        self.0.changed.send_replace(());
        self.0.own_changed.send_replace(());
        if let Err(error) = self.save().await {
            eprintln!("The usage of the accounts could not be saved: {error:#}");
        }
    }

    async fn save(&self) -> Result<()> {
        let is_kept = self.0.is_kept.lock().await;
        if !*is_kept {
            return Ok(());
        }

        let own = serde_json::to_vec(&self.lock().own)?;
        let file = self.0.file.clone();
        blocking(move || write_private(&file, &own)).await
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.0.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl From<&HarnessSummary> for FoundLogin {
    fn from(found: &HarnessSummary) -> Self {
        Self {
            is_signed_in: matches!(found.state, HarnessState::Ready),
            models: found.models.iter().map(|it| it.model.clone()).collect(),
            not_checked: None,
        }
    }
}

impl RefusedModel {
    fn counts_at(&self, now: Timestamp) -> bool {
        now.0 < self.at.0.saturating_add(MODEL_REFUSED_FOR_MS)
    }
}

impl RunningAs {
    /// `None` for an agent without an account.
    fn of(started: &AgentStarting) -> Option<Self> {
        Some(Self {
            account: started.account?,
            harness: started.harness.clone(),
            model: started.model.clone(),
        })
    }

    fn is(&self, choice: &RouteChoice) -> bool {
        self.account == choice.account
            && self.harness == choice.harness
            && self.model.as_ref() == Some(&choice.model)
    }
}

impl Report {
    /// How the login of `account` is on this machine. `None` if there can be no
    /// such login.
    fn login_state(
        &self,
        harness: &HarnessId,
        account: AccountId,
        is_only: bool,
        sandboxed: bool,
    ) -> Option<LoginState> {
        let Some(found) = self.harnesses.get(harness) else {
            return Some(LoginState::Unknown);
        };
        if !found.is_installed {
            return Some(LoginState::NotInstalled);
        }

        if sandboxed && self.no_policies.is_some() {
            return None;
        }

        Some(if found.login_of(account, false, sandboxed).is_some() {
            LoginState::SignedIn
        } else if !found.has_looked_for(&account, sandboxed) {
            LoginState::Unknown
        } else if found.login_of(account, is_only, sandboxed).is_some() {
            LoginState::HarnessLogin
        } else if let [Some(login), _] = found.logins_for(account, sandboxed)
            && login.not_checked.is_some()
        {
            LoginState::Unknown
        } else {
            LoginState::SignedOut
        })
    }
}

impl Report {
    /// The login of this machine that `account` uses.
    fn login_for(&self, harness: &HarnessId, account: AccountId, is_only: bool) -> Option<Login> {
        let found = self.harnesses.get(harness)?;
        let login = |account, sandboxed| Login {
            machine: None,
            harness: harness.clone(),
            account,
            sandboxed,
        };
        if found.login_of(account, false, false).is_some() {
            return Some(login(Some(account), false));
        }

        if found.login_of(account, false, true).is_some() {
            return Some(login(Some(account), true));
        }

        let own = found.login_of(account, is_only, false);
        own.map(|_| login(None, false))
    }
}

impl FoundHarness {
    fn has_looked_for(&self, account: &AccountId, has_policy: bool) -> bool {
        let accounts = if has_policy {
            &self.sandboxed_accounts
        } else {
            &self.accounts
        };
        !self.is_installed || accounts.contains_key(account)
    }

    /// The logins that `account` may use, the harness's own one last.
    fn logins_for(&self, account: AccountId, has_policy: bool) -> [Option<FoundLogin>; 2] {
        if has_policy {
            return [self.sandboxed_accounts.get(&account).cloned(), None];
        }

        let own = Some(self.own_login.clone());
        [self.accounts.get(&account).cloned(), own]
    }

    /// The login that `account` uses. The harness's own one counts for an account
    /// only if it is the only one of the harness, because nobody can tell whose
    /// it is, and never for a chat with a policy.
    fn login_of(&self, account: AccountId, is_only: bool, has_policy: bool) -> Option<&FoundLogin> {
        let folder = if has_policy {
            self.sandboxed_accounts.get(&account)
        } else {
            self.accounts.get(&account)
        };
        let own = (is_only && !has_policy).then_some(&self.own_login);
        let mut logins = folder.into_iter().chain(own);
        logins.find(|login| self.is_installed && login.is_signed_in)
    }
}

impl Heard {
    fn is_fresh(&self) -> bool {
        since_boot().saturating_sub(self.at) < FRESH
    }
}

impl Known {
    fn key_works(&self, account: AccountId) -> Option<bool> {
        self.key(account)?.works
    }

    /// What is known about the key that the account has now.
    fn key(&self, account: AccountId) -> Option<&KnownKey> {
        let keys = self.reports().filter_map(|it| it.keys.get(&account));
        keys.max_by_key(|key| key.at)
    }

    /// Each control plane node counts only the requests that went through itself.
    fn spending(&self, account: AccountId) -> Option<Spending> {
        let entered = self.key(account).map(|key| key.at);
        let readings = self.reports().filter_map(|it| it.spending.get(&account));
        let readings: Vec<_> = readings
            .filter(|reading| {
                let is_of_this_key = entered.is_none_or(|at| reading.at >= at);
                match reading.spending {
                    Some(Spending::OfLimit { .. }) => is_of_this_key,
                    Some(Spending::ThroughRuntime { .. }) => true,
                    None => false,
                }
            })
            .collect();
        let newest = readings.iter().max_by_key(|reading| reading.at)?;
        let Some(Spending::ThroughRuntime { since: month, .. }) = newest.spending else {
            return newest.spending.clone();
        };
        let used = readings.iter().filter_map(|it| match it.spending {
            Some(Spending::ThroughRuntime { used, since }) if since == month => Some(used),
            _ => None,
        });
        Some(Spending::ThroughRuntime {
            used: used.fold(0, u64::saturating_add),
            since: month,
        })
    }

    /// Each control plane node counts only the requests that went through itself.
    fn through_runtime(&self, account: AccountId, now: Timestamp) -> Option<MonthSpending> {
        let readings = self.reports().filter_map(|it| it.spending.get(&account));
        let counted: Vec<_> = readings.filter_map(KnownSpending::counted).collect();
        if counted.is_empty() {
            return None;
        }

        let (since, resets_at) = month_of(now);
        let of_month = counted.iter().filter(|it| it.since == since);
        Some(MonthSpending {
            used: of_month.fold(0, |sum, it| sum.saturating_add(it.used)),
            since,
            resets_at,
        })
    }

    /// Each account that reached its spending limit, as used up until the month ends.
    fn reached_limits(
        &self,
        settings: &[(SettingId, RawJson)],
        now: Timestamp,
    ) -> Vec<UsageRefusal> {
        let accounts = accounts_in(settings).into_iter();
        let reached = accounts.filter_map(|(account, settings)| {
            let limit = settings.monthly_limit?;
            let month = self.through_runtime(account, now)?;
            (month.used >= limit).then_some(UsageRefusal {
                account,
                model: None,
                at: now,
                reason: RefusalReason::UsedUp,
                until: Some(month.resets_at),
            })
        });
        reached.collect()
    }

    /// Without the spending limit of `spared`, so that a turn that runs on it may end.
    fn usage_within_limits(
        &self,
        settings: &[(SettingId, RawJson)],
        spared: Option<AccountId>,
    ) -> Usage {
        let mut usage = self.usage.clone();
        let reached = self.reached_limits(settings, now()).into_iter();
        for refusal in reached.filter(|it| Some(it.account) != spared) {
            usage.record_refusal(refusal);
        }

        usage
    }

    /// As the newest reading of the key that the account has now says.
    fn credits_left(&self, account: AccountId) -> Option<u64> {
        let entered = self.key(account).map(|key| key.at);
        let readings = self.reports().filter_map(|it| it.spending.get(&account));
        let of_this_key = readings.filter(|it| entered.is_none_or(|at| it.at >= at));
        of_this_key.max_by_key(|it| it.at)?.credits_left
    }

    fn reports(&self) -> impl Iterator<Item = &Report> {
        let others = self.others.values().map(|heard| &heard.report);
        others.chain([&self.own])
    }

    fn about(&self, version: &str, links: Vec<MachineLink>) -> About {
        About {
            version: Some(version.to_owned()),
            joined_at: self.joined_at,
            chats: self.agents.values().map(|it| it.chat.clone()).collect(),
            links,
            sandbox_gaps: self.sandbox_gaps.clone(),
            harness_versions: self.harness_versions.clone(),
            updates: self.updates.clone(),
            knows_repositories: true,
        }
    }

    /// Those of `left_out` that were not logged for this machine yet.
    fn not_logged(
        &mut self,
        machine: &MachineId,
        left_out: BTreeSet<&'static str>,
    ) -> Vec<&'static str> {
        let logged = self.left_out.entry(machine.clone()).or_default();
        let new = left_out.into_iter().filter(|name| logged.insert(*name));
        new.collect()
    }

    /// Counts each reading and refusal once, however often it is told.
    fn count_news(&mut self, before: &Report, after: &Report) {
        for reading in after.readings.values() {
            if before.readings.get(&reading.account) != Some(reading) {
                self.usage.record_reading(reading.clone());
            }
        }

        for refusal in &after.refusals {
            if !before.refusals.contains(refusal) {
                self.usage.record_refusal(refusal.clone());
            }
        }
    }
}

/// What the router has to know about a chat.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub route: Option<RouteId>,
    /// The agent that a person chose for it.
    pub agent: Option<AgentChoice>,
    /// The machine that a person chose for it.
    pub only: Option<MachineId>,
    pub has_policy: bool,
    /// How its newest agent was started.
    pub started: Option<AgentStarting>,
    /// The chat's agent runs on this machine now.
    pub is_running_here: bool,
    /// A person chose the route after that.
    pub is_route_new: bool,
    /// Other machines that it cannot move to at the moment.
    pub not_to: BTreeSet<MachineId>,
    pub last_active: Timestamp,
}

/// Where a chat's next turn runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Here, with the login that the harness has. The chat names an agent and has no route.
    OwnLogin,
    /// On the machine that a person chose, for a chat without a route.
    ChosenMachine(MachineId),
    Here {
        choice: RouteChoice,
        /// Why it differs from the last turn's.
        moved: Option<MoveReason>,
    },
    Elsewhere {
        to: Placement,
        reason: MoveReason,
    },
    Nowhere {
        until: Option<Timestamp>,
        detail: String,
    },
    /// This machine is still finding out about an agent or login that the route prefers.
    NotKnown,
}

/// What the router is asked about one chat, as this machine sees the network.
struct Question {
    me: MachineId,
    network: runtime_router::Network,
    usage: Usage,
    handover: Handover,
    steps: Vec<RouteStep>,
    /// The machines the chat may use when it is out of usage.
    machines: Vec<MachineId>,
    cannot_enforce: BTreeMap<(MachineId, HarnessId), String>,
    /// The choices of the route whose agent or login this machine has not looked at.
    not_known: Vec<RouteChoice>,
    /// The choice that the newest agent was started with.
    ran_as: Option<RouteChoice>,
    /// Why the chat would leave that choice.
    leaves_for: MoveReason,
    current: Current,
}

impl Network {
    pub fn next_turn(&self, wanted: &Wanted) -> Result<Next, CommandError> {
        let is_unticked = self.is_unticked(wanted.group);
        if is_unticked {
            self.may_go_on(wanted.group)?;
        }

        let Some(question) = self.question(wanted, false)? else {
            let allowed = match &wanted.only {
                None if is_unticked => Some(self.machine_for_own_login(wanted)?),
                only => only.clone(),
            };
            let elsewhere = allowed.filter(|only| Some(only) != self.machine().as_ref());
            let Some(only) = elsewhere else {
                return Ok(Next::OwnLogin);
            };
            if self.is_online(&only) && !wanted.not_to.contains(&only) {
                return Ok(Next::ChosenMachine(only));
            }

            let mut machines = self.machines().into_iter();
            let known = machines.find(|machine| machine.machine == only);
            let name = known.map_or_else(|| only.to_string(), |machine| machine.name);
            return Ok(Next::Nowhere {
                until: None,
                detail: format!(
                    "This chat runs only on {name}, which cannot take it now. It goes on once {name} is online"
                ),
            });
        };
        let request = question.request(&question.machines);
        let chosen = question.router().choose(&request, Some(&question.current));
        if question.waits_for_check(chosen.as_ref().ok()) {
            return Ok(Next::NotKnown);
        }

        let Placement { machine, choice } = match chosen {
            Ok(placement) => placement,
            Err(wait) => {
                return Ok(Next::Nowhere {
                    until: wait.until,
                    detail: self.describe(&wait, wanted.has_policy),
                });
            }
        };
        let reason = question.leaves_for;
        if machine != question.me {
            let to = Placement { machine, choice };
            return Ok(Next::Elsewhere { to, reason });
        }

        let had_account = wanted
            .started
            .as_ref()
            .is_some_and(|it| it.account.is_some());
        let is_another = had_account && question.ran_as.as_ref() != Some(&choice);
        Ok(Next::Here {
            choice,
            moved: is_another.then_some(reason),
        })
    }

    /// Where a chat without a route goes when its group stopped allowing this machine: to one
    /// that is online and has the chat's agent, if there is one.
    fn machine_for_own_login(&self, wanted: &Wanted) -> Result<MachineId, CommandError> {
        let hosts = self.rules()?.hosts(wanted.group, None, Move::ByPerson);
        let hosts = hosts.map_err(not_allowed)?;
        let chosen = wanted.agent.as_ref().map(|agent| &agent.harness);
        let harness = chosen.or(wanted.started.as_ref().map(|it| &it.harness));
        let known = self.routing().lock();
        let has_agent = |machine: &MachineId| {
            let report = known.others.get(machine).map(|heard| &heard.report);
            harness.is_none_or(|it| report.is_some_and(|report| report.harnesses.contains_key(it)))
        };
        let best = hosts.into_iter().max_by_key(|machine| {
            let can_go = self.is_online(machine) && !wanted.not_to.contains(machine);
            (can_go, has_agent(machine))
        });
        best.ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                "No other machine may run the chats of this group",
            )
        })
    }

    /// Where a chat with a turn in progress goes on with another account or model once
    /// its current step is done. `None` if it carries on, as it does after its route was
    /// changed.
    pub fn after_this_step(&self, wanted: &Wanted) -> Option<Placement> {
        let question = self.question(wanted, true).ok()??;
        if wanted.is_route_new || question.ran_as.is_none() {
            return None;
        }

        let request = question.request(&question.machines);
        let verdict = question.router().review(&request, &question.current);
        match verdict {
            Verdict::HandOver {
                to,
                when: When::AfterThisStep,
            } => Some(to),
            _ => None,
        }
    }

    /// Who sums a chat up for an agent that cannot resume its session.
    pub fn summary_by(&self) -> SummaryBy {
        handover_in(&self.settings().unwrap_or_default()).summary_by
    }

    /// The best other machine for a chat that a person wants moved.
    pub fn another_machine(&self, wanted: &Wanted) -> Result<MachineId, CommandError> {
        let question = self.question(wanted, false)?.ok_or_else(|| {
            refusal(
                ErrorReason::InvalidRequest,
                "This chat has no route to choose a machine from. Name the machine",
            )
        })?;
        let rules = self.rules()?;
        let machines = rules.hosts(wanted.group, wanted.only.as_ref(), Move::ByPerson);
        let mut machines = machines.map_err(not_allowed)?;
        machines.retain(|machine| *machine != question.me);
        let chosen = question.router().choose(&question.request(&machines), None);
        match chosen {
            Ok(placement) => Ok(placement.machine),
            Err(_) if machines.is_empty() => Err(refusal(
                ErrorReason::Unavailable,
                "No other machine may run the chats of this group",
            )),
            Err(wait) => Err(refusal(
                ErrorReason::Unavailable,
                self.describe(&wait, wanted.has_policy),
            )),
        }
    }

    /// The choice that an agent was started with, if its route still has it.
    pub fn choice_of(&self, wanted: &Wanted) -> Option<RouteChoice> {
        self.question(wanted, false).ok()??.ran_as
    }

    /// The accounts of the network, with what each machine reported about them.
    pub fn accounts(&self) -> Result<Vec<AccountStatus>, CommandError> {
        let settings = self.settings()?;
        let accounts = accounts_in(&settings);
        let alone: BTreeSet<_> = accounts
            .keys()
            .filter(|id| may_use_own_login(&accounts, **id))
            .copied()
            .collect();
        let me = self.machine();
        let known = self.routing().lock();
        let machines = settings.iter().filter_map(|(id, value)| {
            let SettingId::Machine(id) = id else {
                return None;
            };
            let role = value.read::<Machine>().ok()?.role;
            matches!(role, Role::ControlPlane | Role::Worker).then_some(id)
        });
        let reports: Vec<_> = machines
            .map(|machine| {
                let heard = known.others.get(machine).map(|heard| &heard.report);
                let is_me = Some(machine) == me.as_ref();
                (machine, if is_me { Some(&known.own) } else { heard })
            })
            .collect();
        let statuses = accounts.into_iter().map(|(id, account)| {
            let mut logins = Vec::new();
            if let AccountKind::Subscription { harness } = &account.kind {
                let is_only = alone.contains(&id);
                for (machine, report) in &reports {
                    let states = [false, true].map(|sandboxed| {
                        let state = match report {
                            Some(report) => report.login_state(harness, id, is_only, sandboxed)?,
                            None => LoginState::Unknown,
                        };
                        Some(LoginStatus {
                            machine: (*machine).clone(),
                            sandboxed,
                            state,
                        })
                    });
                    logins.extend(states.into_iter().flatten());
                }
            }

            let readings = reports
                .iter()
                .filter_map(|(_, report)| report.as_ref()?.readings.get(&id));
            let newest = readings.max_by_key(|reading| reading.at);
            AccountStatus {
                account: id,
                logins,
                key_works: known.key_works(id),
                usage: newest.map_or_else(Vec::new, |newest| newest.windows.clone()),
                usage_read_at: newest.map(|newest| newest.at),
                spending: known.spending(id),
                through_runtime: known.through_runtime(id, now()),
                credits_left: known.credits_left(id),
            }
        });
        Ok(statuses.collect())
    }

    /// How each choice of each route is doing on any machine, for the chats that may use
    /// the route. If chats with and without a policy may, the less usable state counts.
    pub fn routes(&self) -> Result<Vec<RouteStatus>, CommandError> {
        let settings = self.settings()?;
        let me = self.machine().ok_or_else(out_of_contact)?;
        let machines: Vec<_> = self.machines().into_iter().map(|it| it.machine).collect();
        let known = self.routing().lock();
        let networks = [false, true].map(|has_policy| {
            known.network(&me, &settings, None, has_policy, |it| self.is_online(it))
        });
        let cannot_enforce =
            [false, true].map(|has_policy| known.cannot_enforce(&me, &settings, has_policy, None));
        let usage = known.usage_within_limits(&settings, None);
        let state_for = |choice: &RouteChoice, has_policy: bool| {
            let mut machines = machines.clone();
            machines.retain(|machine| {
                let place = (machine.clone(), choice.harness.clone());
                !cannot_enforce[usize::from(has_policy)].contains_key(&place)
            });
            let router = Router {
                network: &networks[usize::from(has_policy)],
                usage: &usage,
                handover: handover_in(&settings),
            };
            router.state_of(choice, &machines, now())
        };
        let others = known.others.iter();
        let others = others.filter(|(id, heard)| heard.is_fresh() && self.is_online(id));
        let running = others.flat_map(|(_, heard)| &heard.report.running);
        let own = known.agents.values().filter_map(|it| it.turn.as_ref());
        let running: Vec<_> = running.chain(own).collect();
        let state_of = |choice: &RouteChoice, chats: &BTreeSet<bool>| {
            if running.iter().any(|it| it.is(choice)) {
                return (ChoiceState::InUse, None);
            }

            let states = chats.iter().map(|it| (state_for(choice, *it), *it));
            let states: Vec<_> = states.collect();
            let rank = |state: ChoiceState| MOST_USABLE_FIRST.iter().position(|it| *it == state);
            let worst = states.iter().max_by_key(|(state, _)| rank(*state));
            let Some((state, sandboxed)) = worst.copied() else {
                return (ChoiceState::NoMachine, None);
            };
            let is_for_all = states.iter().all(|(other, _)| *other == state);
            (state, (!is_for_all).then_some(sandboxed))
        };
        let accounts = accounts_in(&settings);
        let lists: BTreeMap<_, _> = model_lists(&settings).collect();
        let is_unconfirmed = |choice: &RouteChoice| {
            let account = accounts.get(&choice.account);
            let listed = lists.get(&choice.account).map(|list| {
                let mut confirmed = list.models.iter().filter(|it| !it.is_unconfirmed);
                confirmed.any(|it| it.model == choice.model)
            });
            listed == Some(false)
                && account.is_some_and(|account| may_have_more_models(&account.kind, &settings))
        };
        let statuses = settings.iter().filter_map(|(id, value)| {
            let SettingId::Route(route) = id else {
                return None;
            };
            let chats = chats_on(*route, &settings);
            let steps = value.read::<Route>().ok()?.steps;
            let choices = steps.into_iter().flat_map(|step| step.choices);
            let choices = choices.map(|choice| {
                let (state, sandboxed) = state_of(&choice, &chats);
                let state = match state {
                    ChoiceState::Available if is_unconfirmed(&choice) => ChoiceState::NotConfirmed,
                    state => state,
                };
                ChoiceStatus {
                    choice,
                    state,
                    sandboxed,
                }
            });
            Some(RouteStatus {
                route: *route,
                choices: choices.collect(),
            })
        });
        Ok(statuses.collect())
    }

    /// The agents that a route or an account names.
    pub fn harnesses_in_use(&self) -> Vec<Harness> {
        let settings = self.settings().unwrap_or_default();
        let routes = settings.iter().filter_map(|(id, value)| match id {
            SettingId::Route(_) => value.read::<Route>().ok(),
            _ => None,
        });
        let choices = routes
            .flat_map(|route| route.steps)
            .flat_map(|step| step.choices);
        let subscriptions = subscriptions(&accounts_in(&settings)).into_keys();
        let in_routes = choices.map(|choice| choice.harness);
        let harnesses: BTreeSet<HarnessId> = in_routes.chain(subscriptions).collect();
        harnesses.iter().filter_map(Harness::from_id).collect()
    }

    /// OpenCode's free models are known before a person adds their account.
    pub fn account_kind(&self, account: AccountId) -> Result<AccountKind, CommandError> {
        let saved = accounts_in(&self.settings()?).remove(&account);
        let is_free = account == AccountId::OPENCODE_FREE;
        let free = is_free.then(|| Account::opencode_free().kind);
        saved.map(|saved| saved.kind).or(free).ok_or_else(|| {
            refusal(
                ErrorReason::InvalidRequest,
                "This account does not exist any more",
            )
        })
    }

    /// Whether the account can have models that its list lacks.
    pub fn may_have_more_models(&self, account: AccountId) -> Result<bool, CommandError> {
        let kind = self.account_kind(account)?;
        Ok(may_have_more_models(&kind, &self.settings()?))
    }

    /// Whether the provider refused the API key that the account has now.
    pub fn is_key_refused(&self, account: AccountId) -> bool {
        self.routing().lock().key_works(account) == Some(false)
    }

    /// Whether the account may use free models only.
    pub fn is_free(&self, account: AccountId) -> bool {
        account == AccountId::OPENCODE_FREE
            || matches!(self.account_kind(account), Ok(AccountKind::Free { .. }))
    }

    /// The models that the account offered when they were last read.
    pub fn model_list(&self, account: AccountId) -> Option<ModelList> {
        let settings = self.settings().ok()?;
        let mut lists = model_lists(&settings);
        lists.find_map(|(id, list)| (id == account).then_some(list))
    }

    /// A login on this machine that uses the account.
    pub fn login_here(&self, account: AccountId) -> Option<Login> {
        let accounts = accounts_in(&self.settings().ok()?);
        let harness = accounts.get(&account)?.kind.harness()?;
        let is_only = may_use_own_login(&accounts, account);
        let known = self.routing().lock();
        known.own.login_for(harness, account, is_only)
    }

    /// The other machines that are online and signed in to the account.
    pub fn signed_in_elsewhere(&self, account: AccountId) -> Vec<MachineId> {
        let accounts = accounts_in(&self.settings().unwrap_or_default());
        let kind = accounts.get(&account).map(|account| &account.kind);
        let Some(harness) = kind.and_then(AccountKind::harness) else {
            return Vec::new();
        };
        let is_only = may_use_own_login(&accounts, account);
        let known = self.routing().lock();
        let others = known.others.iter().filter(|(machine, heard)| {
            let login = heard.report.login_for(harness, account, is_only);
            login.is_some() && self.is_online(machine)
        });
        others.map(|(machine, _)| machine.clone()).collect()
    }

    /// The API formats of an account that has a key. `None` for a subscription.
    pub fn api_formats(&self, account: AccountId) -> Option<BTreeSet<ApiFormat>> {
        let settings = self.settings().unwrap_or_default();
        match accounts_in(&settings).remove(&account)?.kind {
            AccountKind::ApiKey { formats, .. } => Some(formats),
            AccountKind::Subscription { .. } | AccountKind::Free { .. } => None,
        }
    }

    /// The accounts of each harness that have a login folder.
    pub fn subscriptions(&self) -> BTreeMap<HarnessId, Vec<AccountId>> {
        let settings = self.settings().unwrap_or_default();
        subscriptions(&accounts_in(&settings))
    }

    /// Whether a route or an account names this agent, or a login of it, that this
    /// machine has not looked for.
    pub fn is_new(&self, harness: Harness) -> bool {
        if !self.harnesses_in_use().contains(&harness) {
            return false;
        }

        let id = HarnessId::new(harness.id());
        let subscriptions = self.subscriptions();
        let known = self.routing().lock();
        let Some(found) = known.own.harnesses.get(&id) else {
            return true;
        };
        let mut accounts = subscriptions.get(&id).into_iter().flatten();
        let can_enforce = known.own.no_policies.is_none();
        accounts.any(|account| {
            let has_looked = |has_policy| found.has_looked_for(account, has_policy);
            !has_looked(false) || (can_enforce && !has_looked(true))
        })
    }

    /// Whether something new may start for the chat with the route it has.
    pub fn may_use_route(&self, wanted: &Wanted) -> bool {
        self.steps(wanted).is_ok()
    }

    /// `None` for a chat that names an agent and has no route, which uses the login a harness
    /// has. A chat that ran on an account only becomes one if a person chooses that.
    fn steps(&self, wanted: &Wanted) -> Result<Option<Vec<RouteStep>>, CommandError> {
        let settings = self.settings().unwrap_or_default();
        let exists = |route| {
            settings
                .iter()
                .any(|(id, _)| *id == SettingId::Route(route))
        };
        let ran_on_account = wanted
            .started
            .as_ref()
            .is_some_and(|started| started.account.is_some());
        let steps = match self.rules() {
            Ok(rules) => rules.route_steps(wanted.group, wanted.route, wanted.agent.as_ref()),
            Err(_) => Ok(None),
        };
        let detail = match steps {
            Ok(None) if ran_on_account && !wanted.is_route_new => LOST_ROUTE,
            Ok(None) if wanted.agent.is_none() => NO_ROUTES,
            Err(Refusal::RouteNotAllowed(route)) if exists(route) => LOST_ROUTE,
            Err(Refusal::RouteNotAllowed(_) | Refusal::Missing(Setting::Route(_))) => DELETED_ROUTE,
            steps => return steps.map_err(not_allowed),
        };
        Err(refusal(ErrorReason::NotAllowed, detail))
    }

    /// `None` for a chat that uses the login a harness has.
    fn question(&self, wanted: &Wanted, has_turn: bool) -> Result<Option<Question>, CommandError> {
        let steps = self.steps(wanted)?;
        let (Some(steps), Some(me)) = (steps, self.machine()) else {
            return Ok(None);
        };
        let rules = self.rules()?;
        let choices = || steps.iter().flat_map(|step| &step.choices);
        let Some(first) = choices().next().cloned() else {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The chat's route is empty. Add an agent to it",
            ));
        };
        let ran_as = wanted
            .started
            .as_ref()
            .and_then(|started| choices().find(|choice| is_started_as(started, choice)))
            .cloned();
        let last_active = match ran_as {
            Some(_) if !wanted.is_route_new => wanted.last_active,
            _ => Timestamp(0),
        };
        let current = Current {
            placement: Placement {
                machine: me.clone(),
                choice: ran_as.clone().unwrap_or(first),
            },
            last_active,
            waiting_for_answer: false,
        };
        let reason = Move::OutOfUsage {
            machine: &me,
            keep_working_offline: false,
        };
        let machines = rules.hosts(wanted.group, wanted.only.as_ref(), reason);
        let mut machines = machines.map_err(not_allowed)?;
        machines.retain(|machine| !wanted.not_to.contains(machine));
        let settings = self.settings()?;
        let accounts = accounts_in(&settings);
        let known = self.routing().lock();
        let is_known = |choice: &&RouteChoice| {
            if wanted.has_policy && !known.has_looked_at_sandbox {
                return false;
            }

            let Some(found) = known.own.harnesses.get(&choice.harness) else {
                return Harness::from_id(&choice.harness).is_none();
            };
            let kind = accounts.get(&choice.account).map(|account| &account.kind);
            let has_login = kind.and_then(AccountKind::harness) == Some(&choice.harness);
            let is_unusable = wanted.has_policy && known.own.no_policies.is_some();
            !has_login || is_unusable || found.has_looked_for(&choice.account, wanted.has_policy)
        };
        let not_known = choices().filter(|choice| !is_known(choice)).cloned();
        let not_known = not_known.collect();
        let network = known.network(
            &me,
            &settings,
            Some(wanted.chat),
            wanted.has_policy,
            |machine| self.is_online(machine),
        );
        let was_refused = ran_as.as_ref().is_some_and(|ran_as| {
            let here = network.machines.get(&me);
            let harness = here.and_then(|here| here.harnesses.get(&ran_as.harness));
            let refused = (ran_as.account, ran_as.model.clone());
            harness.is_some_and(|harness| harness.refused_models.contains(&refused))
        });
        let leaves_for = match ran_as {
            Some(_) if wanted.is_route_new || self.is_unticked(wanted.group) => {
                MoveReason::Requested
            }
            Some(_) if was_refused => MoveReason::ModelNotOffered,
            Some(_) => MoveReason::UsageLimit,
            None => MoveReason::Requested,
        };
        let running = wanted.started.as_ref().filter(|_| wanted.is_running_here);
        let running = running.map(|started| &started.harness);
        let cannot_enforce = known.cannot_enforce(&me, &settings, wanted.has_policy, running);
        let spared = ran_as.as_ref().filter(|_| has_turn);
        let spared = spared.map(|choice| choice.account);
        Ok(Some(Question {
            cannot_enforce,
            me,
            machines,
            not_known,
            network,
            usage: known.usage_within_limits(&settings, spared),
            handover: handover_in(&settings),
            steps,
            ran_as,
            leaves_for,
            current,
        }))
    }

    /// Why nothing fits, for a person to read.
    fn describe(&self, wait: &Wait, has_policy: bool) -> String {
        let names: BTreeMap<_, _> = self
            .machines()
            .into_iter()
            .map(|machine| (machine.machine, machine.name))
            .collect();
        let settings = self.settings().unwrap_or_default();
        let accounts = accounts_in(&settings);
        let me = self.machine();
        let known = self.routing().lock();
        let not_checked = |machine: &MachineId, choice: &RouteChoice| {
            let report = match known.others.get(machine) {
                Some(heard) => &heard.report,
                None if me.as_ref() == Some(machine) => &known.own,
                None => return None,
            };
            let found = report.harnesses.get(&choice.harness)?;
            let [login, _] = found.logins_for(choice.account, has_policy);
            login?.not_checked
        };
        let mut reasons = Vec::new();
        for (Placement { machine, choice }, obstacle) in &wait.obstacles {
            let account = accounts.get(&choice.account);
            let has_key = account.is_some_and(|it| matches!(it.kind, AccountKind::ApiKey { .. }));
            let account = account.map_or("A deleted account", |account| account.name.as_str());
            let place = names.get(machine).map(String::as_str);
            let place = match obstacle {
                Obstacle::RateLimited { .. }
                | Obstacle::UsedUp { .. }
                | Obstacle::AccountMissing
                | Obstacle::KeyRefused
                | Obstacle::AccountNotAccepted => None,
                Obstacle::ModelNotOffered if has_key => None,
                _ => place,
            };
            let place = place.map_or_else(String::new, |place| format!(" on {place}"));
            let not_checked = not_checked(machine, choice);
            let not_checked = not_checked.filter(|_| *obstacle == Obstacle::SignedOut);
            let obstacle = not_checked.map_or_else(
                || obstacle.to_string(),
                |why| format!("The login could not be checked. {why}"),
            );
            let reason = format!("{account}, {}{place}: {obstacle}.", choice.model);
            if !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }

        format!(
            "Nothing this chat may use is free at the moment. {}",
            reasons.join(" ")
        )
    }
}

impl Question {
    /// Whether something that this machine has not looked at yet could be better than what
    /// the router chose.
    fn waits_for_check(&self, chosen: Option<&Placement>) -> bool {
        let Some(chosen) = chosen else {
            return !self.not_known.is_empty();
        };
        let step_of = |choice: &RouteChoice| {
            let mut steps = self.steps.iter();
            steps.position(|step| step.choices.contains(choice))
        };
        let of_chosen = step_of(&chosen.choice);
        let is_here = chosen.machine == self.me;
        self.not_known.iter().any(|choice| {
            let step = step_of(choice);
            let is_as_good = step == of_chosen && !is_here;
            step < of_chosen || is_as_good || self.ran_as.as_ref() == Some(choice)
        })
    }

    fn router(&self) -> Router<'_> {
        Router {
            network: &self.network,
            usage: &self.usage,
            handover: self.handover,
        }
    }

    fn request<'a>(&'a self, machines: &'a [MachineId]) -> Request<'a> {
        Request {
            steps: &self.steps,
            machines,
            cannot_enforce: &self.cannot_enforce,
            now: now(),
        }
    }
}

impl Known {
    /// Why a chat cannot run in some places: a policy that cannot be enforced there, or
    /// settings that keep the agent from starting. Those of this machine do not count
    /// for `running`, the agent that already runs here.
    fn cannot_enforce(
        &self,
        me: &MachineId,
        settings: &[(SettingId, RawJson)],
        has_policy: bool,
        running: Option<&HarnessId>,
    ) -> BTreeMap<(MachineId, HarnessId), String> {
        let others = self.others.iter().map(|(id, heard)| (id, &heard.report));
        let reports = others.chain([(me, &self.own)]);
        let mut obstacles = BTreeMap::new();
        for (machine, report) in reports {
            let no_policies = report.no_policies.as_ref().filter(|_| has_policy);
            for (harness, found) in &report.harnesses {
                let start = if machine != me {
                    found.cannot_start.clone()
                } else if running == Some(harness) {
                    None
                } else {
                    let harness = Harness::from_id(harness);
                    harness.and_then(|harness| cannot_start(settings, harness))
                };
                let reasons: Vec<_> = no_policies.cloned().into_iter().chain(start).collect();
                if !reasons.is_empty() {
                    obstacles.insert((machine.clone(), harness.clone()), reasons.join(". "));
                }
            }
        }

        obstacles
    }

    /// The network as the router needs it to place `chat`. A chat with a policy has other
    /// logins than one without.
    fn network(
        &self,
        me: &MachineId,
        settings: &[(SettingId, RawJson)],
        chat: Option<ChatId>,
        has_policy: bool,
        is_connected: impl Fn(&MachineId) -> bool,
    ) -> runtime_router::Network {
        let accounts = accounts_in(settings);
        let others = self.others.iter().map(|(machine, heard)| {
            let is_online = heard.is_fresh() && is_connected(machine);
            (machine, &heard.report, is_online)
        });
        let reports: Vec<_> = others.chain([(me, &self.own, true)]).collect();
        let own_chats = self
            .agents
            .iter()
            .filter(|(running, _)| Some(**running) != chat)
            .filter_map(|(_, agent)| Some((me, agent.turn.as_ref()?.account)));
        let running = reports.iter().flat_map(|(machine, report, is_online)| {
            let running = report.running.iter().filter(|_| *is_online);
            running.map(|running| (*machine, running.account))
        });
        let running = running
            .chain(own_chats)
            .map(|(machine, account)| RunningChat {
                machine: machine.clone(),
                account,
            });
        let subscriptions = subscriptions(&accounts);
        let now = now();
        let machines = reports.iter().map(|(machine, report, online)| {
            let harnesses = report.harnesses.iter().filter(|(_, it)| it.is_installed);
            let harnesses = harnesses.map(|(harness, found)| {
                let of_harness = subscriptions.get(harness).map_or(&[][..], Vec::as_slice);
                let logins = of_harness.iter().filter_map(|account| {
                    let is_only = may_use_own_login(&accounts, *account);
                    let login = found.login_of(*account, is_only, has_policy)?;
                    Some((*account, login))
                });
                let logins: Vec<_> = logins.collect();
                let with_list = logins.iter().filter(|(account, it)| {
                    let may_have_more = accounts
                        .get(account)
                        .is_some_and(|account| may_have_more_models(&account.kind, settings));
                    !it.models.is_empty() && !may_have_more
                });
                let refused = report.refused_models.iter().filter(|refused| {
                    let is_of_login =
                        refused.harness == *harness && refused.sandboxed == has_policy;
                    is_of_login && refused.counts_at(now)
                });
                let state = runtime_router::HarnessState {
                    formats: api_formats(harness),
                    signed_in: logins.iter().map(|(account, _)| *account).collect(),
                    models: with_list
                        .map(|(account, login)| (*account, login.models.clone()))
                        .collect(),
                    refused_models: refused
                        .map(|refused| (refused.account, refused.model.clone()))
                        .collect(),
                };
                (harness.clone(), state)
            });
            let state = MachineState {
                online: *online,
                harnesses: harnesses.collect(),
            };
            ((*machine).clone(), state)
        });
        let with_key = model_lists(settings).filter_map(|(account, list)| {
            let is_used_with_key =
                matches!(accounts.get(&account)?.kind, AccountKind::ApiKey { .. });
            let models = list.models.into_iter().map(|offered| offered.model);
            is_used_with_key.then(|| (account, models.collect()))
        });
        let refused_keys = accounts.keys().copied();
        let refused_keys = refused_keys.filter(|it| self.key_works(*it) == Some(false));
        runtime_router::Network {
            refused_keys: refused_keys.collect(),
            running: running.collect(),
            machines: machines.collect(),
            models: with_key.collect(),
            accounts,
        }
    }
}

/// The default if the field is missing or cannot be read.
fn value_of<T: DeserializeOwned + Default>(
    fields: &mut Map<String, Value>,
    name: &'static str,
    left_out: &mut BTreeSet<&'static str>,
) -> T {
    let Some(value) = fields.remove(name) else {
        return T::default();
    };
    serde_json::from_value(value).unwrap_or_else(|_| {
        left_out.insert(name);
        T::default()
    })
}

fn list_of<T: DeserializeOwned>(
    fields: &mut Map<String, Value>,
    name: &'static str,
    left_out: &mut BTreeSet<&'static str>,
) -> Vec<T> {
    let entries: Vec<Value> = value_of(fields, name, left_out);
    let read = entries.into_iter().filter_map(|entry| {
        let entry = serde_json::from_value(entry).ok();
        if entry.is_none() {
            left_out.insert(name);
        }

        entry
    });
    read.collect()
}

fn map_of<K: DeserializeOwned + Ord, V: DeserializeOwned>(
    fields: &mut Map<String, Value>,
    name: &'static str,
    left_out: &mut BTreeSet<&'static str>,
) -> BTreeMap<K, V> {
    let entries: Map<String, Value> = value_of(fields, name, left_out);
    let read = entries.into_iter().flat_map(|entry| {
        let alone = Value::Object(Map::from_iter([entry]));
        serde_json::from_value::<BTreeMap<K, V>>(alone).unwrap_or_else(|_| {
            left_out.insert(name);
            BTreeMap::new()
        })
    });
    read.collect()
}

/// Whether the chats that may use the route have a policy. Both for a route that no
/// group has yet.
fn chats_on(route: RouteId, settings: &[(SettingId, RawJson)]) -> BTreeSet<bool> {
    let groups = settings.iter().filter_map(|(id, value)| match id {
        SettingId::Group(_) => value.read::<Group>().ok(),
        _ => None,
    });
    let groups = groups.filter(|group| group.routes.contains(&route));
    let chats: BTreeSet<bool> = groups
        .flat_map(|group| {
            let with_folder = group.folder_policy != GroupPolicy::None;
            [with_folder, group.throwaway_policy != GroupPolicy::None]
        })
        .collect();
    if chats.is_empty() {
        return BTreeSet::from([false, true]);
    }

    chats
}

fn api_formats(harness: &HarnessId) -> BTreeSet<ApiFormat> {
    let harness = Harness::from_id(harness);
    let formats = harness.map_or(&[][..], Harness::api_formats);
    formats.iter().copied().collect()
}

fn model_lists(settings: &[(SettingId, RawJson)]) -> impl Iterator<Item = (AccountId, ModelList)> {
    settings.iter().filter_map(|(id, value)| match id {
        SettingId::Models(account) => Some((*account, value.read().ok()?)),
        _ => None,
    })
}

fn accounts_in(settings: &[(SettingId, RawJson)]) -> BTreeMap<AccountId, Account> {
    let accounts = settings.iter().filter_map(|(id, value)| match id {
        SettingId::Account(id) => Some((*id, value.read::<Account>().ok()?)),
        _ => None,
    });
    accounts.collect()
}

fn handover_in(settings: &[(SettingId, RawJson)]) -> Handover {
    let handover = settings.iter().find_map(|(id, value)| match id {
        SettingId::Named(name) if name == "handover" => value.read().ok(),
        _ => None,
    });
    handover.unwrap_or_default()
}

fn subscriptions(accounts: &BTreeMap<AccountId, Account>) -> BTreeMap<HarnessId, Vec<AccountId>> {
    let mut subscriptions: BTreeMap<HarnessId, Vec<AccountId>> = BTreeMap::new();
    for (id, account) in accounts {
        if let Some(harness) = account.kind.harness() {
            subscriptions.entry(harness.clone()).or_default().push(*id);
        }
    }

    subscriptions
}

/// Whether the harness's own login may stand in for the account: only if nobody can
/// mean another one, and never for free models, because that login may cost something.
fn may_use_own_login(accounts: &BTreeMap<AccountId, Account>, account: AccountId) -> bool {
    let kind = accounts.get(&account).map(|account| &account.kind);
    let Some(kind @ AccountKind::Subscription { .. }) = kind else {
        return false;
    };
    let alike = accounts.values().filter(|it| it.kind == *kind);
    alike.count() == 1
}

/// Whether a model can be missing from the account's list and still work: Claude Code
/// leaves some out while it sends no usage data.
fn may_have_more_models(kind: &AccountKind, settings: &[(SettingId, RawJson)]) -> bool {
    let claude = HarnessId::new(Harness::ClaudeCode.id());
    let is_claude = matches!(kind, AccountKind::Subscription { harness } if *harness == claude);
    if !is_claude {
        return false;
    }

    let usable = usable_settings(settings, Harness::ClaudeCode);
    let own = usable.settings.main.send_usage_data;
    own.or(usable.shared.send_usage_data) != Some(true)
}

pub fn is_started_as(started: &AgentStarting, choice: &RouteChoice) -> bool {
    RunningAs::of(started).is_some_and(|started| started.is(choice))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use runtime_protocol::usage::RefusalReason;
    use serde_json::json;

    use super::*;

    const VERSION: &str = "1.2.3";

    fn reading(account: AccountId) -> UsageReading {
        UsageReading {
            account,
            at: Timestamp(1),
            windows: Vec::new(),
        }
    }

    #[tokio::test]
    async fn nothing_of_a_network_is_kept_after_leaving_it() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("network/usage.json");
        let routing = Routing::open(file.clone(), VERSION).await;
        routing.keep().await;
        routing.record_reading(reading(AccountId::generate())).await;
        assert!(file.exists());

        routing.forget().await;
        std::fs::remove_dir_all(folder.path().join("network")).unwrap();

        let about = About {
            version: Some(VERSION.to_owned()),
            knows_repositories: true,
            ..About::default()
        };
        let knows_nothing = Report {
            about,
            ..Report::default()
        };
        assert_eq!(routing.report(&[], Vec::new()), knows_nothing);
        routing.record_reading(reading(AccountId::generate())).await;
        assert!(!folder.path().join("network").exists());
    }

    #[tokio::test]
    async fn credits_are_those_of_the_newest_reading_of_the_key_in_use() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let account = AccountId::generate();
        let credits = || routing.lock().credits_left(account);
        for (at, left) in [(1, Some(500)), (2, None), (3, Some(400))] {
            let at = Timestamp(at);
            let works = Some(true);
            routing
                .record_spending(account, at, works, None, None, left)
                .await;
            assert_eq!(credits(), left);
        }

        routing.replace_key(account, Timestamp(4)).await;
        assert_eq!(credits(), None);
    }

    /// A report as JSON with one good harness and one good refusal, and beside
    /// them what a newer version might send.
    fn report_of_a_newer_version() -> Value {
        let installed = FoundHarness {
            is_installed: true,
            ..FoundHarness::default()
        };
        let refusal = UsageRefusal {
            account: AccountId::generate(),
            model: None,
            at: Timestamp(1),
            reason: RefusalReason::UsedUp,
            until: None,
        };
        let report = Report {
            harnesses: BTreeMap::from([(HarnessId::new("codex"), installed)]),
            refusals: vec![refusal],
            ..Report::default()
        };
        let mut report = serde_json::to_value(report).unwrap();
        report["something_new"] = true.into();
        report["harnesses"]["another"] = "made differently".into();
        let mut unknown = report["refusals"][0].clone();
        unknown["reason"] = "something_else".into();
        report["refusals"].as_array_mut().unwrap().push(unknown);
        report
    }

    fn assert_is_online_with_the_rest_known(routing: &Routing, machine: &MachineId) {
        assert!(routing.about(machine).is_some());
        let known = routing.lock();
        let heard = &known.others[machine];
        assert!(heard.is_fresh());
        let harnesses: Vec<_> = heard.report.harnesses.keys().collect();
        assert_eq!(harnesses, [&HarnessId::new("codex")]);
        let reasons = heard.report.refusals.iter().map(|it| it.reason);
        assert_eq!(reasons.collect::<Vec<_>>(), [RefusalReason::UsedUp]);
    }

    #[tokio::test]
    async fn what_cannot_be_read_of_a_report_is_left_out_by_itself() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let machine = MachineId::new("orion");

        routing.hear(machine.clone(), report_of_a_newer_version(), Duration::ZERO);

        assert_is_online_with_the_rest_known(&routing, &machine);
    }

    #[tokio::test]
    async fn a_machine_whose_reason_cannot_be_read_enforces_no_policies() {
        let folder = tempfile::tempdir().unwrap();
        let [me, machine] = ["atlas", "orion"].map(MachineId::new);
        let unable = async |no_policies: Option<Value>| {
            let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
            let mut report = report_of_a_newer_version();
            let fields = report.as_object_mut().unwrap();
            fields.remove("no_policies");
            fields.extend(no_policies.map(|value| ("no_policies".to_owned(), value)));
            routing.hear(machine.clone(), report, Duration::ZERO);
            let known = routing.lock();
            let obstacles = known.cannot_enforce(&me, &[], true, None);
            obstacles.into_keys().collect::<Vec<_>>()
        };

        let codex = (machine.clone(), HarnessId::new("codex"));
        assert_eq!(
            unable(Some(json!({ "code": 7 }))).await,
            std::slice::from_ref(&codex)
        );
        assert_eq!(unable(Some("No sandbox".into())).await, [codex]);
        assert!(unable(Some(Value::Null)).await.is_empty());
        assert!(unable(None).await.is_empty());
    }

    #[tokio::test]
    async fn an_unknown_setting_keeps_the_agent_from_starting_on_the_machines_that_say_so() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let [me, silent, newer] = ["atlas", "orion", "willow"].map(MachineId::new);
        let codex = HarnessId::new("codex");
        let installed = FoundHarness {
            is_installed: true,
            ..FoundHarness::default()
        };
        let harnesses = BTreeMap::from([(codex.clone(), installed)]);
        routing.lock().own.harnesses = harnesses.clone();
        let unknown = RawJson::of(&json!({ "own": { "made_up": true } })).unwrap();
        let settings = [(SettingId::Harness(Some(codex.clone())), unknown)];
        let without_reason = Report {
            harnesses,
            ..Report::default()
        };
        let with_reason = routing.report(&settings, Vec::new());
        for (machine, report) in [(&silent, without_reason), (&newer, with_reason)] {
            let report = serde_json::to_value(report).unwrap();
            routing.hear(machine.clone(), report, Duration::ZERO);
        }

        let known = routing.lock();
        let obstacles = known.cannot_enforce(&me, &settings, false, None);
        let while_running = known.cannot_enforce(&me, &settings, false, Some(&codex));

        let on = |machine: &MachineId| (machine.clone(), codex.clone());
        assert!(obstacles[&on(&me)].contains("made_up"));
        assert!(obstacles[&on(&newer)].contains("made_up"));
        assert!(!obstacles.contains_key(&on(&silent)));
        assert_eq!(while_running.into_keys().collect::<Vec<_>>(), [on(&newer)]);
    }

    #[tokio::test]
    async fn the_other_machines_of_a_list_stay_known() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let [me, newer, other] = ["atlas", "orion", "willow"].map(MachineId::new);
        let told = |machine: &MachineId, report: Value| {
            let age_ms = 0;
            json!({ "machine": machine, "report": report, "age_ms": age_ms })
        };
        let good = serde_json::to_value(Report::default()).unwrap();

        let list = vec![
            told(&newer, report_of_a_newer_version()),
            "not an entry".into(),
            told(&other, good),
        ];
        routing.hear_all(list, &me);

        assert_is_online_with_the_rest_known(&routing, &newer);
        assert!(routing.about(&other).is_some());
    }

    #[tokio::test]
    async fn a_machine_that_sends_no_report_at_all_still_counts_as_heard() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let machine = MachineId::new("orion");

        routing.hear(machine.clone(), Value::Null, Duration::ZERO);

        assert_eq!(routing.about(&machine), Some(About::default()));
    }

    #[test]
    fn a_report_of_a_version_without_reached_servers_is_read() {
        let mut report = serde_json::to_value(Report::default()).unwrap();
        report.as_object_mut().unwrap().remove("reached_servers");

        let (read, left_out) = Report::read(report);

        assert_eq!((read, left_out), (Report::default(), BTreeSet::new()));
    }

    #[test]
    fn what_a_newer_version_tells_about_updates_takes_nothing_else_along() {
        let report = serde_json::json!({ "about": {
            "version": "9.0.0",
            "updates": { "installed": "download", "newer": null, "state": "made_up" },
            "made_up": 7,
        } });

        let (read, left_out) = Report::read(report);

        assert_eq!(read.about.version.as_deref(), Some("9.0.0"));
        assert_eq!(read.about.updates, None);
        assert_eq!(left_out, BTreeSet::from(["updates"]));
    }

    #[test]
    fn a_machine_that_says_nothing_of_repositories_does_not_know_them() {
        let about = About {
            knows_repositories: true,
            ..About::default()
        };
        let report = Report {
            about,
            ..Report::default()
        };
        let newer = serde_json::to_value(report).unwrap();
        let mut older = newer.clone();
        older["about"]
            .as_object_mut()
            .unwrap()
            .remove("knows_repositories");

        assert!(Report::read(newer).0.about.knows_repositories);
        let (older, left_out) = Report::read(older);
        assert!(!older.about.knows_repositories && left_out.is_empty());
    }

    #[test]
    fn a_version_that_cannot_be_read_is_left_out_by_itself() {
        let codex = (HarnessId::new("codex"), "2.0.0".to_owned());
        let about = About {
            harness_versions: BTreeMap::from([codex.clone()]),
            ..About::default()
        };
        let report = Report {
            about,
            ..Report::default()
        };
        let mut report = serde_json::to_value(report).unwrap();
        report["about"]["harness_versions"]["claude"] = 7.into();

        let (read, left_out) = Report::read(report.clone());

        assert_eq!(read.about.harness_versions, BTreeMap::from([codex]));
        assert_eq!(left_out, BTreeSet::from(["harness_versions"]));
        let about = report["about"].as_object_mut().unwrap();
        about.remove("harness_versions");
        let (read, left_out) = Report::read(report);
        assert!(read.about.harness_versions.is_empty());
        assert!(left_out.is_empty());
    }

    #[tokio::test]
    async fn only_a_change_of_a_version_is_news() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let mut news = routing.follow_own();
        let mut is_news_after = |version: Option<&str>| {
            routing.tell_harness_version(Harness::Codex, version.map(str::to_owned));
            let is_news = news.has_changed().unwrap();
            news.mark_unchanged();
            is_news
        };
        let told = || routing.report(&[], Vec::new()).about.harness_versions;

        assert!(!is_news_after(None));
        assert!(is_news_after(Some("1.0.0")));
        assert!(!is_news_after(Some("1.0.0")));
        assert!(is_news_after(Some("1.1.0")));
        let codex = (HarnessId::new("codex"), "1.1.0".to_owned());
        assert_eq!(told(), BTreeMap::from([codex]));
        assert!(is_news_after(None));
        assert!(told().is_empty());
    }

    #[test]
    fn what_was_left_out_of_the_reports_of_a_machine_is_logged_once() {
        let mut known = Known::default();
        let machine = MachineId::new("orion");
        let first = BTreeSet::from(["harnesses"]);
        let both = BTreeSet::from(["harnesses", "refusals"]);

        assert_eq!(known.not_logged(&machine, first.clone()), ["harnesses"]);
        assert_eq!(known.not_logged(&machine, both), ["refusals"]);
        assert!(known.not_logged(&machine, first.clone()).is_empty());
        let another = MachineId::new("willow");
        assert_eq!(known.not_logged(&another, first), ["harnesses"]);
    }

    #[tokio::test]
    async fn an_account_is_used_up_from_its_spending_limit_until_the_month_ends() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), VERSION).await;
        let account = AccountId::generate();
        let at = |time: &str| {
            let time: jiff::Timestamp = time.parse().unwrap();
            Timestamp(time.as_millisecond().unsigned_abs())
        };
        let since = at("2026-12-01T00:00:00Z");
        let january = at("2027-01-01T00:00:00Z");
        let limited = Account {
            name: "Provider".to_owned(),
            kind: AccountKind::ApiKey {
                address: "https://api.example.com/v1".to_owned(),
                formats: BTreeSet::new(),
            },
            monthly_limit: Some(500),
        };
        let settings = [(SettingId::Account(account), RawJson::of(&limited).unwrap())];
        let of_key = Spending::OfLimit {
            used: 9_000,
            limit: 9_000,
            resets_at: None,
        };
        let until = |now: Timestamp| -> Vec<_> {
            let reached = routing.lock().reached_limits(&settings, now);
            reached.into_iter().map(|it| it.until).collect()
        };
        for (used, reached) in [(499, vec![]), (500, vec![Some(january)])] {
            let counted = Some(Counted { used, since });
            routing
                .record_spending(account, now(), None, Some(of_key.clone()), counted, None)
                .await;
            assert_eq!(until(at("2026-12-31T23:59:59Z")), reached);
        }

        assert_eq!(until(january), []);
        let month = routing.lock().through_runtime(account, january).unwrap();
        assert_eq!((month.used, month.since), (0, january));
    }
}

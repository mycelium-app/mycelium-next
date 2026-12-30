//! The accounts of each router, as the ledger holds them. Only Mycelium Runtime writes them.

use runtime_protocol::mcp::{AccountState, AccountStatus, RouterStatus, ServerState, ServerStatus};

use super::{tools::status, *};

const PREFIX: &str = "accounts/";
const MOST_ACCOUNTS: usize = 200;

/// What is known of one router. An account that is here keeps its access, shown or not.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptRouter {
    pub page: String,
    pub offers_mentions: bool,
    pub accounts: BTreeMap<McpServerId, KeptAccount>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptAccount {
    pub name: String,
    pub service: String,
    pub icon: Vec<String>,
    pub expires_at: Option<Timestamp>,
    /// Whether the router's newest list had it.
    pub is_shown: bool,
}

/// The setting with the accounts of this router.
pub(super) fn setting_of(router: McpServerId) -> SettingId {
    SettingId::Named(format!("{PREFIX}{router}"))
}

/// The router whose accounts this setting holds. Clients neither read nor change such a one.
pub fn router_of(id: &SettingId) -> Option<McpServerId> {
    match id {
        SettingId::Named(name) => name.strip_prefix(PREFIX)?.parse().ok(),
        _ => None,
    }
}

/// `None` if nothing is kept, or it cannot be read.
pub(super) fn kept_of(facts: &Facts, router: McpServerId) -> Option<KeptRouter> {
    facts.settings.get(&setting_of(router))?.read().ok()
}

/// The routers among the settings that have this account.
fn holders(facts: &Facts, account: McpServerId) -> impl Iterator<Item = McpServerId> {
    let routers = facts.settings.keys().filter_map(router_of);
    routers.filter(move |router| {
        facts.settings.contains_key(&SettingId::McpServer(*router))
            && kept_of(facts, *router).is_some_and(|kept| kept.accounts.contains_key(&account))
    })
}

/// Whether a router among the settings has this account, shown or not.
pub(super) fn is_account(facts: &Facts, account: McpServerId) -> bool {
    holders(facts, account).next().is_some()
}

/// The accounts of a router as servers of their own. `heard` is the list that this node's
/// program gave, if it gave one yet. Only accounts that the ledger holds are among them.
pub(super) fn account_statuses(
    router: McpServerId,
    kept: &KeptRouter,
    heard: Option<&[ServerStatus]>,
    state: &ServerState,
) -> Vec<ServerStatus> {
    if let Some(heard) = heard {
        let held = heard
            .iter()
            .filter(|it| kept.accounts.contains_key(&it.server));
        return held.cloned().collect();
    }

    let shown = kept.accounts.iter().filter(|(_, account)| account.is_shown);
    let statuses = shown.map(|(id, account)| ServerStatus {
        account: Some(AccountStatus {
            router,
            name: account.name.clone(),
            service: account.service.clone(),
            icon: account.icon.clone(),
            state: AccountState::Connected,
            expires_at: account.expires_at,
        }),
        ..status(*id, state.clone())
    });
    statuses.collect()
}

/// Adds to `changes` what goes with each router that they remove: its accounts, and the
/// access of every group to them. A group that the ledger has and that is changed here is added
/// to `based_on` too. Returns whether there is such a group.
pub(super) fn remove_with_routers(
    facts: &Facts,
    changes: &mut SettingChanges,
    based_on: &mut SettingChanges,
) -> bool {
    let routers = changes.iter().filter_map(|change| match change {
        (SettingId::McpServer(router), None) => Some(*router),
        _ => None,
    });
    let routers: Vec<_> = routers.collect();
    let kept = routers.iter().filter_map(|router| kept_of(facts, *router));
    let accounts: BTreeSet<_> = kept.flat_map(|kept| kept.accounts.into_keys()).collect();
    changes.extend(routers.iter().map(|router| (setting_of(*router), None)));
    if accounts.is_empty() {
        return false;
    }

    let mut groups: BTreeSet<_> = facts.settings.keys().cloned().collect();
    groups.extend(changes.iter().map(|(id, _)| id.clone()));
    groups.retain(|id| matches!(id, SettingId::Group(_)));
    let mut has_added = false;
    for group in groups {
        let of_caller = changes.iter().rposition(|(id, _)| *id == group);
        match of_caller {
            Some(at) => {
                let value = changes[at].1.as_ref();
                if let Some(edited) = value.and_then(|value| without_access(value, &accounts)) {
                    changes[at].1 = Some(edited);
                }
            }
            None => {
                let value = facts.settings.get(&group);
                if let Some(edited) = value.and_then(|value| without_access(value, &accounts)) {
                    based_on.push((group.clone(), value.cloned()));
                    changes.push((group, Some(edited)));
                    has_added = true;
                }
            }
        }
    }

    has_added
}

/// `None` if the group has nothing for these accounts. Everything else stays as it is, also
/// what only a newer version knows.
fn without_access(group: &RawJson, accounts: &BTreeSet<McpServerId>) -> Option<RawJson> {
    let mut group: Value = group.read().ok()?;
    let fields = group.as_object_mut()?;
    let mut has_changed = false;
    for name in ["tools", "server_rules"] {
        let Some(entries) = fields.get_mut(name).and_then(Value::as_object_mut) else {
            continue;
        };
        let before = entries.len();
        for account in accounts {
            entries.remove(&account.to_string());
        }

        let is_smaller = entries.len() < before;
        has_changed |= is_smaller;
        if is_smaller && entries.is_empty() && name == "server_rules" {
            fields.remove(name);
        }
    }

    has_changed.then(|| RawJson::of(&group).ok()).flatten()
}

impl Place {
    /// Records the newest list of a router, and what the router says about itself. No account
    /// is ever removed here: one that is not in the list is only not shown.
    pub(super) async fn record_accounts(
        &self,
        router: McpServerId,
        list: &[ServerStatus],
        status: Option<RouterStatus>,
    ) -> Answer<()> {
        let ledger = self.ledger()?;
        let facts = self.facts()?;
        if !facts.settings.contains_key(&SettingId::McpServer(router)) {
            return Ok(());
        }

        let id = setting_of(router);
        let before = facts.settings.get(&id);
        let kept = before.map(|before| before.read::<KeptRouter>()).transpose();
        let kept = kept.map_err(|_| internal("The accounts of a router cannot be read"))?;
        let kept = kept.unwrap_or_default();
        let installed = self.servers.installed();
        let installed: BTreeSet<_> = installed.borrow().keys().map(McpServerId::of_app).collect();
        let mut next = kept.clone();
        if let Some(status) = status {
            next.page = status.page;
            next.offers_mentions = status.offers_mentions;
        }

        for account in next.accounts.values_mut() {
            account.is_shown = false;
        }

        let mut has_left_out = false;
        for listed in list {
            let Some(account) = &listed.account else {
                continue;
            };
            let server = listed.server;
            let is_taken = facts.settings.contains_key(&SettingId::McpServer(server))
                || installed.contains(&server)
                || holders(&facts, server).any(|holder| holder != router);
            if is_taken {
                continue;
            }

            if !next.accounts.contains_key(&server) && next.accounts.len() >= MOST_ACCOUNTS {
                has_left_out = true;
                continue;
            }

            let account = KeptAccount {
                name: account.name.clone(),
                service: account.service.clone(),
                icon: account.icon.clone(),
                expires_at: account.expires_at,
                is_shown: true,
            };
            next.accounts.insert(server, account);
        }

        if has_left_out {
            eprintln!(
                "Router {router} has more than {MOST_ACCOUNTS} accounts. The rest is left out"
            );
        }

        if next == kept {
            return Ok(());
        }

        let new = next.accounts.keys().copied();
        let new: Vec<_> = new.filter(|id| !kept.accounts.contains_key(id)).collect();
        let allowed = |now: &Facts, _: &Facts| -> Result<(), Box<dyn Error + Send + Sync>> {
            if !now.settings.contains_key(&SettingId::McpServer(router)) {
                return Err("This router was removed".into());
            }

            let is_held = new
                .iter()
                .any(|account| holders(now, *account).any(|holder| holder != router));
            if is_held {
                return Err("Another router has one of these accounts".into());
            }

            Ok(())
        };
        let changes = [(id.clone(), Some(json(&next)?))];
        let based_on = [(id, before.cloned())];
        let changed = ledger.change_settings(&changes, &based_on, allowed).await;
        changed.map_err(not_changed)?;
        self.catch_up().await.map(drop)
    }
}

#[cfg(test)]
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::{
        id::{ChatId, GroupId, Term},
        log::ChatFolder,
        mcp::{CheckedTool, ToolId},
        settings::McpServerKind,
    };

    use super::{
        tools::{
            OpenTools,
            tests::{add_server, atlas_and_orion, open, stand_in, two_nodes},
        },
        *,
    };

    pub fn account_status(router: McpServerId, account: McpServerId, name: &str) -> ServerStatus {
        ServerStatus {
            account: Some(AccountStatus {
                router,
                name: name.to_owned(),
                service: "Garden Chat".to_owned(),
                icon: Vec::new(),
                state: AccountState::Connected,
                expires_at: None,
            }),
            ..status(account, ServerState::Ready)
        }
    }

    pub async fn record(network: &Network, router: McpServerId, accounts: &[McpServerId]) {
        let list = accounts.iter();
        let list: Vec<_> = list
            .map(|account| account_status(router, *account, "Sam mail"))
            .collect();
        let place = network.place().unwrap();
        let recorded = place.record_accounts(router, &list, None);
        recorded.await.unwrap();
    }

    pub async fn add_router(network: &Network, mentions: bool) -> McpServerId {
        let router = McpServerId::generate();
        set_router(network, router, mentions).await;
        router
    }

    pub async fn set_router(network: &Network, router: McpServerId, mentions: bool) {
        let setting = settings::McpServer {
            name: "router".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
                mentions,
            },
        };
        let changes = vec![(SettingId::McpServer(router), Some(json(&setting).unwrap()))];
        network.change_settings(changes, Vec::new()).await.unwrap();
    }

    async fn remove(network: &Network, router: McpServerId) {
        let changes = vec![(SettingId::McpServer(router), None)];
        network.change_settings(changes, Vec::new()).await.unwrap();
    }

    /// A group that allows every tool of these servers, and one tool of each by name.
    async fn group_that_allows(network: &Network, servers: &[McpServerId]) -> GroupId {
        let id = GroupId::generate();
        let group = Group {
            name: "Work".to_owned(),
            tools: servers
                .iter()
                .map(|server| (*server, BTreeMap::from([("read".to_owned(), Rule::Allow)])))
                .collect(),
            server_rules: servers
                .iter()
                .map(|server| (*server, Rule::Allow))
                .collect(),
            ..no_group(BTreeSet::from([network.machine().unwrap()]))
        };
        let changes = vec![(SettingId::Group(Some(id)), Some(json(&group).unwrap()))];
        network.change_settings(changes, Vec::new()).await.unwrap();
        id
    }

    /// What a chat of the group may do with a tool of each server.
    async fn rules_for(network: &Network, group: GroupId, servers: &[McpServerId]) -> Vec<Rule> {
        let chat = ChatId::generate();
        let create = ChatChange::create(Some(group), &ChatFolder::Throwaway, Default::default());
        network.change_chat(chat, create).await.unwrap();
        let place = network.place().unwrap();
        let _stand_in = stand_in(&place);
        let open = OpenTools {
            chat,
            term: Term::FIRST,
            answer_within_ms: 1000,
            agent: "agent".to_owned(),
            tags: None,
        };
        let (opened, ..) = place.connect_chat(place.mesh.machine(), open).unwrap();
        let tools = servers.iter().map(|server| CheckedTool {
            tool: ToolId {
                server: *server,
                tool: "read".to_owned(),
            },
            kind: None,
        });
        let tools: Vec<_> = tools.collect();
        place.check_tools(opened.connection, &tools).unwrap()
    }

    fn kept(network: &Network, router: McpServerId) -> Option<KeptRouter> {
        kept_of(&network.place().unwrap().facts().unwrap(), router)
    }

    #[tokio::test]
    async fn an_account_that_disappears_and_comes_back_has_its_access() {
        let (network, _folder) = open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let router = add_router(&network, false).await;
        let account = McpServerId::generate();
        record(&network, router, &[account]).await;
        let group = group_that_allows(&network, &[account]).await;
        assert_eq!(rules_for(&network, group, &[account]).await, [Rule::Allow]);

        record(&network, router, &[]).await;
        assert!(!kept(&network, router).unwrap().accounts[&account].is_shown);
        record(&network, router, &[account]).await;

        assert!(kept(&network, router).unwrap().accounts[&account].is_shown);
        assert_eq!(rules_for(&network, group, &[account]).await, [Rule::Allow]);
    }

    #[tokio::test]
    async fn removing_a_router_removes_the_access_of_its_accounts_and_no_other() {
        let (network, _folder) = open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let router = add_router(&network, false).await;
        let other = add_server(&network).await;
        let [shown, hidden] = [McpServerId::generate(), McpServerId::generate()];
        record(&network, router, &[shown, hidden]).await;
        record(&network, router, &[shown]).await;
        let group = group_that_allows(&network, &[shown, hidden, other]).await;

        remove(&network, router).await;

        assert_eq!(kept(&network, router), None);
        let rules = rules_for(&network, group, &[shown, hidden, other]).await;
        assert_eq!(rules, [Rule::Deny, Rule::Deny, Rule::Allow]);
        let new_router = add_router(&network, false).await;
        record(&network, new_router, &[shown]).await;
        let rules = rules_for(&network, group, &[shown, other]).await;
        assert_eq!(rules, [Rule::Deny, Rule::Allow]);
    }

    #[tokio::test]
    async fn an_account_of_one_router_is_not_recorded_for_a_second_one() {
        let (network, _folder) = open().await;
        network.create("atlas".to_owned()).await.unwrap();
        let first = add_router(&network, false).await;
        let second = add_router(&network, false).await;
        let account = McpServerId::generate();
        record(&network, first, &[account]).await;
        record(&network, first, &[]).await;

        record(&network, second, &[account]).await;

        let of_second = kept(&network, second);
        assert!(of_second.is_none_or(|it| it.accounts.is_empty()));
        assert!(
            kept(&network, first)
                .unwrap()
                .accounts
                .contains_key(&account)
        );
    }

    #[tokio::test]
    async fn a_machine_that_may_not_change_settings_cannot_switch_mentions_on() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let router = add_router(&atlas.0, false).await;
        let setting = settings::McpServer {
            name: "router".to_owned(),
            kind: McpServerKind::Http {
                allow_private_addresses: false,
                client_id: None,
                mentions: true,
            },
        };
        let changes = vec![(SettingId::McpServer(router), Some(json(&setting).unwrap()))];

        let refused = orion.0.change_settings(changes, Vec::new()).await;

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
    }

    #[tokio::test]
    async fn a_client_cannot_change_the_accounts_of_a_router() {
        let ([atlas, _orion], _server) = two_nodes().await;
        let changes = vec![(setting_of(McpServerId::generate()), None)];

        let refused = atlas.0.change_settings(changes, Vec::new()).await;

        assert_eq!(refused.unwrap_err().reason, ErrorReason::InvalidRequest);
    }
}

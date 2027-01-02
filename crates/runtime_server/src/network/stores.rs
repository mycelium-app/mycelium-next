//! What apps keep in the ledger. A machine without a ledger asks a control plane node, and
//! reads what it followed while none can be reached.

use std::sync::{MutexGuard as StdMutexGuard, PoisonError, Weak};

use runtime_protocol::{
    app::{self, Address, Event, Record, Scope},
    id::AppId,
};
use tokio::time::Instant;

use super::*;
use crate::{apps::is_usable_id, own_tools};

pub(super) const STORE: &str = "store";
pub(super) const STORE_NEWS: &str = "store_news";
const MOST_LISTED: u32 = 500;
const MOST_QUERIES: usize = 100;

/// Which records of an app somebody follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    pub scope: Option<Scope>,
    pub prefix: String,
}

impl Query {
    fn matches(&self, address: &Address) -> bool {
        self.scope.is_none_or(|scope| scope == address.scope)
            && address.key.starts_with(&self.prefix)
    }

    fn covers(&self, other: &Self) -> bool {
        (self.scope.is_none() || self.scope == other.scope)
            && other.prefix.starts_with(&self.prefix)
    }
}

/// Asks for what changed after `known`, or for everything.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NewsQuestion {
    app: AppId,
    queries: Vec<Query>,
    known: Option<Known>,
}

/// What an answer covers. Only the node that gave it can go on from it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    at: u64,
    /// All that the asking machine may read.
    scopes: BTreeSet<Scope>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct News {
    known: Known,
    /// Any record that is not among `records` is gone.
    is_everything: bool,
    records: Vec<Record>,
    gone: Vec<(Address, u64)>,
}

/// The records of one app that this machine follows, as it last heard of them.
#[derive(Default)]
pub(super) struct Followed {
    queries: Vec<Query>,
    records: BTreeMap<Address, Record>,
}

impl Followed {
    /// The answer, or `None` if it does not follow all that `command` asks for.
    fn answer(&self, command: &app::Command) -> Option<app::Reply> {
        let query = match command {
            app::Command::Read { address } => Query {
                scope: Some(address.scope),
                prefix: address.key.clone(),
            },
            app::Command::List { scope, prefix, .. } | app::Command::Follow { scope, prefix } => {
                Query {
                    scope: *scope,
                    prefix: prefix.clone(),
                }
            }
            _ => return None,
        };
        if !self.queries.iter().any(|followed| followed.covers(&query)) {
            return None;
        }

        let (after, limit) = match command {
            app::Command::Read { address } => {
                return Some(app::Reply::Record(self.records.get(address).cloned()));
            }
            app::Command::List { after, limit, .. } => (after.as_ref(), *limit as usize),
            _ => (None, usize::MAX),
        };
        let matching = self.records.values().filter(|record| {
            query.matches(&record.address) && after.is_none_or(|after| record.address > *after)
        });
        let mut matching = matching.cloned();
        let records = matching.by_ref().take(limit).collect();
        Some(app::Reply::Records {
            records,
            has_more: matching.next().is_some(),
        })
    }

    /// Takes the news in and says what an app has to hear of it.
    fn take_in(&mut self, news: News) -> Vec<Event> {
        let mut gone = news.gone;
        if news.is_everything {
            let left: BTreeSet<_> = news.records.iter().map(|record| &record.address).collect();
            let missing = self.records.iter().filter(|(it, _)| !left.contains(it));
            gone.extend(missing.map(|(address, record)| {
                let is_deleted = news.known.scopes.contains(&address.scope);
                let version = if is_deleted {
                    news.known.at
                } else {
                    record.version
                };
                (address.clone(), version)
            }));
        }

        gone.retain(|(address, version)| {
            let known = self.records.get(address);
            known.is_some_and(|known| known.version <= *version)
        });
        let mut events = Vec::new();
        for (address, version) in gone {
            if self.records.remove(&address).is_some() {
                events.push(Event::RecordGone { address, version });
            }
        }

        for record in news.records {
            let known = self.records.get(&record.address);
            if known.is_none_or(|known| known.version < record.version) {
                self.records.insert(record.address.clone(), record.clone());
                events.push(Event::Record(record));
            }
        }

        events
    }
}

/// Follows an app's records for one connection of its server.
pub struct FollowingStore {
    network: Network,
    app: AppId,
    /// Where it follows. In another network it follows nothing yet.
    place: Weak<Place>,
    followed: Arc<StdMutex<Followed>>,
    /// The newest answer, and the node that gave it.
    newest: Option<(MachineId, Known)>,
    /// What the server believes. `None` if it has to be told in any case.
    told_in_reach: Option<bool>,
}

impl FollowingStore {
    pub fn new(network: Network, app: AppId) -> Self {
        Self {
            network,
            app,
            place: Weak::new(),
            followed: Arc::default(),
            newest: None,
            told_in_reach: Some(true),
        }
    }

    fn enter(&mut self, place: &Arc<Place>) {
        let place = Arc::downgrade(place);
        if self.place.ptr_eq(&place) {
            return;
        }

        self.place = place;
        self.followed = Arc::default();
        self.newest = None;
        self.told_in_reach = self.told_in_reach.filter(|is_in_reach| *is_in_reach);
    }

    /// Everything that matches now. Later changes come from [`Self::next`].
    pub async fn follow(&mut self, query: Query) -> Answer<Vec<Record>> {
        if let Ok(place) = self.network.place() {
            self.enter(&place);
        }

        {
            let queries = &lock(&self.followed).queries;
            if !queries.contains(&query) && queries.len() >= MOST_QUERIES {
                return Err(too_many_queries());
            }
        }

        let command = app::Command::Follow {
            scope: query.scope,
            prefix: query.prefix.clone(),
        };
        let app::Reply::Records { mut records, .. } =
            self.network.store(&self.app, command).await?
        else {
            return Err(internal("The store gave another answer than the records"));
        };
        self.newest = None;
        let mut followed = lock(&self.followed);
        for record in &mut records {
            match followed.records.get(&record.address) {
                Some(known) if known.version > record.version => *record = known.clone(),
                _ => {
                    let address = record.address.clone();
                    followed.records.insert(address, record.clone());
                }
            }
        }

        if !followed.queries.contains(&query) {
            followed.queries.push(query);
        }

        Ok(records)
    }

    pub fn unfollow(&mut self, query: &Query) {
        let mut followed = lock(&self.followed);
        let Followed { queries, records } = &mut *followed;
        queries.retain(|followed| followed != query);
        records.retain(|address, _| queries.iter().any(|query| query.matches(address)));
    }

    /// Waits for something that the app has to hear. Can be called off at any moment.
    pub async fn next(&mut self) -> Vec<Event> {
        let mut settings = self.network.follow_settings();
        let mut running = self.network.0.running.subscribe();
        loop {
            let Ok(place) = self.network.place() else {
                self.newest = None;
                if settings.changed().await.is_err() {
                    return pending().await;
                }

                continue;
            };
            self.enter(&place);
            if self.told_in_reach == Some(false) {
                sleep(ASK_AGAIN).await;
            }

            let queries = lock(&self.followed).queries.clone();
            let newest = self.newest.clone();
            let news = tokio::select! {
                news = place.next_news(&self.app, queries, newest) => news,
                _ = running.changed() => continue,
            };
            let Some((node, news)) = news else {
                self.newest = None;
                if self.told_in_reach.replace(false) != Some(false) {
                    return vec![Event::StoreInReach(false)];
                }

                continue;
            };
            self.newest = Some((node, news.known.clone()));
            if !place.takes_part() {
                lock(&place.followed).insert(self.app.clone(), self.followed.clone());
            }

            let was_in_reach = self.told_in_reach.replace(true);
            let back = (was_in_reach != Some(true)).then_some(Event::StoreInReach(true));
            let events = lock(&self.followed).take_in(news);
            let events: Vec<_> = back.into_iter().chain(events).collect();
            if !events.is_empty() {
                return events;
            }
        }
    }
}

impl Network {
    /// Answers `Read`, `List` and `Write`, and `Follow` with all that matches.
    pub async fn store(&self, app: &AppId, command: app::Command) -> Answer<app::Reply> {
        let place = self.place().map_err(|_| {
            refusal(
                ErrorReason::Unavailable,
                "There is no store until this machine is in a network",
            )
        })?;
        if place.takes_part() {
            return place.answer_store(place.mesh.machine(), app, command).await;
        }

        let question = (app, &command);
        let answer = place.ask_control_plane(STORE, &question).await;
        let is_out_of_reach = |error: &CommandError| error.reason == ErrorReason::Unavailable;
        if answer.as_ref().is_err_and(is_out_of_reach) {
            let followed = lock(&place.followed).get(app).cloned();
            let known = followed.and_then(|followed| lock(&followed).answer(&command));
            return known.map_or(answer, Ok);
        }

        answer
    }
}

impl Place {
    /// The next news, with the node that gave it. `None` if no control plane node is in
    /// contact with the others.
    async fn next_news(
        &self,
        app: &AppId,
        queries: Vec<Query>,
        newest: Option<(MachineId, Known)>,
    ) -> Option<(MachineId, News)> {
        let me = self.mesh.machine();
        let (last, known) = newest.unzip();
        let mut question = NewsQuestion {
            app: app.clone(),
            queries,
            known,
        };
        if self.takes_part() {
            let news = self.store_news(me, question).await.ok()?;
            return Some((me.clone(), news));
        }

        if let Some(last) = last {
            let answer: Option<Answer<News>> = ask(&self.mesh, &last, STORE_NEWS, &question).await;
            if let Some(Ok(news)) = answer {
                return Some((last, news));
            }
        }

        question.known = None;
        for node in self.control_plane() {
            let answer: Option<Answer<News>> = ask(&self.mesh, &node, STORE_NEWS, &question).await;
            if let Some(Ok(news)) = answer {
                return Some((node, news));
            }
        }

        None
    }

    pub(super) async fn answer_store(
        &self,
        asker: &MachineId,
        app: &AppId,
        command: app::Command,
    ) -> Answer<app::Reply> {
        check_store(app)?;
        let ledger = self.ledger()?;
        match command {
            app::Command::Read { address } => {
                self.readable_now(asker, Some(address.scope)).await?;
                let record = ledger.record(app, &address).map_err(not_changed)?;
                Ok(app::Reply::Record(record))
            }
            app::Command::List {
                scope,
                prefix,
                after,
                limit,
            } => {
                if !(1..=MOST_LISTED).contains(&limit) {
                    return Err(refusal(
                        ErrorReason::InvalidRequest,
                        format!("A list has a limit of 1 to {MOST_LISTED}"),
                    ));
                }

                let scopes = self.readable_now(asker, scope).await?;
                let page = ledger.records(app, &scopes, &prefix, after.as_ref(), limit as usize);
                let page = page.map_err(not_changed)?;
                Ok(app::Reply::Records {
                    records: page.records,
                    has_more: page.has_more,
                })
            }
            app::Command::Follow { scope, prefix } => {
                let scopes = self.readable_now(asker, scope).await?;
                let news = ledger.records_since(app, &scopes, &prefix, None);
                Ok(app::Reply::Records {
                    records: news.map_err(not_changed)?.records,
                    has_more: false,
                })
            }
            app::Command::Write { changes } => {
                let scopes: BTreeSet<_> = changes.iter().map(|it| it.address.scope).collect();
                for scope in &scopes {
                    self.readable_now(asker, Some(*scope)).await?;
                }

                let written = ledger.write_records(app, &changes, |facts| {
                    for scope in &scopes {
                        let allowed = readable(facts, asker, Some(*scope));
                        allowed.map_err(|error| error.message)?;
                    }

                    Ok(())
                });
                let version = written.await.map_err(not_changed)?;
                Ok(app::Reply::Written { version })
            }
            _ => Err(refusal(
                ErrorReason::InvalidRequest,
                "The store does not know this command",
            )),
        }
    }

    /// As [`readable`]. Refuses only once this node has what the others agreed on, so that a
    /// machine or a group that is new to it is not taken for a missing one.
    async fn readable_now(
        &self,
        asker: &MachineId,
        scope: Option<Scope>,
    ) -> Answer<BTreeSet<Scope>> {
        let known = readable(&*self.facts()?, asker, scope);
        if known.is_ok() {
            return known;
        }

        let caught_up = timeout(CATCHES_UP_WITHIN, self.ledger()?.catch_up()).await;
        let caught_up = caught_up.map_err(|_| out_of_contact())?;
        caught_up.map_err(not_changed)?;
        readable(&*self.facts()?, asker, scope)
    }

    /// Waits a while for something new. Fails once this node has lost the others, because
    /// it would not hear of it.
    pub(super) async fn store_news(
        &self,
        asker: &MachineId,
        question: NewsQuestion,
    ) -> Answer<News> {
        if question.queries.len() > MOST_QUERIES {
            return Err(too_many_queries());
        }

        let ledger = self.ledger()?;
        let mut records = ledger.record_changes(question.app.clone());
        let mut facts = ledger.changes();
        let within = Instant::now() + ANSWER_SETTINGS_WITHIN;
        loop {
            if !ledger.is_in_touch() {
                return Err(out_of_contact());
            }

            let news = self.news_now(asker, &question)?;
            let is_new = news.is_everything || !news.records.is_empty() || !news.gone.is_empty();
            if is_new || Instant::now() >= within {
                return Ok(news);
            }

            let is_open = loop {
                tokio::select! {
                    is_open = records.next() => break is_open,
                    is_open = facts.next() => break is_open,
                    () = sleep(ASK_AGAIN) => {
                        if !ledger.is_in_touch() || Instant::now() >= within {
                            break true;
                        }
                    }
                }
            };
            if !is_open {
                return Err(out_of_contact());
            }
        }
    }

    fn news_now(&self, asker: &MachineId, question: &NewsQuestion) -> Answer<News> {
        check_store(&question.app)?;
        let ledger = self.ledger()?;
        let facts = self.facts()?;
        let scopes = readable(&facts, asker, None)?;
        let known = question.known.as_ref();
        let mut since = known.filter(|known| known.scopes == scopes);
        let app = &question.app;
        let nothing = ledger.records_since(app, &BTreeSet::new(), "", None);
        let at = nothing.map_err(not_changed)?.at;
        loop {
            let (mut records, mut gone) = (BTreeMap::new(), BTreeMap::new());
            let mut is_complete = true;
            for Query { scope, prefix } in &question.queries {
                let of_query = scopes.iter().copied();
                let of_query = of_query.filter(|it| scope.is_none_or(|scope| scope == *it));
                let since = since.map(|known| known.at);
                let found = ledger.records_since(app, &of_query.collect(), prefix, since);
                let found = found.map_err(not_changed)?;
                is_complete &= found.is_everything == since.is_none();
                let found_records = found.records.into_iter();
                records.extend(found_records.map(|it| (it.address.clone(), it)));
                gone.extend(found.gone);
            }

            if is_complete {
                return Ok(News {
                    known: Known { at, scopes },
                    is_everything: since.is_none(),
                    records: records.into_values().collect(),
                    gone: gone.into_iter().collect(),
                });
            }

            since = None;
        }
    }
}

fn too_many_queries() -> CommandError {
    refusal(
        ErrorReason::TooLarge,
        "A server can follow at most 100 scopes and prefixes. Follow a shorter prefix, or unfollow others first",
    )
}

/// Runtime keeps messages of its own in one store, which no other machine may read or change.
fn check_store(app: &AppId) -> Answer<()> {
    if !is_usable_id(app) {
        return Err(refusal(
            ErrorReason::InvalidRequest,
            "The ID of an app has 1 to 32 lower-case letters, digits and _, and begins with a letter",
        ));
    }

    if *app == own_tools::id() {
        return Err(refusal(
            ErrorReason::NotAllowed,
            "Only Mycelium Runtime uses this store",
        ));
    }

    Ok(())
}

/// The scopes in which this machine may read and write, or only `scope`, which is refused
/// if it is not one of them.
fn readable(facts: &Facts, machine: &MachineId, scope: Option<Scope>) -> Answer<BTreeSet<Scope>> {
    let role = facts.machines().find(|(id, _)| *id == machine);
    let role = role.and_then(|(_, machine)| Some(machine?.role));
    if !matches!(role, Some(Role::ControlPlane | Role::Worker)) {
        return Err(refusal(
            ErrorReason::NotAllowed,
            "This machine runs no servers of apps",
        ));
    }

    let rules = rules(&facts.settings);
    match scope {
        Some(Scope::Network) => {}
        Some(Scope::Group(group)) => {
            if !facts.settings.contains_key(&SettingId::Group(group)) {
                return Err(refusal(
                    ErrorReason::InvalidRequest,
                    "This group does not exist",
                ));
            }

            rules.may_host(group, machine).map_err(not_allowed)?;
        }
        None => {
            let groups = facts.settings.keys().filter_map(|id| match id {
                SettingId::Group(group) => Some(*group),
                _ => None,
            });
            let open = groups.filter(|group| rules.may_host(*group, machine).is_ok());
            return Ok(open.map(Scope::Group).chain([Scope::Network]).collect());
        }
    }

    Ok(scope.into_iter().collect())
}

pub(super) fn lock<T>(shared: &StdMutex<T>) -> StdMutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::app::{Change, Expects};

    use super::{
        super::tools::tests::{LONG_ENOUGH, atlas_and_another, atlas_and_orion, open},
        *,
    };

    fn notes() -> AppId {
        AppId::new("notes")
    }

    fn at(scope: Scope, key: &str) -> Address {
        let key = key.to_owned();
        Address { scope, key }
    }

    fn change(address: &Address, value: Option<u64>) -> Change {
        Change {
            address: address.clone(),
            value: value.map(|value| RawJson::of(&value).unwrap()),
            expects: Expects::Anything,
        }
    }

    async fn write(network: &Network, changes: Vec<Change>) -> Answer<app::Reply> {
        let command = app::Command::Write { changes };
        network.store(&notes(), command).await
    }

    async fn read(network: &Network, address: &Address) -> Answer<Option<u64>> {
        let address = address.clone();
        let command = app::Command::Read { address };
        let app::Reply::Record(record) = network.store(&notes(), command).await? else {
            panic!("expected a record");
        };
        Ok(record.map(|record| record.value.read().unwrap()))
    }

    async fn keys(network: &Network, prefix: &str) -> Answer<Vec<String>> {
        let command = app::Command::List {
            scope: None,
            prefix: prefix.to_owned(),
            after: None,
            limit: 10,
        };
        let app::Reply::Records { records, .. } = network.store(&notes(), command).await? else {
            panic!("expected records");
        };
        Ok(records
            .into_iter()
            .map(|record| record.address.key)
            .collect())
    }

    async fn set_group(network: &Network, id: GroupId, machines: &[&Network]) {
        let machines = machines.iter().map(|it| it.machine().unwrap());
        let group = RawJson::of(&no_group(machines.collect())).unwrap();
        let changes = vec![(SettingId::Group(Some(id)), Some(group))];
        network.change_settings(changes, Vec::new()).await.unwrap();
    }

    fn all(prefix: &str) -> Query {
        Query {
            scope: None,
            prefix: prefix.to_owned(),
        }
    }

    #[tokio::test]
    async fn a_worker_uses_the_store_of_the_groups_that_it_may_use() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let [ours, theirs] = [GroupId::generate(), GroupId::generate()];
        set_group(&atlas.0, ours, &[&atlas.0, &orion.0]).await;
        set_group(&atlas.0, theirs, &[&atlas.0]).await;
        let shared = at(Scope::Network, "a");
        let of_ours = at(Scope::Group(Some(ours)), "b");
        let of_theirs = at(Scope::Group(Some(theirs)), "c");
        let of_nobody = at(Scope::Group(Some(GroupId::generate())), "d");
        let written = write(&atlas.0, vec![change(&of_theirs, Some(3))]).await;
        written.unwrap();

        let both = vec![change(&shared, Some(1)), change(&of_ours, Some(2))];
        write(&orion.0, both).await.unwrap();

        assert_eq!(read(&atlas.0, &of_ours).await, Ok(Some(2)));
        assert_eq!(keys(&orion.0, "").await.unwrap().len(), 2);
        assert_eq!(keys(&atlas.0, "").await.unwrap().len(), 3);
        let refused = |answer: Answer<()>| answer.unwrap_err().reason;
        let read_theirs = read(&orion.0, &of_theirs).await.map(drop);
        assert_eq!(refused(read_theirs), ErrorReason::NotAllowed);
        let half = vec![change(&shared, Some(9)), change(&of_theirs, Some(9))];
        let write_theirs = write(&orion.0, half).await.map(drop);
        assert_eq!(refused(write_theirs), ErrorReason::NotAllowed);
        assert_eq!(read(&orion.0, &shared).await, Ok(Some(1)));
        let missing = read(&orion.0, &of_nobody).await.map(drop);
        assert_eq!(refused(missing), ErrorReason::InvalidRequest);
        let claim = Change {
            expects: Expects::Nothing,
            ..change(&shared, Some(9))
        };
        let taken = write(&orion.0, vec![claim]).await.map(drop);
        assert_eq!(refused(taken), ErrorReason::Changed);
    }

    #[tokio::test]
    async fn a_server_follows_at_most_100_prefixes_and_hears_of_each_record_once() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let mut following = FollowingStore::new(orion.0.clone(), notes());
        for number in 0..100 {
            following.follow(all(&number.to_string())).await.unwrap();
        }

        let one_more = following.follow(all("more")).await;
        assert_eq!(one_more.unwrap_err().reason, ErrorReason::TooLarge);
        following.follow(all("0")).await.unwrap();
        following.unfollow(&all("0"));
        following.follow(all("more")).await.unwrap();

        let place = atlas.0.place().unwrap();
        let from = orion.0.machine().unwrap();
        let question = |count| NewsQuestion {
            app: notes(),
            queries: vec![all(""); count],
            known: None,
        };
        let changes = ["a", "b"].map(|key| change(&at(Scope::Network, key), Some(1)));
        write(&atlas.0, changes.to_vec()).await.unwrap();
        let news = place.store_news(&from, question(100)).await.unwrap();
        assert_eq!(news.records.len(), 2);
        let refused = place.store_news(&from, question(101)).await;
        assert_eq!(refused.unwrap_err().reason, ErrorReason::TooLarge);
    }

    #[tokio::test]
    async fn only_an_id_that_an_app_can_have_names_a_store() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let place = atlas.0.place().unwrap();
        let from = orion.0.machine().unwrap();
        let longest = AppId::new("n".repeat(32));
        let too_long = "n".repeat(33);
        let list = || app::Command::List {
            scope: None,
            prefix: String::new(),
            after: None,
            limit: 1,
        };

        let allowed = place.answer_store(&from, &longest, list());
        allowed.await.unwrap();
        for id in ["", "Notes", "1notes", "no-tes", &too_long] {
            let refused = place.answer_store(&from, &AppId::new(id), list()).await;
            let reason = refused.unwrap_err().reason;
            assert_eq!(reason, ErrorReason::InvalidRequest, "{id}");
        }
    }

    #[tokio::test]
    async fn a_node_catches_up_before_it_refuses_a_group() {
        let [atlas, orion] = atlas_and_orion(Role::ControlPlane).await;
        let machine = orion.0.machine().unwrap();
        for _ in 0..20 {
            let id = GroupId::generate();
            let group = RawJson::of(&no_group(BTreeSet::from([machine.clone()]))).unwrap();
            let place = atlas.0.place().unwrap();
            let changes = [(SettingId::Group(Some(id)), Some(group))];
            let ledger = place.ledger().unwrap();
            let changed = ledger.change_settings(&changes, &[], |_, _| Ok(()));
            changed.await.unwrap();

            let found = read(&orion.0, &at(Scope::Group(Some(id)), "a")).await;

            assert_eq!(found, Ok(None));
        }
    }

    #[tokio::test]
    async fn a_node_that_lost_the_others_says_that_the_store_is_out_of_reach() {
        let [atlas, orion] = atlas_and_orion(Role::ControlPlane).await;
        let willow = open().await;
        atlas_and_another(&atlas.0, &willow.0, "willow", Role::ControlPlane).await;
        let mut following = FollowingStore::new(atlas.0.clone(), notes());
        following.follow(all("")).await.unwrap();
        let duty = at(Scope::Network, "duty/a");
        write(&atlas.0, vec![change(&duty, Some(1))]).await.unwrap();
        let arrived = following.next().await;
        assert!(matches!(&arrived[..], [Event::Record(_)]));

        for other in [&orion, &willow] {
            other.0.0.running.send_replace(None);
        }

        let told = timeout(LONG_ENOUGH, following.next()).await;
        assert_eq!(told.unwrap(), [Event::StoreInReach(false)]);
    }

    #[tokio::test]
    async fn a_worker_hears_of_each_change_that_it_follows() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let group = GroupId::generate();
        set_group(&atlas.0, group, &[&atlas.0, &orion.0]).await;
        let duty = at(Scope::Group(Some(group)), "duty/a");
        let other = at(Scope::Network, "name/a");
        write(&atlas.0, vec![change(&duty, Some(1))]).await.unwrap();
        let mut following = FollowingStore::new(orion.0.clone(), notes());

        let first = following.follow(all("duty/")).await.unwrap();
        assert_eq!(first.len(), 1);
        let both = vec![change(&other, Some(1)), change(&duty, Some(2))];
        write(&atlas.0, both).await.unwrap();
        let Event::Record(record) = following.next().await.remove(0) else {
            panic!("expected the change");
        };
        assert_eq!(record.address, duty);
        assert_eq!(record.value.read::<u64>().unwrap(), 2);

        set_group(&atlas.0, group, &[&atlas.0]).await;
        let version = record.version;
        let address = duty.clone();
        let gone = Event::RecordGone { address, version };
        assert_eq!(following.next().await, [gone]);
        set_group(&atlas.0, group, &[&atlas.0, &orion.0]).await;
        assert_eq!(following.next().await, [Event::Record(record)]);

        let deleted = write(&atlas.0, vec![change(&duty, None)]).await;
        let app::Reply::Written { version } = deleted.unwrap() else {
            panic!("expected a version");
        };
        let gone = Event::RecordGone {
            address: duty,
            version,
        };
        assert_eq!(following.next().await, [gone]);
    }

    #[tokio::test]
    async fn a_deleted_record_that_two_queries_cover_is_gone_once() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let duty = at(Scope::Network, "duty/a");
        write(&atlas.0, vec![change(&duty, Some(1))]).await.unwrap();
        let mut following = FollowingStore::new(orion.0.clone(), notes());
        for prefix in ["", "duty/"] {
            assert_eq!(following.follow(all(prefix)).await.unwrap().len(), 1);
        }

        write(&atlas.0, vec![change(&duty, None)]).await.unwrap();

        let events = following.next().await;
        assert!(matches!(&events[..], [Event::RecordGone { .. }]));
    }

    #[tokio::test]
    async fn a_server_follows_nothing_from_before_in_another_network() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let [duty, name] = ["duty/a", "name/a"].map(|key| at(Scope::Network, key));
        let mut following = FollowingStore::new(orion.0.clone(), notes());
        following.follow(all("duty/")).await.unwrap();
        write(&atlas.0, vec![change(&duty, Some(1))]).await.unwrap();
        following.next().await;

        let leaving = orion.0.begin_to_leave().await.unwrap();
        leaving.leave(Vec::new()).await.unwrap();
        orion.0.create("orion".to_owned()).await.unwrap();
        let other_duty = at(Scope::Network, "duty/b");
        let both = vec![change(&other_duty, Some(2)), change(&name, Some(2))];
        write(&orion.0, both).await.unwrap();

        let found = following.follow(all("name/")).await.unwrap();
        assert_eq!(found.len(), 1);
        let both = vec![change(&other_duty, Some(3)), change(&name, Some(3))];
        write(&orion.0, both).await.unwrap();
        let events = following.next().await;
        assert!(matches!(&events[..], [Event::Record(it)] if it.address == name));
    }

    #[tokio::test]
    async fn a_worker_that_is_cut_off_reads_only_what_it_followed() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let [duty, name] = ["duty/a", "name/a"].map(|key| at(Scope::Network, key));
        let both = vec![change(&duty, Some(1)), change(&name, Some(1))];
        write(&atlas.0, both).await.unwrap();
        let mut following = FollowingStore::new(orion.0.clone(), notes());
        following.follow(all("duty/")).await.unwrap();
        write(&atlas.0, vec![change(&duty, Some(2))]).await.unwrap();
        following.next().await;

        atlas.0.0.running.send_replace(None);

        assert_eq!(following.next().await, [Event::StoreInReach(false)]);
        assert_eq!(read(&orion.0, &duty).await, Ok(Some(2)));
        assert_eq!(keys(&orion.0, "duty/").await.unwrap(), ["duty/a"]);
        let unknown = read(&orion.0, &name).await.unwrap_err();
        assert_eq!(unknown.reason, ErrorReason::Unavailable);
        let written = write(&orion.0, vec![change(&duty, Some(3))]).await;
        assert_eq!(written.unwrap_err().reason, ErrorReason::Unavailable);
        let mut restarted = FollowingStore::new(orion.0.clone(), notes());
        assert_eq!(restarted.next().await, [Event::StoreInReach(false)]);
        assert_eq!(restarted.follow(all("duty/")).await.unwrap().len(), 1);
    }
}

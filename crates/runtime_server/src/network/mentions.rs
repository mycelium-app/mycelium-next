//! Mentions of accounts. A control plane node keeps each one in the ledger before it accepts
//! it, and the ledger's leader has a chat started for it.

use std::sync::Weak;

use runtime_protocol::{
    app::{self, Address, Change as RecordChange, Expects, Scope},
    id::PromptId,
    mentions::Mention,
};

use super::*;
use crate::{
    mentions::{StartForMention, chat_of, content_of, prompt_of},
    own_tools,
};

pub(super) const START_FOR_MENTION: &str = "start_for_mention";
/// One for each mention that was stored.
const ARRIVED: &str = "arrived/";
/// One for each mention whose chat has not started yet, by its account.
const WAITING: &str = "waiting/";
/// One for each account that lost mentions since the last one that was stored.
const LOST: &str = "lost/";
/// Longer than the seven days for which a router repeats a mention.
const REMEMBERED_FOR: Duration = Duration::from_secs(8 * 24 * 60 * 60);
const DELETED_AT_ONCE: usize = 100;
/// With the time that a mention waits for the ones before it.
const STORED_WITHIN: Duration = Duration::from_secs(10);
/// Of one account. New ones are lost above it, so that they do not hold up other accounts.
const MOST_WAITING: usize = 50;
const LONGEST_ID: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
pub struct WaitingMention {
    pub router: McpServerId,
    pub group: GroupId,
    pub content: RawJson,
}

/// Names one mention that waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Waits {
    pub account: McpServerId,
    pub prompt: PromptId,
}

/// What can become of a waiting mention.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outlook {
    /// It is finished without a chat.
    Nothing,
    /// The machines that can start its chat now, the best first. With none it waits.
    Takers(Vec<MachineId>),
}

/// The mentions that this node has to work off, as it last saw them.
#[derive(Default)]
pub struct WaitingMentions {
    place: Weak<Place>,
    seen: Option<u64>,
    mentions: BTreeMap<Waits, Waiting>,
}

struct Waiting {
    version: u64,
    router: McpServerId,
    group: GroupId,
    /// Whether its chat was ever there. If that is gone, a person deleted it.
    had_chat: bool,
}

impl WaitingMentions {
    fn take_in(&mut self, news: runtime_ledger::News) {
        if news.is_everything {
            let left = news.records.iter().map(|record| &record.address);
            let left: BTreeSet<_> = left.filter_map(waits_at).collect();
            self.mentions.retain(|waits, _| left.contains(waits));
        }

        for (address, _) in &news.gone {
            if let Some(waits) = waits_at(address) {
                self.mentions.remove(&waits);
            }
        }

        for record in &news.records {
            let read = record.value.read::<WaitingMention>().ok();
            if let Some((waits, mention)) = waits_at(&record.address).zip(read) {
                self.mentions.entry(waits).or_insert(Waiting {
                    version: record.version,
                    router: mention.router,
                    group: mention.group,
                    had_chat: false,
                });
            }
        }

        self.seen = Some(news.at);
    }
}

impl Network {
    /// What can become of each waiting mention, the oldest first. None if this machine does
    /// not lead the control plane.
    pub fn outlooks(&self, waiting: &mut WaitingMentions) -> Answer<Vec<(Waits, Outlook)>> {
        let place = self.place().ok().filter(|place| place.leads());
        let Some(place) = place else {
            *waiting = WaitingMentions::default();
            return Ok(Vec::new());
        };
        if !waiting.place.ptr_eq(&Arc::downgrade(&place)) {
            *waiting = WaitingMentions {
                place: Arc::downgrade(&place),
                ..WaitingMentions::default()
            };
        }

        place.outlooks(waiting)
    }

    /// `None` once its chat has started, or never will.
    pub fn waiting_mention(&self, waits: Waits) -> Answer<Option<WaitingMention>> {
        let place = self.place()?;
        let record = place.ledger()?.record(&own_tools::id(), &waiting_at(waits));
        let Some(record) = record.map_err(not_changed)? else {
            return Ok(None);
        };
        let waiting = record.value.read();
        waiting
            .map(Some)
            .map_err(|_| internal("The message could not be read"))
    }

    /// Resolves once a mention, a setting or a machine may be new since this call.
    pub fn follow_mentions(&self) -> impl Future<Output = ()> + Send + use<> {
        let mut heard = self.0.routing.follow();
        let mut own = self.0.routing.follow_own();
        let mut settings = self.follow_settings();
        let mut links = self.follow_links();
        let place = self.place().ok();
        let ledger = place.as_ref().and_then(|place| place.ledger.as_ref());
        let mut records = ledger.map(|ledger| ledger.record_changes(own_tools::id()));
        async move {
            let recorded = async {
                let Some(records) = &mut records else {
                    return pending().await;
                };
                if !records.next().await {
                    pending().await
                }
            };
            tokio::select! {
                () = recorded => {}
                _ = heard.changed() => {}
                _ = own.changed() => {}
                _ = settings.changed() => {}
                _ = links.changed() => {}
            }
        }
    }

    /// Has another machine start the chat of a mention.
    pub async fn start_for_mention(
        &self,
        machine: &MachineId,
        start: &StartForMention,
    ) -> Answer<()> {
        let place = self.place()?;
        let asked = ask(&place.mesh, machine, START_FOR_MENTION, start);
        let answer = timeout(PASSED_ON_WITHIN, asked).await.ok().flatten();
        answer.unwrap_or_else(|| Err(no_answer_from(&place.name_of(machine))))
    }

    /// These mentions have their chats, or never will.
    pub async fn finish_mentions(&self, mentions: &[Waits]) -> Answer<()> {
        let place = self.place()?;
        let deletions = mentions.iter().map(|waits| deletion(waiting_at(*waits)));
        let deletions: Vec<_> = deletions.collect();
        for deletions in deletions.chunks(DELETED_AT_ONCE) {
            place.write_own_records(deletions).await?;
        }

        Ok(())
    }

    /// Tells those who follow the servers when what an account says about its lost mentions is
    /// no longer what was `told`.
    pub fn tell_of_lost_mentions(&self, told: &mut BTreeMap<McpServerId, String>) {
        let lost = self.place().and_then(|place| place.lost_mentions());
        let lost = lost.unwrap_or_default();
        if *told != lost {
            *told = lost;
            self.0.routing.server_changed();
        }
    }

    /// Forgets the mentions that cannot arrive again at `now`. Does nothing on a machine that
    /// does not lead the control plane.
    pub async fn forget_old_mentions(&self, now: Timestamp) -> Answer<()> {
        let place = self.place().ok().filter(|place| place.leads());
        let Some(place) = place else {
            return Ok(());
        };
        let waiting = place.own_records(WAITING)?;
        let waiting = waiting
            .iter()
            .filter_map(|record| waits_at(&record.address));
        let waiting: BTreeSet<_> = waiting.map(|waits| waits.prompt).collect();
        let remembered_for = REMEMBERED_FOR.as_millis() as u64;
        let old = place.own_records(ARRIVED)?.into_iter().filter(|record| {
            let prompt = record.address.key.strip_prefix(ARRIVED);
            let prompt = prompt.and_then(|prompt| prompt.parse::<PromptId>().ok());
            let is_waiting = prompt.is_some_and(|prompt| waiting.contains(&prompt));
            let arrived = record.value.read::<Timestamp>();
            !is_waiting && arrived.is_ok_and(|arrived| arrived.0 + remembered_for < now.0)
        });
        let deletions: Vec<_> = old.map(|record| deletion(record.address)).collect();
        for deletions in deletions.chunks(DELETED_AT_ONCE) {
            place.write_own_records(deletions).await?;
        }

        Ok(())
    }
}

/// Whether this router is among the settings with its mentions on.
fn takes_mentions(facts: &Facts, router: McpServerId) -> bool {
    let setting = facts.settings.get(&SettingId::McpServer(router));
    let setting = setting.and_then(|setting| setting.read::<settings::McpServer>().ok());
    matches!(
        setting.map(|setting| setting.kind),
        Some(settings::McpServerKind::Http { mentions: true, .. })
    )
}

impl Place {
    /// Once this returns, the mention starts its chat, also after a crash. A repeat changes
    /// nothing. One that starts nothing is stored nowhere. One of an account of which too many
    /// wait is lost, and only counted.
    pub(super) async fn store_mention(&self, router: McpServerId, mention: &Mention) -> Answer<()> {
        let facts = self.facts()?;
        let group = SettingId::Group(Some(mention.group));
        if mention.author.bot
            || !takes_mentions(&facts, router)
            || !facts.settings.contains_key(&group)
        {
            return Ok(());
        }

        let account = accounts::kept_of(&facts, router)
            .and_then(|mut kept| kept.accounts.remove(&mention.account));
        let account = account.filter(|_| mention.id.chars().count() <= LONGEST_ID);
        let Some(account) = account else {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "The router has no such account, or the ID of the mention is too long",
            ));
        };
        let storing = self.store_or_count(router, mention, &account.name);
        let storing = timeout(STORED_WITHIN, storing);
        storing.await.unwrap_or_else(|_| {
            Err(refusal(
                ErrorReason::Unavailable,
                "The control plane did not store it in time",
            ))
        })
    }

    async fn store_or_count(
        &self,
        router: McpServerId,
        mention: &Mention,
        account: &str,
    ) -> Answer<()> {
        let prompt = prompt_of(router, mention);
        let arrived = network_address(format!("{ARRIVED}{prompt}"));
        let lost = network_address(format!("{LOST}{}", mention.account));
        let _storing = self.storing_mentions.lock().await;
        let ledger = self.ledger()?;
        let known = ledger.record(&own_tools::id(), &arrived);
        if known.map_err(not_changed)?.is_some() {
            return Ok(());
        }

        let before = ledger.record(&own_tools::id(), &lost);
        let before = before.map_err(not_changed)?;
        let waiting = self.own_records(&format!("{WAITING}{}/", mention.account))?;
        if waiting.len() >= MOST_WAITING {
            let before = before.and_then(|record| record.value.read::<u64>().ok());
            let now_lost = before.unwrap_or_default() + 1;
            let change = RecordChange {
                address: lost,
                value: Some(json(&now_lost)?),
                expects: Expects::Anything,
            };
            return self.write_own_records(&[change]).await;
        }

        let waits = WaitingMention {
            router,
            group: mention.group,
            content: content_of(mention, account)?,
        };
        let waiting = Waits {
            account: mention.account,
            prompt,
        };
        let mut changes = vec![
            RecordChange {
                address: arrived,
                value: Some(json(&now())?),
                expects: Expects::Nothing,
            },
            RecordChange {
                address: waiting_at(waiting),
                value: Some(json(&waits)?),
                expects: Expects::Nothing,
            },
        ];
        if before.is_some() {
            changes.push(deletion(lost));
        }

        match self.write_own_records(&changes).await {
            Err(error) if error.reason == ErrorReason::Changed => Ok(()),
            written => written,
        }
    }

    /// What a person has to know about the accounts of which new mentions are lost, or were
    /// since the last one that was stored.
    pub(super) fn lost_mentions(&self) -> Answer<BTreeMap<McpServerId, String>> {
        let lost = self.own_records(LOST)?.into_iter().filter_map(|record| {
            let account = record.address.key.strip_prefix(LOST)?.parse().ok()?;
            Some((account, record.value.read::<u64>().ok()?))
        });
        let lost: BTreeMap<McpServerId, u64> = lost.collect();
        let mut waiting: BTreeMap<McpServerId, usize> = BTreeMap::new();
        for record in self.own_records(WAITING)? {
            if let Some(waits) = waits_at(&record.address) {
                *waiting.entry(waits.account).or_default() += 1;
            }
        }

        waiting.retain(|_, count| *count >= MOST_WAITING);
        let accounts: BTreeSet<_> = waiting.keys().chain(lost.keys()).copied().collect();
        let texts = accounts
            .into_iter()
            .map(|account| (account, about_lost(lost.get(&account).copied())));
        Ok(texts.collect())
    }

    fn outlooks(&self, waiting: &mut WaitingMentions) -> Answer<Vec<(Waits, Outlook)>> {
        let facts = self.facts()?;
        let scopes = BTreeSet::from([Scope::Network]);
        let news = self
            .ledger()?
            .records_since(&own_tools::id(), &scopes, WAITING, waiting.seen);
        waiting.take_in(news.map_err(not_changed)?);
        let mut oldest_first: Vec<_> = waiting.mentions.iter_mut().collect();
        oldest_first.sort_by_key(|(_, mention)| mention.version);
        let rules = rules(&facts.settings);
        let outlooks = oldest_first.into_iter().map(|(waits, mention)| {
            let chat = chat_of(waits.prompt);
            if let Some(chat) = facts.chats.get(&chat) {
                mention.had_chat = true;
                return (*waits, self.takers(vec![chat.owner.clone()]));
            }

            let group = SettingId::Group(Some(mention.group));
            if mention.had_chat
                || facts.deleted_chats.contains_key(&chat)
                || !takes_mentions(&facts, mention.router)
                || !facts.settings.contains_key(&group)
            {
                return (*waits, Outlook::Nothing);
            }

            let hosts = rules.hosts(Some(mention.group), None, Move::ByPerson);
            let mut hosts = hosts.unwrap_or_default();
            hosts.sort_by_cached_key(|host| {
                let owned = facts.chats.values().filter(|chat| chat.owner == *host);
                owned.count()
            });
            (*waits, self.takers(hosts))
        });
        Ok(outlooks.collect())
    }

    /// Those of these machines that are online.
    fn takers(&self, mut machines: Vec<MachineId>) -> Outlook {
        let links = self.mesh.links().borrow().clone();
        machines.retain(|machine| machine == self.mesh.machine() || links.contains_key(machine));
        Outlook::Takers(machines)
    }

    fn own_records(&self, prefix: &str) -> Answer<Vec<app::Record>> {
        let scopes = BTreeSet::from([Scope::Network]);
        let found = self
            .ledger()?
            .records_since(&own_tools::id(), &scopes, prefix, None);
        Ok(found.map_err(not_changed)?.records)
    }

    async fn write_own_records(&self, changes: &[RecordChange]) -> Answer<()> {
        let (ledger, store) = (self.ledger()?, own_tools::id());
        let written = ledger.write_own_records(&store, changes);
        written.await.map(drop).map_err(not_changed)
    }
}

fn network_address(key: String) -> Address {
    Address {
        scope: Scope::Network,
        key,
    }
}

fn waiting_at(waits: Waits) -> Address {
    let Waits { account, prompt } = waits;
    network_address(format!("{WAITING}{account}/{prompt}"))
}

fn waits_at(address: &Address) -> Option<Waits> {
    let (account, prompt) = address.key.strip_prefix(WAITING)?.split_once('/')?;
    Some(Waits {
        account: account.parse().ok()?,
        prompt: prompt.parse().ok()?,
    })
}

fn about_lost(count: Option<u64>) -> String {
    let Some(count) = count else {
        return format!(
            "{MOST_WAITING} messages still wait for a machine of their group, and new ones are lost until there is room. Turn one of its machines on"
        );
    };

    let mentions = if count == 1 { "mention" } else { "mentions" };

    format!("{count} {mentions} started no chat, because {MOST_WAITING} were already waiting.")
}

fn deletion(address: Address) -> RecordChange {
    RecordChange {
        address,
        value: None,
        expects: Expects::Anything,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        accounts::tests::{add_router, record, set_router},
        tools::tests::{LONG_ENOUGH, atlas_and_orion, open, two_nodes},
        *,
    };
    use crate::mentions::tests::mention;

    async fn group_of(network: &Network, machines: BTreeSet<MachineId>) -> GroupId {
        let id = GroupId::generate();
        let group = Group {
            name: "Work".to_owned(),
            ..no_group(machines)
        };
        let changes = vec![(SettingId::Group(Some(id)), Some(json(&group).unwrap()))];
        network.change_settings(changes, Vec::new()).await.unwrap();
        id
    }

    /// A router with mentions on, one account of it and a group on no machine, so that
    /// mentions wait.
    async fn set_up(network: &Network) -> (McpServerId, McpServerId, GroupId) {
        let router = add_router(network, true).await;
        let account = McpServerId::generate();
        record(network, router, &[account]).await;
        let group = group_of(network, BTreeSet::new()).await;
        (router, account, group)
    }

    async fn network() -> (Network, tempfile::TempDir) {
        let (network, folder) = open().await;
        network.create("atlas".to_owned()).await.unwrap();
        (network, folder)
    }

    async fn store(network: &Network, router: McpServerId, mention: &Mention) -> Answer<()> {
        let place = network.place().unwrap();
        place.store_mention(router, mention).await
    }

    fn count(network: &Network, prefix: &str) -> usize {
        let place = network.place().unwrap();
        place.own_records(prefix).unwrap().len()
    }

    fn outlooks(network: &Network, seen: &mut WaitingMentions) -> Vec<Outlook> {
        let outlooks = network.outlooks(seen).unwrap();
        outlooks.into_iter().map(|(_, outlook)| outlook).collect()
    }

    #[tokio::test]
    async fn a_mention_that_arrives_at_two_nodes_at_once_waits_once() {
        let ([atlas, orion], _server) = two_nodes().await;
        let (router, account, group) = set_up(&atlas.0).await;
        let there = orion.0.place().unwrap();
        let arrived = async {
            loop {
                let facts = there.facts().unwrap();
                if facts.settings.contains_key(&SettingId::Group(Some(group))) {
                    return;
                }

                tokio::task::yield_now().await;
            }
        };
        timeout(LONG_ENOUGH, arrived).await.unwrap();
        let mention = mention(account, group, "beans?");

        let (one, other) = tokio::join!(
            store(&atlas.0, router, &mention),
            store(&orion.0, router, &mention)
        );

        one.and(other).unwrap();
        assert_eq!(count(&atlas.0, WAITING), 1);
    }

    #[tokio::test]
    async fn a_mention_from_a_bot_or_for_an_unknown_group_is_stored_nowhere() {
        let (network, _folder) = network().await;
        let (router, account, group) = set_up(&network).await;
        let mut from_bot = mention(account, group, "beep");
        from_bot.author.bot = true;
        let without_group = mention(account, GroupId::generate(), "beans?");

        store(&network, router, &from_bot).await.unwrap();
        store(&network, router, &without_group).await.unwrap();

        assert_eq!(count(&network, ""), 0);
    }

    #[tokio::test]
    async fn switching_mentions_off_finishes_what_waits_for_good() {
        let (network, _folder) = network().await;
        let (router, account, group) = set_up(&network).await;
        store(&network, router, &mention(account, group, "beans?"))
            .await
            .unwrap();
        let mut seen = WaitingMentions::default();
        assert_eq!(outlooks(&network, &mut seen), [Outlook::Takers(Vec::new())]);

        set_router(&network, router, false).await;
        let waits = network.outlooks(&mut seen).unwrap();
        assert_eq!(waits[0].1, Outlook::Nothing);
        network.finish_mentions(&[waits[0].0]).await.unwrap();
        set_router(&network, router, true).await;

        assert_eq!(outlooks(&network, &mut seen), []);
    }

    #[tokio::test]
    async fn a_mention_whose_group_was_deleted_starts_nothing() {
        let (network, _folder) = network().await;
        let (router, account, group) = set_up(&network).await;
        store(&network, router, &mention(account, group, "beans?"))
            .await
            .unwrap();

        let deleted = vec![(SettingId::Group(Some(group)), None)];
        network.change_settings(deleted, Vec::new()).await.unwrap();

        let mut seen = WaitingMentions::default();
        assert_eq!(outlooks(&network, &mut seen), [Outlook::Nothing]);
    }

    #[tokio::test]
    async fn an_account_with_too_many_waiting_mentions_does_not_stop_another() {
        let (network, _folder) = network().await;
        let (router, full, group) = set_up(&network).await;
        let other = McpServerId::generate();
        record(&network, router, &[full, other]).await;
        for number in 0..MOST_WAITING + 3 {
            let mention = mention(full, group, &number.to_string());
            store(&network, router, &mention).await.unwrap();
        }

        store(&network, router, &mention(other, group, "beans?"))
            .await
            .unwrap();

        assert_eq!(count(&network, WAITING), MOST_WAITING + 1);
        let mut lost = network.place().unwrap().lost_mentions().unwrap();
        let about = lost.remove(&full).unwrap();
        assert_eq!(
            about,
            "3 mentions started no chat, because 50 were already waiting."
        );
        assert_eq!(lost, BTreeMap::new());
    }

    #[tokio::test]
    async fn a_mention_is_forgotten_after_8_days_and_never_while_it_waits() {
        let (network, _folder) = network().await;
        let (router, account, group) = set_up(&network).await;
        let [waits, finished] = ["waits", "finished"].map(|text| mention(account, group, text));
        for mention in [&waits, &finished] {
            store(&network, router, mention).await.unwrap();
        }

        let done = Waits {
            account,
            prompt: prompt_of(router, &finished),
        };
        network.finish_mentions(&[done]).await.unwrap();
        let day = 24 * 60 * 60 * 1000;

        let in_a_week = Timestamp(now().0 + 7 * day);
        network.forget_old_mentions(in_a_week).await.unwrap();
        assert_eq!(count(&network, ARRIVED), 2);

        let later = Timestamp(now().0 + 9 * day);
        network.forget_old_mentions(later).await.unwrap();
        assert_eq!(count(&network, ARRIVED), 1);
        assert_eq!(count(&network, WAITING), 1);
    }

    #[tokio::test]
    async fn no_other_machine_reads_or_changes_the_waiting_mentions() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let from = orion.0.machine().unwrap();
        let place = atlas.0.place().unwrap();
        let list = app::Command::List {
            scope: None,
            prefix: String::new(),
            after: None,
            limit: 10,
        };

        let refused = place
            .answer_store(&from, &own_tools::id(), list, None)
            .await;

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
    }

    #[test]
    fn one_lost_mention_uses_the_singular() {
        assert_eq!(
            about_lost(Some(1)),
            "1 mention started no chat, because 50 were already waiting."
        );
    }
}

use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    app::{Address, Change, Record, Scope},
    id::{ChatId, GroupId, PromptId, Timestamp},
    raw::RawJson,
};
use serde::de::DeserializeOwned;

use crate::{
    agent::{Agent, Duty},
    history::{Event, Gone, Outcome, Round},
    id::{AgentId, EventId, MessageId, TalkId},
    key::Key,
    settings::{GroupChoices, Limits},
    talk::{Message, Talk},
    time::HOUR,
};

/// As many as the shortest timer gives, and some for what else happens.
const MOST_ROUNDS_AN_HOUR: usize = 20;

/// A record as it was last read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept<T> {
    pub scope: Scope,
    pub version: u64,
    pub value: T,
    /// The value byte for byte, with what only a newer version knows.
    pub written: RawJson,
}

impl<T> Kept<T> {
    /// `None` is No Group.
    pub fn group(&self) -> Option<GroupId> {
        match self.scope {
            Scope::Group(group) => group,
            Scope::Network => None,
        }
    }
}

type Shelf<K, T> = BTreeMap<K, Kept<T>>;

/// Every record of Swarm that this machine may read.
///
/// A record that this version cannot read is left out, and a change to it is
/// refused by the store, so it is never written over. [`Book::is_unreadable`]
/// names it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Book {
    pub agents: Shelf<AgentId, Agent>,
    pub instructions: Shelf<AgentId, String>,
    pub rounds: BTreeMap<AgentId, Shelf<PromptId, Round>>,
    pub talks: Shelf<TalkId, Talk>,
    pub messages: BTreeMap<TalkId, Shelf<MessageId, Message>>,
    pub events: Shelf<EventId, Event>,
    pub gone: Shelf<AgentId, Gone>,
    groups: Shelf<Option<GroupId>, GroupChoices>,
    limits: Shelf<(), Limits>,
    unreadable: BTreeSet<Key>,
}

impl Book {
    /// Takes in what the store reported. An older version changes nothing.
    pub fn put(&mut self, record: &Record) {
        let Ok(key) = record.address.key.parse::<Key>() else {
            return;
        };

        let is_readable = match (key, record.address.scope) {
            (Key::Agent(agent), _) => keep(&mut self.agents, agent, record),
            (Key::Instructions(agent), _) => keep(&mut self.instructions, agent, record),
            (Key::Round(agent, prompt), _) => {
                keep(self.rounds.entry(agent).or_default(), prompt, record)
            }
            (Key::Talk(talk), _) => keep(&mut self.talks, talk, record),
            (Key::Message(talk, message), _) => {
                keep(self.messages.entry(talk).or_default(), message, record)
            }
            (Key::Event(event), _) => keep(&mut self.events, event, record),
            (Key::Gone(agent), _) => keep(&mut self.gone, agent, record),
            (Key::Group, Scope::Group(group)) => keep(&mut self.groups, group, record),
            (Key::Limits, Scope::Network) => keep(&mut self.limits, (), record),
            (Key::Group, Scope::Network) | (Key::Limits, Scope::Group(_)) => true,
        };
        if is_readable {
            self.unreadable.remove(&key);
        } else {
            self.unreadable.insert(key);
        }
    }

    pub fn remove(&mut self, address: &Address) {
        let Ok(key) = address.key.parse::<Key>() else {
            return;
        };

        self.unreadable.remove(&key);
        match (key, address.scope) {
            (Key::Agent(agent), scope) => take(&mut self.agents, &agent, scope),
            (Key::Instructions(agent), scope) => take(&mut self.instructions, &agent, scope),
            (Key::Round(agent, prompt), scope) => {
                if let Some(rounds) = self.rounds.get_mut(&agent) {
                    take(rounds, &prompt, scope);
                }
            }
            (Key::Talk(talk), scope) => take(&mut self.talks, &talk, scope),
            (Key::Message(talk, message), scope) => {
                if let Some(messages) = self.messages.get_mut(&talk) {
                    take(messages, &message, scope);
                }
            }
            (Key::Event(event), scope) => take(&mut self.events, &event, scope),
            (Key::Gone(agent), scope) => take(&mut self.gone, &agent, scope),
            (Key::Group, Scope::Group(group)) => {
                self.groups.remove(&group);
            }
            (Key::Limits, Scope::Network) => {
                self.limits.clear();
            }
            (Key::Group, Scope::Network) | (Key::Limits, Scope::Group(_)) => {}
        }
    }

    /// Takes in changes that were written, or that are expected to be.
    pub fn apply(&mut self, changes: &[Change], version: u64) {
        let (gone, kept): (Vec<_>, Vec<_>) =
            changes.iter().partition(|change| change.value.is_none());
        for change in gone {
            self.remove(&change.address);
        }

        for change in kept {
            if let Some(value) = change.value.clone() {
                self.put(&Record {
                    address: change.address.clone(),
                    value,
                    version,
                });
            }
        }
    }

    /// Every record, as the store has it.
    pub fn records(&self) -> Vec<Record> {
        let mut records = Vec::new();
        records.extend(all(&self.limits, |()| Key::Limits));
        records.extend(all(&self.groups, |_| Key::Group));
        records.extend(all(&self.agents, Key::Agent));
        records.extend(all(&self.gone, Key::Gone));
        records.extend(all(&self.instructions, Key::Instructions));
        records.extend(all(&self.talks, Key::Talk));
        for (talk, messages) in &self.messages {
            records.extend(all(messages, |message| Key::Message(*talk, message)));
        }

        for (agent, rounds) in &self.rounds {
            records.extend(all(rounds, |prompt| Key::Round(*agent, prompt)));
        }

        records.extend(all(&self.events, Key::Event));
        records
    }

    /// The version of a record, if there is one that this version can read.
    pub fn version(&self, address: &Address) -> Option<u64> {
        self.stored(address).map(|(version, _)| version)
    }

    /// The version of a record and the record byte for byte.
    pub(crate) fn stored(&self, address: &Address) -> Option<(u64, &RawJson)> {
        let key = address.key.parse::<Key>().ok()?;
        let scope = address.scope;
        match key {
            Key::Agent(agent) => stored(&self.agents, &agent, scope),
            Key::Instructions(agent) => stored(&self.instructions, &agent, scope),
            Key::Round(agent, prompt) => stored(self.rounds.get(&agent)?, &prompt, scope),
            Key::Talk(talk) => stored(&self.talks, &talk, scope),
            Key::Message(talk, message) => stored(self.messages.get(&talk)?, &message, scope),
            Key::Event(event) => stored(&self.events, &event, scope),
            Key::Gone(agent) => stored(&self.gone, &agent, scope),
            Key::Group => match scope {
                Scope::Group(group) => stored(&self.groups, &group, scope),
                Scope::Network => None,
            },
            Key::Limits => stored(&self.limits, &(), scope),
        }
    }

    /// Whether the record is there, in a form that this version does not know.
    pub fn is_unreadable(&self, key: Key) -> bool {
        self.unreadable.contains(&key)
    }

    pub fn agent(&self, agent: AgentId) -> Option<&Agent> {
        self.agents.get(&agent).map(|kept| &kept.value)
    }

    pub fn instructions(&self, agent: AgentId) -> &str {
        self.instructions
            .get(&agent)
            .map_or("", |kept| kept.value.as_str())
    }

    pub fn group_of(&self, agent: AgentId) -> Option<Option<GroupId>> {
        self.agents.get(&agent).map(Kept::group)
    }

    /// The agent whose rounds are in this chat now.
    pub fn agent_of(&self, chat: ChatId) -> Option<AgentId> {
        let mut agents = self.agents.iter();
        agents
            .find(|(_, kept)| kept.value.chat == chat)
            .map(|(agent, _)| *agent)
    }

    /// Whether an agent has or had its rounds in this chat.
    pub fn is_of_an_agent(&self, chat: ChatId) -> bool {
        let mut agents = self.agents.values().map(|kept| &kept.value);
        let mut gone = self.gone.values();
        agents.any(|agent| agent.chat == chat || agent.old_chats.contains(&chat))
            || gone.any(|kept| kept.value.chats.contains(&chat))
    }

    /// Whether the agent has to go on in a new chat with this duty in this group.
    pub fn needs_new_chat(&self, agent: AgentId, duty: &Duty, group: Option<GroupId>) -> bool {
        let kept = self.agents.get(&agent);
        kept.is_some_and(|kept| kept.group() != group || kept.value.duty.folder() != duty.folder())
    }

    /// When an agent that had too many rounds within an hour gets the next one.
    /// Otherwise two agents that answer each other would never rest.
    pub fn rests_until(&self, agent: AgentId, now: Timestamp) -> Option<Timestamp> {
        let rounds = self.rounds.get(&agent)?.values();
        let mut ends: Vec<Timestamp> = rounds
            .map(|kept| Timestamp(kept.value.ended_at.0 + HOUR))
            .filter(|end| *end > now)
            .collect();
        ends.sort_unstable();
        let first_that_counts = ends.len().checked_sub(MOST_ROUNDS_AN_HOUR)?;
        ends.get(first_that_counts).copied()
    }

    /// Whether the agent program said in its last round how many tokens it used. If
    /// not, no token limit can be checked. A round that was stopped or failed may
    /// have ended before it could say.
    pub fn reports_tokens(&self, agent: AgentId) -> bool {
        let rounds = self.rounds.get(&agent).into_iter().flatten();
        let could_say = rounds.map(|(_, kept)| &kept.value).filter(|round| {
            let has_ended_well = matches!(round.outcome, Outcome::Done | Outcome::NothingToDo);
            round.tokens.is_some() || has_ended_well
        });
        let last = could_say.max_by_key(|round| round.ended_at);
        last.is_none_or(|round| round.tokens.is_some())
    }

    /// The name of an agent, also of one that was deleted.
    pub fn name(&self, agent: AgentId) -> Option<&str> {
        let gone = || self.gone.get(&agent).map(|kept| kept.value.name.as_str());
        self.agent(agent)
            .map(|agent| agent.name.as_str())
            .or_else(gone)
    }

    pub fn talk(&self, talk: TalkId) -> Option<&Talk> {
        self.talks.get(&talk).map(|kept| &kept.value)
    }

    /// The agents that are not archived, oldest first.
    pub fn active(&self) -> impl Iterator<Item = (AgentId, &Kept<Agent>)> {
        let agents = self.agents.iter().map(|(id, kept)| (*id, kept));
        agents.filter(|(_, kept)| !kept.value.is_archived())
    }

    /// The agents that this one started itself and that are not archived, oldest
    /// first.
    pub fn started_by(&self, agent: AgentId) -> Vec<AgentId> {
        self.active()
            .filter(|(_, kept)| kept.value.started_by == Some(agent))
            .map(|(child, _)| child)
            .collect()
    }

    /// The agents that this one started, and those that they started, also archived
    /// ones.
    pub fn all_started_by(&self, agent: AgentId) -> BTreeSet<AgentId> {
        let mut found = BTreeSet::new();
        let mut open = vec![agent];
        while let Some(next) = open.pop() {
            for (child, kept) in &self.agents {
                let is_child = kept.value.started_by == Some(next) && *child != agent;
                if is_child && found.insert(*child) {
                    open.push(*child);
                }
            }
        }

        found
    }

    /// The agents that are stopped or archived with this one: itself and all that
    /// came from it, without those that are archived.
    pub fn with_all_it_started(&self, agent: AgentId) -> BTreeSet<AgentId> {
        let mut agents = self.all_started_by(agent);
        agents.insert(agent);
        agents.retain(|id| self.agent(*id).is_some_and(|agent| !agent.is_archived()));
        agents
    }

    pub fn choices(&self, group: Option<GroupId>) -> GroupChoices {
        let kept = self.groups.get(&group);
        kept.map(|kept| kept.value.clone()).unwrap_or_default()
    }

    /// Whether agents of the two groups may talk with each other.
    pub fn may_talk(&self, one: Option<GroupId>, other: Option<GroupId>) -> bool {
        one == other
            || self.choices(one).talks_with.contains(&other)
            || self.choices(other).talks_with.contains(&one)
    }

    pub fn limits(&self) -> Limits {
        self.limits
            .get(&())
            .map_or_else(Limits::default, |kept| kept.value)
    }

    /// The tokens that all agents used today, in UTC, as far as they say.
    pub fn used_on(&self, now: Timestamp) -> u64 {
        let agents = self.agents.values().map(|kept| kept.value.used.on(now));
        let gone = self.gone.values().map(|kept| kept.value.used.on(now));
        agents.chain(gone).fold(0, u64::saturating_add)
    }

    pub fn may_use_more(&self, now: Timestamp) -> bool {
        self.used_on(now) < self.limits().tokens_a_day
    }
}

/// Whether this version can read the record.
fn keep<K: Ord, T: DeserializeOwned>(shelf: &mut Shelf<K, T>, key: K, record: &Record) -> bool {
    let is_older = shelf
        .get(&key)
        .is_some_and(|kept| kept.version > record.version);
    if is_older {
        return true;
    }

    match RawJson::read(&record.value) {
        Ok(value) => {
            let kept = Kept {
                scope: record.address.scope,
                version: record.version,
                value,
                written: record.value.clone(),
            };
            shelf.insert(key, kept);
            true
        }
        Err(_) => {
            shelf.remove(&key);
            false
        }
    }
}

fn all<K: Copy, T>(shelf: &Shelf<K, T>, key: impl Fn(K) -> Key) -> impl Iterator<Item = Record> {
    shelf.iter().map(move |(id, kept)| Record {
        address: Address {
            scope: kept.scope,
            key: key(*id).to_string(),
        },
        value: kept.written.clone(),
        version: kept.version,
    })
}

fn take<K: Ord, T>(shelf: &mut Shelf<K, T>, key: &K, scope: Scope) {
    let is_there = shelf.get(key).is_some_and(|kept| kept.scope == scope);
    if is_there {
        shelf.remove(key);
    }
}

fn stored<'a, K: Ord, T>(
    shelf: &'a Shelf<K, T>,
    key: &K,
    scope: Scope,
) -> Option<(u64, &'a RawJson)> {
    shelf
        .get(key)
        .filter(|kept| kept.scope == scope)
        .map(|kept| (kept.version, &kept.written))
}

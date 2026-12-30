use std::collections::BTreeMap;

use runtime_protocol::{
    app::{Address, Change, Expects, Scope},
    raw::RawJson,
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{agent::Agent, book::Book, id::AgentId, key::Key};

/// Changes to a [`Book`] that are to be written together. Each expects the
/// version that the book has, so nothing is written if another machine was first.
pub struct Draft<'a> {
    book: &'a Book,
    agents: BTreeMap<AgentId, (Scope, Agent)>,
    changes: BTreeMap<Address, Option<RawJson>>,
}

impl<'a> Draft<'a> {
    pub fn new(book: &'a Book) -> Self {
        Self {
            book,
            agents: BTreeMap::new(),
            changes: BTreeMap::new(),
        }
    }

    pub fn book(&self) -> &'a Book {
        self.book
    }

    /// An agent to change. `None` if there is no such agent.
    pub fn agent(&mut self, agent: AgentId) -> Option<&mut Agent> {
        if !self.agents.contains_key(&agent) {
            let kept = self.book.agents.get(&agent)?;
            self.agents.insert(agent, (kept.scope, kept.value.clone()));
        }

        self.agents.get_mut(&agent).map(|(_, agent)| agent)
    }

    /// Adds an agent, or moves it to another scope.
    pub fn put_agent(&mut self, scope: Scope, id: AgentId, agent: Agent) {
        let before = self.book.agents.get(&id).map(|kept| kept.scope);
        if let Some(before) = before.filter(|before| *before != scope) {
            self.remove(before, Key::Agent(id));
        }

        self.agents.insert(id, (scope, agent));
    }

    /// What a newer version added to the record stays in it.
    pub fn put<T: Serialize + DeserializeOwned>(&mut self, scope: Scope, key: Key, value: &T) {
        let address = address(scope, key);
        let before = self.book.stored(&address).map(|(_, before)| before);
        self.changes.insert(address, Some(changed(value, before)));
    }

    pub fn remove(&mut self, scope: Scope, key: Key) {
        if let Key::Agent(agent) = key {
            self.agents.remove(&agent);
        }

        self.changes.insert(address(scope, key), None);
    }

    /// An agent that is as it was is not written.
    pub fn finish(mut self) -> Vec<Change> {
        for (id, (scope, agent)) in std::mem::take(&mut self.agents) {
            let before = self.book.agents.get(&id);
            let is_same = before.is_some_and(|kept| kept.scope == scope && kept.value == agent);
            if !is_same {
                let value = changed(&agent, before.map(|kept| &kept.written));
                self.changes
                    .insert(address(scope, Key::Agent(id)), Some(value));
            }
        }

        let changes = self.changes.into_iter();
        changes
            .map(|(address, value)| {
                let version = self.book.version(&address);
                Change {
                    expects: version.map_or(Expects::Nothing, Expects::Version),
                    address,
                    value,
                }
            })
            .collect()
    }
}

fn changed<T: Serialize + DeserializeOwned>(value: &T, before: Option<&RawJson>) -> RawJson {
    let value = match before {
        Some(before) => RawJson::keeping_unknown(value, before),
        None => RawJson::of(value),
    };
    value.expect("a record is plain JSON")
}

fn address(scope: Scope, key: Key) -> Address {
    Address {
        scope,
        key: key.to_string(),
    }
}

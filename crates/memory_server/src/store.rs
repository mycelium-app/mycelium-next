use std::collections::BTreeMap;

use memory_protocol::{
    access::Access,
    connected::{AppKey, ConnectedApp},
    memory::{Memory, Place, Question, Tidied},
    message::{Everything, Update},
};
use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    raw::RawJson,
};
use serde::Serialize;

use crate::index::Index;

/// Runtime takes 100 changes and 256 KiB in one write.
const MOST_CHANGES: usize = 100;
const MOST_BYTES: usize = 240 * 1024;
/// Runtime takes 20,000 records and 16 MiB of one app. What is above this is kept
/// free, so that a full store can still be changed and memories forgotten.
const ROOM_FOR_RECORDS: usize = 19_000;
const ROOM_FOR_BYTES: usize = 15 * 1024 * 1024;

const MEMORIES: &str = "memories";
const QUESTIONS: &str = "questions";
const TIDIED: &str = "tidied";
const ACCESS: &str = "access";
const APPS: &str = "apps";

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the search index failed")]
    Index(#[from] rusqlite::Error),
    #[error("a record could not be written as JSON")]
    Json(#[from] serde_json::Error),
}

/// The app's records as this machine last saw them, and what they say. Each
/// memory, question and note about tidying is a record in the scope of its
/// place.
#[derive(Default)]
pub struct Store {
    everything: Everything,
    seen: BTreeMap<Address, Seen>,
    index: Index,
}

struct Seen {
    version: u64,
    /// What the record takes in the store.
    bytes: usize,
    state: State,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Read,
    /// A newer version of the app wrote it.
    Unreadable,
    Gone,
}

enum Item {
    Memory(Memory),
    Question(Question),
    Tidied(Tidied),
    Access(Access),
    App(AppKey, ConnectedApp),
}

impl Store {
    pub fn everything(&self) -> &Everything {
        &self.everything
    }

    pub fn index(&self) -> &Index {
        &self.index
    }

    /// `false` if a newer version of the app chose who may read what, in a way
    /// that this one does not understand. Then no agent may be answered.
    pub fn knows_access(&self) -> bool {
        let access = self.seen.get(&access_address());
        access.is_none_or(|seen| seen.state != State::Unreadable)
    }

    /// Whether the store can take what this adds. What only changes memories
    /// always fits.
    pub fn has_room_for(&self, update: &Update) -> bool {
        let mut memories = update.memories.iter();
        let is_adding = memories
            .any(|(id, memory)| memory.is_some() && !self.everything.memories.contains_key(id));
        let kept = self.seen.values().filter(|seen| seen.state != State::Gone);
        let (records, bytes) = kept.fold((0, 0), |(records, bytes), seen| {
            (records + 1, bytes + seen.bytes)
        });
        !is_adding || (records < ROOM_FOR_RECORDS && bytes < ROOM_FOR_BYTES)
    }

    /// Takes in a record, unless something newer is known. A group that this
    /// machine may use again comes back with the versions it had.
    pub fn take(&mut self, record: &Record) -> Result<(), StoreError> {
        let address = &record.address;
        let known = self.seen.get(address);
        let is_known = known.is_some_and(|seen| match seen.state {
            State::Gone => seen.version > record.version,
            State::Read | State::Unreadable => seen.version >= record.version,
        });
        if is_known {
            return Ok(());
        }

        let item = read(record);
        let state = match &item {
            Some(_) => State::Read,
            None => State::Unreadable,
        };
        let seen = Seen {
            version: record.version,
            bytes: record_size(address, Some(&record.value)),
            state,
        };
        self.seen.insert(address.clone(), seen);
        match item {
            Some(Item::Memory(memory)) => {
                if memory.forgotten.is_none() {
                    self.index.put(&memory)?;
                } else {
                    self.index.remove(memory.id)?;
                }

                self.everything.memories.insert(memory.id, memory);
            }
            Some(Item::Question(question)) => {
                self.everything.questions.insert(question.id, question);
            }
            Some(Item::Tidied(tidied)) => {
                self.everything.tidied.insert(tidied.id, tidied);
            }
            Some(Item::Access(access)) => self.everything.access = access,
            Some(Item::App(key, app)) => {
                self.everything.apps.insert(key, app);
            }
            None => self.remove(address)?,
        }

        Ok(())
    }

    /// Takes in that there is no record, unless something newer is known. One that
    /// this machine may no longer see goes with the version it had.
    pub fn gone(&mut self, address: &Address, version: u64) -> Result<(), StoreError> {
        let known = self.seen.get(address);
        if known.is_none_or(|seen| seen.version <= version) {
            let gone = Seen {
                version,
                bytes: 0,
                state: State::Gone,
            };
            self.seen.insert(address.clone(), gone);
            self.remove(address)?;
        }

        Ok(())
    }

    /// Takes in that Runtime has no such record now.
    pub fn missing(&mut self, address: &Address) -> Result<(), StoreError> {
        if let Some(seen) = self.seen.get_mut(address) {
            seen.state = State::Gone;
            self.remove(address)?;
        }

        Ok(())
    }

    /// Takes in what Runtime wrote.
    pub fn written(&mut self, changes: Vec<Change>, version: u64) -> Result<(), StoreError> {
        for Change { address, value, .. } in changes {
            match value {
                Some(value) => self.take(&Record {
                    address,
                    value,
                    version,
                })?,
                None => self.gone(&address, version)?,
            }
        }

        Ok(())
    }

    /// The writes that save an update, in order. What belongs together is in
    /// one of them.
    pub fn writes(&self, update: &Update) -> Result<Vec<Vec<Change>>, StoreError> {
        let everything = &self.everything;
        let mut together = Vec::new();
        for (id, memory) in &update.memories {
            let before = everything.memories.get(id);
            let before = before.map(|memory| memory.filed.place);
            let after = memory.as_ref().map(|memory| (memory.filed.place, memory));
            together.push(self.changes(&format!("{MEMORIES}/{id}"), before, after)?);
        }

        for (id, question) in &update.questions {
            let before = everything.questions.get(id);
            let before = before.map(|question| question.place);
            let after = question.as_ref().map(|question| (question.place, question));
            together.push(self.changes(&format!("{QUESTIONS}/{id}"), before, after)?);
        }

        for (id, tidied) in &update.tidied {
            let before = everything.tidied.get(id).map(|tidied| tidied.place);
            let after = tidied.as_ref().map(|tidied| (tidied.place, tidied));
            together.push(self.changes(&format!("{TIDIED}/{id}"), before, after)?);
        }

        for (key, app) in &update.apps {
            let before = everything
                .apps
                .contains_key(key)
                .then_some(Place::EveryGroup);
            let after = app.as_ref().map(|app| (Place::EveryGroup, app));
            together.push(self.changes(&format!("{APPS}/{key}"), before, after)?);
        }

        if let Some(access) = &update.access {
            let after = Some((Place::EveryGroup, access));
            together.push(self.changes(ACCESS, None, after)?);
        }

        let mut writes: Vec<Vec<Change>> = Vec::new();
        let mut bytes = 0;
        for changes in together {
            let sizes = changes
                .iter()
                .map(|change| record_size(&change.address, change.value.as_ref()));
            let more: usize = sizes.sum();
            let last = writes.last_mut();
            let last = last.filter(|write| {
                write.len() + changes.len() <= MOST_CHANGES && bytes + more <= MOST_BYTES
            });
            match last {
                Some(write) => {
                    write.extend(changes);
                    bytes += more;
                }
                None => {
                    writes.push(changes);
                    bytes = more;
                }
            }
        }

        Ok(writes)
    }

    /// Something that moves to another place is deleted where it was.
    fn changes(
        &self,
        key: &str,
        before: Option<Place>,
        after: Option<(Place, &impl Serialize)>,
    ) -> Result<Vec<Change>, StoreError> {
        let mut changes = Vec::new();
        let is_moved = |before: &Place| after.is_none_or(|(place, _)| place != *before);
        if let Some(before) = before.filter(is_moved) {
            changes.push(self.change(before, key, None));
        }

        if let Some((place, value)) = after {
            changes.push(self.change(place, key, Some(RawJson::of(value)?)));
        }

        Ok(changes)
    }

    /// Never writes over what this version cannot read.
    fn change(&self, place: Place, key: &str, value: Option<RawJson>) -> Change {
        let address = Address {
            scope: scope(place),
            key: key.to_owned(),
        };
        let seen = self.seen.get(&address);
        let seen = seen.filter(|seen| seen.state == State::Read);
        let expects = seen.map_or(Expects::Nothing, |seen| Expects::Version(seen.version));
        Change {
            address,
            value,
            expects,
        }
    }

    fn remove(&mut self, address: &Address) -> Result<(), StoreError> {
        if *address == access_address() {
            self.everything.access = Access::default();
        }

        let (Some(place), Some((kind, id))) = (place(address.scope), address.key.split_once('/'))
        else {
            return Ok(());
        };
        let everything = &mut self.everything;
        match kind {
            MEMORIES => {
                if let Ok(id) = id.parse() {
                    let memory = everything.memories.get(&id);
                    if memory.is_some_and(|memory| memory.filed.place == place) {
                        everything.memories.remove(&id);
                        self.index.remove(id)?;
                    }
                }
            }
            QUESTIONS => {
                if let Ok(id) = id.parse() {
                    let question = everything.questions.get(&id);
                    if question.is_some_and(|question| question.place == place) {
                        everything.questions.remove(&id);
                    }
                }
            }
            TIDIED => {
                if let Ok(id) = id.parse() {
                    let tidied = everything.tidied.get(&id);
                    if tidied.is_some_and(|tidied| tidied.place == place) {
                        everything.tidied.remove(&id);
                    }
                }
            }
            APPS if place == Place::EveryGroup => {
                if let Ok(key) = id.parse() {
                    everything.apps.remove(&key);
                }
            }
            _ => {}
        }

        Ok(())
    }
}

/// `None` if this version does not understand it, or if it is not where it
/// belongs.
fn read(record: &Record) -> Option<Item> {
    let Record { address, value, .. } = record;
    if *address == access_address() {
        return value.read().ok().map(Item::Access);
    }

    let place = place(address.scope)?;
    let (kind, id) = address.key.split_once('/')?;
    match kind {
        MEMORIES => {
            let memory: Memory = value.read().ok()?;
            let is_here = memory.filed.place == place && memory.id.to_string() == id;
            is_here.then_some(Item::Memory(memory))
        }
        QUESTIONS => {
            let question: Question = value.read().ok()?;
            let is_here = question.place == place && question.id.to_string() == id;
            is_here.then_some(Item::Question(question))
        }
        TIDIED => {
            let tidied: Tidied = value.read().ok()?;
            let is_here = tidied.place == place && tidied.id.to_string() == id;
            is_here.then_some(Item::Tidied(tidied))
        }
        APPS if place == Place::EveryGroup => {
            let key = id.parse().ok()?;
            let app = value.read().ok()?;
            Some(Item::App(key, app))
        }
        _ => None,
    }
}

fn access_address() -> Address {
    Address {
        scope: Scope::Network,
        key: ACCESS.to_owned(),
    }
}

fn scope(place: Place) -> Scope {
    match place {
        Place::EveryGroup => Scope::Network,
        Place::Group(group) => Scope::Group(Some(group)),
    }
}

/// No Group keeps no memories of its own.
fn place(scope: Scope) -> Option<Place> {
    match scope {
        Scope::Network => Some(Place::EveryGroup),
        Scope::Group(group) => group.map(Place::Group),
    }
}

fn record_size(address: &Address, value: Option<&RawJson>) -> usize {
    const REST: usize = 200;
    address.key.len() + value.map_or(0, |value| value.as_str().len()) + REST
}

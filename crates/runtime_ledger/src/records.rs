//! The stores of apps: small records that the ledger agrees on like any other
//! fact, and never reads.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound,
    sync::Arc,
};

use chacha20poly1305::{XNonce, aead::Generate};
use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    id::{AppId, MachineId},
    settings::SettingId,
};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{
    change::Refusal,
    facts::{Edit, Fact, Facts, Name},
};

const MAX_KEY_BYTES: usize = 200;
const MAX_VALUE_BYTES: usize = 64 * 1024;
const MAX_CHANGES: usize = 100;
/// Of the keys and values in one write.
const MAX_WRITE_BYTES: usize = 256 * 1024;
const MAX_RECORDS: usize = 20_000;
/// Of the keys and values of one app.
const MAX_APP_BYTES: usize = 16 * 1024 * 1024;
/// Of all apps together, counting one more for each app. With [`MAX_BYTES`], everything
/// that apps store still fits in the one message that a new node gets.
const MAX_ROWS: usize = 100_000;
/// Of the keys and values of all apps together.
const MAX_BYTES: usize = 64 * 1024 * 1024;

const PAGE_BYTES: usize = 4 * 1024 * 1024;
const WRITES_REMEMBERED: usize = 1_000;
const VERSIONS_SKIPPED_BY_A_RESTORE: u64 = 1 << 32;

/// Which limit a change would pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    #[error("a key can have at most 200 bytes")]
    Key,
    #[error("a value can have at most 64 KiB")]
    Value,
    #[error("one write can have at most 100 changes")]
    Changes,
    #[error("one write can have at most 256 KiB")]
    Write,
    #[error("the app already stores 20,000 records, which is the most it can have")]
    Records,
    #[error("the app's store is full. It can have at most 16 MiB")]
    App,
    #[error(
        "the store for all apps together is full. It can have at most 64 MiB and 100,000 records"
    )]
    AllApps,
    #[error("this change is larger than 16 MiB. Make it in parts")]
    Change,
}

/// Part of what an app stores. `has_more` if there are records behind these.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub records: Vec<Record>,
    pub has_more: bool,
}

/// What an app's store has become. Pass `at` back to learn what follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct News {
    pub at: u64,
    /// `records` are all there are, and any other is gone. If false, they are
    /// only those that changed.
    pub is_everything: bool,
    pub records: Vec<Record>,
    /// Deleted records, each with the version of its deletion.
    pub gone: Vec<(Address, u64)>,
}

/// Tells one write from every other, also if its answer was lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WriteId([u8; 24]);

impl WriteId {
    pub fn generate() -> Self {
        Self(XNonce::generate().into())
    }

    /// For an ID that `machine` sent. No other machine can send one that becomes the same.
    pub fn sent_by(self, machine: &MachineId) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&self.0).update(machine.as_str().as_bytes());
        let mut id = [0; 24];
        hasher.finalize_xof().fill(&mut id);
        Self(id)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Stored {
    Record(AppId, Record),
    LastWrite {
        app: AppId,
        version: u64,
        id: WriteId,
    },
    /// Added to a place in the ledger to make a version. The places begin
    /// again when a network starts over, and versions do not.
    VersionsBefore(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoredName {
    Record(AppId, Address),
    LastWrite(AppId),
    VersionsBefore,
}

impl Stored {
    pub fn name(&self) -> StoredName {
        match self {
            Self::Record(app, record) => StoredName::Record(app.clone(), record.address.clone()),
            Self::LastWrite { app, .. } => StoredName::LastWrite(app.clone()),
            Self::VersionsBefore(_) => StoredName::VersionsBefore,
        }
    }
}

/// The records of every app at one moment.
#[derive(Clone, Default)]
pub(crate) struct Records {
    versions_before: u64,
    opened_at: u64,
    opened_when: Option<Instant>,
    apps: BTreeMap<AppId, Arc<AppRecords>>,
}

#[derive(Clone, Default)]
struct AppRecords {
    records: BTreeMap<Address, Arc<Record>>,
    bytes: usize,
    newest: u64,
    /// The latest writes by version, and all of them after `forgotten` that
    /// this node has seen arrive.
    writes: BTreeMap<u64, PastWrite>,
    forgotten: u64,
    forgotten_when: Option<Instant>,
}

/// Who writes, and so whether the limit for all apps together counts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writer {
    App,
    Runtime,
}

#[derive(Clone)]
struct PastWrite {
    id: Option<WriteId>,
    arrived: Instant,
    removed: Vec<Address>,
}

fn size(record: &Record) -> usize {
    record.address.key.len() + record.value.as_str().len()
}

impl AppRecords {
    fn put(&mut self, record: Record) {
        self.newest = self.newest.max(record.version);
        self.bytes += size(&record);
        let before = self
            .records
            .insert(record.address.clone(), Arc::new(record));
        self.bytes -= before.map_or(0, |before| size(&before));
    }

    fn remove(&mut self, address: Address, version: u64) {
        let Some(before) = self.records.remove(&address) else {
            return;
        };
        self.bytes -= size(&before);
        self.past_write(version).removed.push(address);
    }

    fn past_write(&mut self, version: u64) -> &mut PastWrite {
        self.newest = self.newest.max(version);
        if self.writes.len() >= WRITES_REMEMBERED
            && !self.writes.contains_key(&version)
            && let Some((forgotten, write)) = self.writes.pop_first()
        {
            self.forgotten = forgotten;
            self.forgotten_when = Some(write.arrived);
        }

        self.writes.entry(version).or_insert_with(|| PastWrite {
            id: None,
            arrived: Instant::now(),
            removed: Vec::new(),
        })
    }

    fn matching<'a>(
        &'a self,
        scopes: &'a BTreeSet<Scope>,
        prefix: &'a str,
        after: Option<&'a Address>,
    ) -> impl Iterator<Item = &'a Record> {
        scopes.iter().flat_map(move |scope| {
            let first = Address {
                scope: *scope,
                key: prefix.to_owned(),
            };
            let start = match after {
                Some(after) if *after >= first => Bound::Excluded(after.clone()),
                _ => Bound::Included(first),
            };
            self.records
                .range((start, Bound::Unbounded))
                .map(|(_, record)| &**record)
                .take_while(move |record| is_match(&record.address, *scope, prefix))
        })
    }
}

fn is_match(address: &Address, scope: Scope, prefix: &str) -> bool {
    address.scope == scope && address.key.starts_with(prefix)
}

fn has_group(facts: &Facts, scope: Scope) -> bool {
    match scope {
        Scope::Network => true,
        Scope::Group(group) => facts.settings.contains_key(&SettingId::Group(group)),
    }
}

impl Records {
    /// The version of a write at this place in the ledger.
    pub fn version_at(&self, at: u64) -> u64 {
        self.versions_before + at
    }

    /// What happened before now is not known.
    pub fn opened(&mut self, at: u64) {
        self.opened_at = self.version_at(at);
        self.opened_when = Some(Instant::now());
    }

    pub fn put(&mut self, stored: Stored) {
        match stored {
            Stored::Record(app, record) => self.app_mut(app).put(record),
            Stored::LastWrite { app, version, id } => {
                self.app_mut(app).past_write(version).id = Some(id);
            }
            Stored::VersionsBefore(before) => self.versions_before = before,
        }
    }

    pub fn remove(&mut self, name: StoredName, at: u64) {
        let version = self.version_at(at);
        if let StoredName::Record(app, address) = name {
            self.app_mut(app).remove(address, version);
        }
    }

    fn app_mut(&mut self, app: AppId) -> &mut AppRecords {
        Arc::make_mut(self.apps.entry(app).or_default())
    }

    /// The version of the write with this ID, if this node remembers it.
    pub fn find_write(&self, app: &AppId, id: WriteId) -> Option<u64> {
        let mut writes = self.apps.get(app)?.writes.iter().rev();
        let found = writes.find(|(_, write)| write.id == Some(id));
        found.map(|(version, _)| *version)
    }

    /// Whether this node remembers every write of the app that was made after `since`.
    pub fn remembers_since(&self, app: &AppId, since: Instant) -> bool {
        let records = self.apps.get(app);
        let forgotten = records.and_then(|records| records.forgotten_when);
        self.opened_when.max(forgotten) <= Some(since)
    }

    fn known_since(&self, app: &AppId) -> u64 {
        let forgotten = self.apps.get(app).map_or(0, |records| records.forgotten);
        forgotten.max(self.opened_at)
    }

    /// Goes up when a record of the app may have changed.
    pub fn newest(&self, app: &AppId) -> u64 {
        let newest = self.apps.get(app).map_or(0, |records| records.newest);
        newest.max(self.opened_at)
    }

    pub fn get(&self, app: &AppId, address: &Address) -> Option<&Record> {
        let record = self.apps.get(app)?.records.get(address)?;
        Some(record)
    }

    pub fn page(
        &self,
        app: &AppId,
        scopes: &BTreeSet<Scope>,
        prefix: &str,
        after: Option<&Address>,
        limit: usize,
    ) -> Page {
        let mut page = Page::default();
        let mut bytes = 0;
        let records = self.apps.get(app).into_iter();
        for record in records.flat_map(|records| records.matching(scopes, prefix, after)) {
            if page.records.len() >= limit || bytes >= PAGE_BYTES {
                page.has_more = true;
                break;
            }

            bytes += size(record);
            page.records.push(record.clone());
        }

        page
    }

    pub fn since(
        &self,
        at: u64,
        app: &AppId,
        scopes: &BTreeSet<Scope>,
        prefix: &str,
        since: Option<u64>,
    ) -> News {
        let known = since.filter(|since| *since >= self.known_since(app));
        let mut news = News {
            at: self.version_at(at),
            is_everything: known.is_none(),
            records: Vec::new(),
            gone: Vec::new(),
        };
        let Some(app) = self.apps.get(app) else {
            return news;
        };
        if known.is_some_and(|since| app.newest <= since) {
            return news;
        }

        let records = app.matching(scopes, prefix, None);
        let changed = records.filter(|record| known.is_none_or(|since| record.version > since));
        news.records = changed.cloned().collect();
        if let Some(since) = known {
            let writes = app.writes.range((Bound::Excluded(since), Bound::Unbounded));
            let removed = writes.flat_map(|(version, write)| {
                let removed = write.removed.iter();
                removed.map(move |address| (address.clone(), *version))
            });
            let gone: BTreeMap<_, _> = removed
                .filter(|(address, _)| {
                    let is_asked_for =
                        scopes.contains(&address.scope) && is_match(address, address.scope, prefix);
                    is_asked_for && !app.records.contains_key(address)
                })
                .collect();
            news.gone = gone.into_iter().collect();
        }

        news
    }

    /// Removes what belongs to groups that `after` does not have. An older
    /// version of this program can have removed one and left its records.
    pub fn without_missing_groups(&self, after: &Facts) -> Vec<Edit> {
        let mut edits = Vec::new();
        for (app, records) in &self.apps {
            let addresses = records.records.keys();
            let missing = addresses.filter(|address| !has_group(after, address.scope));
            edits.extend(missing.map(|address| {
                let name = StoredName::Record(app.clone(), address.clone());
                Edit::Remove(Name::Stored(name))
            }));
        }

        edits
    }

    /// Everything a new network needs that begins with these records, `at`
    /// being their place in the ledger they come from.
    pub fn for_new_network(&self, at: u64) -> Vec<Fact> {
        let versions_before = self.version_at(at) + VERSIONS_SKIPPED_BY_A_RESTORE;
        let mut facts = vec![Fact::Stored(Stored::VersionsBefore(versions_before))];
        for (app, records) in &self.apps {
            let records = records.records.values();
            facts.extend(records.map(|record| {
                let record = Record::clone(record);
                Fact::Stored(Stored::Record(app.clone(), record))
            }));
        }

        facts
    }

    fn size_of_all(&self) -> (usize, usize) {
        let sizes = self.apps.values();
        sizes.fold((0, 0), |(rows, bytes), app| {
            (rows + app.records.len() + 1, bytes + app.bytes)
        })
    }

    /// The edits of a write at `version`, which has passed [`check`]. None if it changes
    /// nothing.
    pub fn write(
        &self,
        facts: &Facts,
        app: &AppId,
        changes: &[Change],
        version: u64,
        id: WriteId,
        writer: Writer,
    ) -> Result<Vec<Edit>, Refusal> {
        let records = self.apps.get(app);
        let count_before = records.map_or(0, |records| records.records.len());
        let bytes_before = records.map_or(0, |records| records.bytes);
        let (mut count, mut bytes) = (count_before, bytes_before);
        let mut edits = Vec::new();
        for change in changes {
            if !has_group(facts, change.address.scope) {
                return Err(Refusal::UnknownGroup);
            }

            let before = self.get(app, &change.address);
            let is_expected = match change.expects {
                Expects::Anything => true,
                Expects::Nothing => before.is_none(),
                Expects::Version(version) => before.is_some_and(|now| now.version == version),
            };
            if !is_expected {
                return Err(Refusal::RecordChanged);
            }

            if let Some(before) = before {
                count -= 1;
                bytes -= size(before);
            }

            if let Some(value) = &change.value {
                let record = Record {
                    address: change.address.clone(),
                    value: value.clone(),
                    version,
                };
                count += 1;
                bytes += size(&record);
                edits.push(Edit::Put(Fact::Stored(Stored::Record(app.clone(), record))));
            } else if before.is_some() {
                let name = StoredName::Record(app.clone(), change.address.clone());
                edits.push(Edit::Remove(Name::Stored(name)));
            }
        }

        if edits.is_empty() {
            return Ok(edits);
        }

        if count > MAX_RECORDS {
            return Err(Refusal::TooLarge(Limit::Records));
        }

        if bytes > MAX_APP_BYTES {
            return Err(Refusal::TooLarge(Limit::App));
        }

        let (all_rows, all_bytes) = self.size_of_all();
        let rows_before = records.map_or(0, |_| count_before + 1);
        let has_room = |before: usize, after: usize, all: usize, most: usize| {
            after <= before || all - before + after <= most
        };
        let fits = has_room(rows_before, count + 1, all_rows, MAX_ROWS)
            && has_room(bytes_before, bytes, all_bytes, MAX_BYTES);
        if writer == Writer::App && !fits {
            return Err(Refusal::TooLarge(Limit::AllApps));
        }

        let app = app.clone();
        let last_write = Stored::LastWrite { app, version, id };
        edits.push(Edit::Put(Fact::Stored(last_write)));
        Ok(edits)
    }
}

/// Refuses what no state of the ledger would allow.
pub(crate) fn check(changes: &[Change]) -> Result<(), Refusal> {
    if changes.is_empty() {
        return Err(Refusal::EmptyWrite);
    }

    if changes.len() > MAX_CHANGES {
        return Err(Refusal::TooLarge(Limit::Changes));
    }

    let mut addresses = BTreeSet::new();
    let mut bytes = 0;
    for change in changes {
        let key = &change.address.key;
        if key.is_empty() || key.chars().any(char::is_control) {
            return Err(Refusal::BadKey);
        }

        if key.len() > MAX_KEY_BYTES {
            return Err(Refusal::TooLarge(Limit::Key));
        }

        let value = change
            .value
            .as_ref()
            .map_or(0, |value| value.as_str().len());
        if value > MAX_VALUE_BYTES {
            return Err(Refusal::TooLarge(Limit::Value));
        }

        if !addresses.insert(&change.address) {
            return Err(Refusal::RepeatedAddress);
        }

        bytes += key.len() + value;
    }

    if bytes > MAX_WRITE_BYTES {
        return Err(Refusal::TooLarge(Limit::Write));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::raw::RawJson;

    use super::*;

    fn at(key: &str) -> Address {
        Address {
            scope: Scope::Network,
            key: key.to_owned(),
        }
    }

    fn change(key: &str, value: Option<usize>) -> Change {
        Change {
            address: at(key),
            value: value.map(|length| RawJson::of(&"x".repeat(length)).unwrap()),
            expects: Expects::Anything,
        }
    }

    /// Of eight apps, which no write of an app could have made.
    fn filled(records_of_each: usize, length: usize) -> Records {
        let mut all = Records::default();
        let value = RawJson::of(&"x".repeat(length)).unwrap();
        for app in 0..8 {
            for number in 0..records_of_each {
                let record = Record {
                    address: at(&number.to_string()),
                    value: value.clone(),
                    version: 1,
                };
                all.put(Stored::Record(AppId::new(format!("app_{app}")), record));
            }
        }

        all
    }

    fn write(
        all: &Records,
        app: &str,
        changes: &[Change],
        writer: Writer,
    ) -> Result<usize, Refusal> {
        let (facts, app, id) = (Facts::default(), AppId::new(app), WriteId::generate());
        let edits = all.write(&facts, &app, changes, 2, id, writer);
        edits.map(|edits| edits.len())
    }

    #[test]
    fn above_the_limit_of_all_apps_a_store_can_only_shrink() {
        let full = Err(Refusal::TooLarge(Limit::AllApps));
        for (all, longer) in [(filled(13_000, 1), 1), (filled(150, 63 * 1024), 64_000)] {
            let write = |app, changes: &[Change]| write(&all, app, changes, Writer::App);
            assert_eq!(write("app_0", &[change("new", Some(longer))]), full);
            assert_eq!(write("another", &[change("new", Some(longer))]), full);

            assert_eq!(write("app_0", &[change("1", None)]), Ok(2));
            assert_eq!(write("app_0", &[change("1", Some(0))]), Ok(2));
            assert_eq!(write("another", &[change("1", None)]), Ok(0));
            let instead = [change("1", None), change("new", Some(1))];
            assert_eq!(write("app_0", &instead), Ok(3));
        }
    }

    #[test]
    fn several_full_apps_fit() {
        let mut all = Records::default();
        for app in ["a", "b", "c"] {
            let value = RawJson::of(&"x".repeat(1_000)).unwrap();
            for number in 0..16_000 {
                let (address, value) = (at(&number.to_string()), value.clone());
                let record = Record {
                    address,
                    value,
                    version: 1,
                };
                all.put(Stored::Record(AppId::new(app), record));
            }
        }

        let one_more = [change("new", Some(60_000))];
        assert_eq!(write(&all, "d", &one_more, Writer::App), Ok(2));
    }

    #[test]
    fn full_stores_do_not_stop_what_runtime_keeps_for_itself() {
        let all = filled(13_000, 1);
        let changes = [change("new", Some(1))];
        assert_eq!(write(&all, "runtime", &changes, Writer::Runtime), Ok(2));
    }
}

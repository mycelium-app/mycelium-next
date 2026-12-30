//! The records of Workspaces, as this machine last saw them.

use std::collections::BTreeMap;

use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    id::GroupId,
    raw::RawJson,
};
use serde::{Serialize, de::DeserializeOwned};
use workspaces_protocol::record::Key;

use crate::{problem::Problem, server::Server};

const MOST_ATTEMPTS: usize = 8;
pub const MOST_CHANGES: usize = 100;

pub type Place = (Option<GroupId>, Key);

#[derive(Default)]
pub struct Records(BTreeMap<Place, RawJson>);

impl Records {
    pub fn put(&mut self, place: Place, value: RawJson) {
        self.0.insert(place, value);
    }

    pub fn remove(&mut self, place: &Place) {
        self.0.remove(place);
    }

    pub fn clear(&mut self) -> Vec<Place> {
        std::mem::take(&mut self.0).into_keys().collect()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Place, &RawJson)> {
        self.0.iter()
    }

    /// `None` if there is none, or if a newer version wrote it.
    pub fn get<T: DeserializeOwned>(&self, group: Option<GroupId>, key: &Key) -> Option<T> {
        self.0.get(&(group, key.clone()))?.read().ok()
    }
}

/// Where a record belongs, or `None` for a key of a newer version.
pub fn place_of(address: &Address) -> Option<Place> {
    match address.scope {
        Scope::Group(group) => Some((group, Key::parse(&address.key)?)),
        Scope::Network => None,
    }
}

impl Server {
    /// Reads the record, changes it and writes it, again and again until nobody
    /// else changed it in between. `change` returns `None` to remove it. What a newer
    /// version added to the record stays.
    pub async fn update<T: Serialize + DeserializeOwned>(
        &self,
        group: Option<GroupId>,
        key: &Key,
        change: impl Fn(Option<T>) -> Result<Option<T>, Problem>,
    ) -> Result<(), Problem> {
        for _ in 0..MOST_ATTEMPTS {
            let record = self.runtime.read(key.address(group)).await?;
            let old: Option<T> = match &record {
                Some(record) => Some(record.value.read().map_err(|_| Problem::Newer)?),
                None => None,
            };
            let before = old.as_ref().map(json).transpose()?;
            let new = change(old)?;
            let after = new.as_ref().map(json).transpose()?;
            if before == after {
                return Ok(());
            }

            let value = match new {
                Some(new) => Some(json_over(record.as_ref(), &new)?),
                None => None,
            };
            let written = self.write(vec![Change {
                address: key.address(group),
                value,
                expects: expects(record.as_ref()),
            }]);
            match written.await {
                Err(problem) if problem.is_change() => {}
                result => return result,
            }
        }

        Err(Problem::Contested)
    }

    /// Replaces the whole record, also what a newer version added to it.
    pub async fn put(
        &self,
        group: Option<GroupId>,
        key: &Key,
        value: &impl Serialize,
    ) -> Result<(), Problem> {
        let change = Change {
            address: key.address(group),
            value: Some(json(value)?),
            expects: Expects::Anything,
        };
        self.write(vec![change]).await
    }

    pub async fn remove(&self, group: Option<GroupId>, keys: &[Key]) -> Result<(), Problem> {
        for keys in keys.chunks(MOST_CHANGES) {
            let changes = keys.iter().map(|key| Change {
                address: key.address(group),
                value: None,
                expects: Expects::Anything,
            });
            self.write(changes.collect()).await?;
        }

        Ok(())
    }

    pub async fn write(&self, changes: Vec<Change>) -> Result<(), Problem> {
        self.runtime.write(changes).await?;
        Ok(())
    }
}

pub fn expects(record: Option<&Record>) -> Expects {
    record.map_or(Expects::Nothing, |record| Expects::Version(record.version))
}

pub fn json(value: &impl Serialize) -> Result<RawJson, Problem> {
    RawJson::of(value).map_err(|error| Problem::other(error.to_string()))
}

/// What to write in place of a record, with what a newer version added to it.
pub fn json_over<T: Serialize + DeserializeOwned>(
    record: Option<&Record>,
    new: &T,
) -> Result<RawJson, Problem> {
    let Some(record) = record else {
        return json(new);
    };

    RawJson::keeping_unknown(new, &record.value).map_err(|error| Problem::other(error.to_string()))
}

use std::collections::BTreeMap;

use runtime_protocol::id::GroupId;
use serde::{Deserialize, Serialize};

use crate::memory::Place;

/// What the agents of one group may do with the memories of one place. Each
/// level allows all that the ones before it do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    /// They are not told that these memories exist.
    NoAccess,
    /// They may know that the place exists, and read it each time a person
    /// allows it.
    AskFirst,
    Read,
    /// Also changing, joining and forgetting, as far as the group's tools allow.
    ReadAndAdd,
}

/// Only what the person chose. Everything else has its default.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Access(BTreeMap<String, Level>);

impl Access {
    /// What agents in `group` may do in `place`. `None` is No Group.
    pub fn level(&self, group: Option<GroupId>, place: Place) -> Level {
        let chosen = self.0.get(&key(group, place)).copied();
        chosen.unwrap_or_else(|| default_level(group, place))
    }

    pub fn set(&mut self, group: Option<GroupId>, place: Place, level: Level) {
        let key = key(group, place);
        if level == default_level(group, place) {
            self.0.remove(&key);
        } else {
            self.0.insert(key, level);
        }
    }
}

fn default_level(group: Option<GroupId>, place: Place) -> Level {
    match place {
        Place::EveryGroup => Level::Read,
        Place::Group(owner) if Some(owner) == group => Level::ReadAndAdd,
        Place::Group(_) => Level::NoAccess,
    }
}

fn key(group: Option<GroupId>, place: Place) -> String {
    let group = group.map_or_else(|| "no_group".to_owned(), |group| group.to_string());
    match place {
        Place::EveryGroup => format!("{group}/every_group"),
        Place::Group(place) => format!("{group}/{place}"),
    }
}

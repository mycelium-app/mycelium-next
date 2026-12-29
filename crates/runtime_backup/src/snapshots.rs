use std::collections::BTreeMap;

use runtime_protocol::id::{MachineId, Timestamp};
use serde::{Deserialize, Serialize};

pub const OURS: &str = "mycelium-runtime";
const MACHINE: &str = "machine:";
const SERIES: &str = "series:";
const LEDGER: &str = "ledger:";

/// What a snapshot is of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Origin {
    pub machine: MachineId,
    pub machine_name: String,
    /// The same for every machine of a network, and another one after a restore.
    pub series: String,
    /// The last change of the ledger that is in the snapshot.
    pub ledger_at: u64,
}

/// A snapshot in the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub id: String,
    pub at: Timestamp,
    pub origin: Origin,
    /// Bytes of everything in it.
    pub size: u64,
    /// Bytes that the repository did not have yet.
    pub added: u64,
}

impl Origin {
    pub(crate) fn tags(&self) -> [String; 4] {
        [
            OURS.to_owned(),
            machine_tag(&self.machine),
            format!("{SERIES}{}", self.series),
            format!("{LEDGER}{}", self.ledger_at),
        ]
    }
}

pub fn machine_tag(machine: &MachineId) -> String {
    format!("{MACHINE}{machine}")
}

/// As restic lists it.
#[derive(Deserialize)]
pub struct Listed {
    id: String,
    time: jiff::Timestamp,
    hostname: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    summary: Summary,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Summary {
    total_bytes_processed: u64,
    data_added_packed: u64,
}

impl Listed {
    /// `None` for a snapshot that Runtime did not make.
    pub fn read(self) -> Option<Saved> {
        let tag = |name: &str| self.tags.iter().find_map(|tag| tag.strip_prefix(name));
        let origin = Origin {
            machine: MachineId::new(tag(MACHINE)?),
            machine_name: self.hostname.clone(),
            series: tag(SERIES)?.to_owned(),
            ledger_at: tag(LEDGER)?.parse().ok()?,
        };
        Some(Saved {
            origin,
            at: Timestamp(self.time.as_millisecond().try_into().ok()?),
            id: self.id,
            size: self.summary.total_bytes_processed,
            added: self.summary.data_added_packed,
        })
    }
}

/// The newest snapshot of each machine up to `until`, of the network that made this
/// series. The one with the newest ledger comes first.
pub fn newest_of_each(snapshots: &[Saved], series: &str, until: Timestamp) -> Vec<Saved> {
    let wanted = snapshots.iter().filter(|it| it.origin.series == series);
    let mut of_each: BTreeMap<&MachineId, &Saved> = BTreeMap::new();
    for snapshot in wanted.filter(|it| it.at <= until) {
        let known = of_each.entry(&snapshot.origin.machine).or_insert(snapshot);
        if known.at < snapshot.at {
            *known = snapshot;
        }
    }

    let mut found: Vec<Saved> = of_each.into_values().cloned().collect();
    found.sort_by_key(|it| std::cmp::Reverse((it.origin.ledger_at, it.at)));
    found
}

use std::fmt;

use serde::{Deserialize, Serialize};

use runtime_protocol::id::MachineId;

use crate::bytes;

/// Names a row without saying what it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RowId(#[serde(with = "bytes")] pub [u8; 32]);

/// An encrypted value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sealed(#[serde(with = "bytes")] pub Vec<u8>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub id: RowId,
    pub value: Sealed,
}

/// One row's new value, or its removal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    pub id: RowId,
    pub value: Option<Sealed>,
}

/// Writes that take effect together or not at all.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub writes: Vec<Write>,
}

impl Change {
    /// Of what a change puts into the ledger, as it is sent. Voters get up to eight of them in
    /// one message, which has to stay well below what one machine can send another.
    const MAX_BYTES: usize = 16 * 1024 * 1024;

    /// What it removes does not count, so that a full ledger can always be emptied.
    pub fn is_too_large(&self) -> bool {
        let writes = self.writes.iter();
        let puts: Vec<_> = writes.filter(|write| write.value.is_some()).collect();
        serde_json::to_vec(&puts).map_or(true, |sent| sent.len() > Self::MAX_BYTES)
    }
}

impl fmt::Display for Change {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} writes", self.writes.len())
    }
}

/// What a voter is trusted with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Seat {
    ControlPlane,
    /// Votes and stores, but cannot read.
    Arbiter,
}

openraft::declare_raft_types!(
    pub Types:
        D = Change,
        R = (),
        NodeId = MachineId,
        LeaderId = openraft::impls::leader_id_std::LeaderId<u64, MachineId>,
        Node = Seat,
);

pub type LogId = openraft::alias::LogIdOf<Types>;
pub type Vote = openraft::alias::VoteOf<Types>;
pub type Entry = openraft::alias::EntryOf<Types>;
pub type StoredMembership = openraft::alias::StoredMembershipOf<Types>;
pub type SnapshotMeta = openraft::alias::SnapshotMetaOf<Types>;
pub type Snapshot = openraft::alias::SnapshotOf<Types, Vec<Row>>;
pub type LeaderId = openraft::alias::CommittedLeaderIdOf<Types>;

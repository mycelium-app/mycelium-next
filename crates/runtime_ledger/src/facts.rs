//! What the control plane nodes agree on, as types.

use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::{
    id::{ChatId, GroupId, MachineId, Term},
    raw::RawJson,
    settings::{Group, Machine, PlaceChoice, SettingId},
};
use serde::{Deserialize, Serialize};

use crate::{
    key::{LedgerKey, WrongKey},
    records::{Stored, StoredName},
    voter::Write,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chat {
    /// `None` is No Group.
    pub group: Option<GroupId>,
    pub owner: MachineId,
    pub term: Term,
    /// Every machine that may have a copy, including the owner.
    pub holders: BTreeSet<MachineId>,
    /// "Keep working offline".
    pub keeps_working_offline: bool,
    /// Whether it was started in a folder that a person chose. `None` for a chat that an
    /// older version recorded.
    #[serde(default)]
    pub has_folder: Option<bool>,
    /// What a person chose for this chat. Only the ledger decides by it: the chat's
    /// log is written by the machine that the choice may hold back.
    #[serde(default)]
    pub place: PlaceChoice,
    /// Whether only some machines may change the policy in `place`.
    #[serde(default)]
    pub is_place_protected: bool,
    /// What a person allowed for the whole chat counts from this term on. `None` is from
    /// its start.
    #[serde(default)]
    pub answers_since: Option<Term>,
    pub when_cut_off: WhenCutOff,
}

impl Chat {
    /// Whether it waits for its owner, also when that one is lost.
    pub(crate) fn stays(&self) -> bool {
        self.keeps_working_offline || self.place.machine.as_ref() == Some(&self.owner)
    }
}

/// What a chat is created with.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewChat {
    pub group: Option<GroupId>,
    pub has_folder: Option<bool>,
    pub place: PlaceChoice,
}

/// Whether the owner is known to stop when it loses contact. Only then can
/// another machine take the chat over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenCutOff {
    KeepsRunning,
    /// Asked to stop from now on. It counts once the owner has seen a state of
    /// the ledger later than `after`.
    AskedToStop {
        after: u64,
    },
    Stops,
}

/// Everything the ledger says at one moment, except what apps store.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// Goes up with every change.
    pub at: u64,
    pub settings: BTreeMap<SettingId, RawJson>,
    /// Machines that were removed. Their keys are refused for good.
    pub removed_machines: BTreeSet<MachineId>,
    pub chats: BTreeMap<ChatId, Chat>,
    /// Deleted chats, each with the machines that may still have a copy.
    pub deleted_chats: BTreeMap<ChatId, BTreeSet<MachineId>>,
    pub secrets: BTreeMap<String, String>,
}

/// One row. A chat and its deletion share a row, as do a machine and its
/// removal, so there is never both.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Fact {
    Setting(SettingId, RawJson),
    RemovedMachine(MachineId),
    Chat(ChatId, Chat),
    DeletedChat(ChatId, BTreeSet<MachineId>),
    Secret(String, String),
    Stored(Stored),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Name {
    Setting(SettingId),
    Chat(ChatId),
    Secret(String),
    Stored(StoredName),
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Edit {
    Put(Fact),
    Remove(Name),
}

#[derive(Debug, thiserror::Error)]
pub enum FactError {
    #[error(transparent)]
    WrongKey(#[from] WrongKey),
    #[error("a fact could not be written: {0}")]
    Json(#[from] serde_json::Error),
}

impl Fact {
    pub(crate) fn name(&self) -> Name {
        match self {
            Self::Setting(id, _) => Name::Setting(id.clone()),
            Self::RemovedMachine(id) => Name::Setting(SettingId::Machine(id.clone())),
            Self::Chat(id, _) | Self::DeletedChat(id, _) => Name::Chat(*id),
            Self::Secret(name, _) => Name::Secret(name.clone()),
            Self::Stored(stored) => Name::Stored(stored.name()),
        }
    }
}

impl Edit {
    fn name(&self) -> Name {
        match self {
            Self::Put(fact) => fact.name(),
            Self::Remove(name) => name.clone(),
        }
    }

    pub(crate) fn seal(&self, key: &LedgerKey) -> Result<Write, FactError> {
        let id = key.row_id(&serde_json::to_vec(&self.name())?);
        let value = match self {
            Self::Put(fact) => Some(key.seal(&id, &serde_json::to_vec(fact)?)?),
            Self::Remove(_) => None,
        };
        Ok(Write { id, value })
    }
}

impl Facts {
    fn add(&mut self, fact: Fact) {
        match fact {
            Fact::Setting(id, value) => {
                self.settings.insert(id, value);
            }
            Fact::RemovedMachine(id) => {
                self.removed_machines.insert(id);
            }
            Fact::Chat(id, chat) => {
                self.chats.insert(id, chat);
            }
            Fact::DeletedChat(id, holders) => {
                self.deleted_chats.insert(id, holders);
            }
            Fact::Secret(name, value) => {
                self.secrets.insert(name, value);
            }
            Fact::Stored(_) => {}
        }
    }

    pub(crate) fn after(&self, edits: &[Edit]) -> Self {
        let mut after = self.clone();
        for edit in edits {
            after.apply(edit);
        }

        after
    }

    pub(crate) fn apply(&mut self, edit: &Edit) {
        match edit.name() {
            Name::Setting(id) => {
                self.settings.remove(&id);
            }
            Name::Chat(id) => {
                self.chats.remove(&id);
                self.deleted_chats.remove(&id);
            }
            Name::Secret(name) => {
                self.secrets.remove(&name);
            }
            Name::Stored(_) => {}
        }

        if let Edit::Put(fact) = edit {
            self.add(fact.clone());
        }
    }

    pub(crate) fn everything(&self) -> Vec<Fact> {
        let settings = self
            .settings
            .iter()
            .map(|(id, value)| Fact::Setting(id.clone(), value.clone()));
        let removed = self
            .removed_machines
            .iter()
            .cloned()
            .map(Fact::RemovedMachine);
        let chats = self
            .chats
            .iter()
            .map(|(id, chat)| Fact::Chat(*id, chat.clone()));
        let deleted = self
            .deleted_chats
            .iter()
            .map(|(id, holders)| Fact::DeletedChat(*id, holders.clone()));
        let secrets = self
            .secrets
            .iter()
            .map(|(name, value)| Fact::Secret(name.clone(), value.clone()));
        settings
            .chain(removed)
            .chain(chats)
            .chain(deleted)
            .chain(secrets)
            .collect()
    }

    /// Every machine in the network. `None` is one this version cannot read.
    pub fn machines(&self) -> impl Iterator<Item = (&MachineId, Option<Machine>)> {
        self.settings.iter().filter_map(|(id, value)| match id {
            SettingId::Machine(id) => Some((id, value.read().ok())),
            _ => None,
        })
    }

    pub fn has_machine(&self, id: &MachineId) -> bool {
        self.settings.contains_key(&SettingId::Machine(id.clone()))
    }

    pub(crate) fn machine(&self, id: &MachineId) -> Option<Machine> {
        let machine = self.settings.get(&SettingId::Machine(id.clone()))?;
        machine.read().ok()
    }

    pub(crate) fn group(&self, id: Option<GroupId>) -> Option<Group> {
        self.settings.get(&SettingId::Group(id))?.read().ok()
    }
}

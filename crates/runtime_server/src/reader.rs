use std::collections::BTreeSet;

use runtime_protocol::{
    command::CommandError,
    id::{ChatId, GroupId, MachineId},
};

use crate::network::Network;

/// For whom this machine reads its chats: a person who sits at it, or one at a phone.
#[derive(Clone)]
pub struct Reader {
    network: Network,
    phone: Option<MachineId>,
}

impl Reader {
    pub fn here(network: Network) -> Self {
        Self {
            network,
            phone: None,
        }
    }

    pub fn at_phone(network: Network, phone: MachineId) -> Self {
        Self {
            network,
            phone: Some(phone),
        }
    }

    pub fn network(&self) -> &Network {
        &self.network
    }

    pub fn phone(&self) -> Option<&MachineId> {
        self.phone.as_ref()
    }

    /// Whether the person may open a chat that has to be read on another machine. `None` if
    /// it is read on this one, or nobody knows it.
    pub fn may_open_elsewhere(&self, chat: ChatId) -> Option<Result<(), CommandError>> {
        if !self.is_sent_on() {
            return None;
        }

        let group = self.network.lives_elsewhere(chat)?;
        Some(match &self.phone {
            Some(phone) => self.network.may_open(group, phone),
            None => Ok(()),
        })
    }

    /// Whether another machine runs the chat and can be asked about it.
    pub fn can_ask_elsewhere(&self, chat: ChatId) -> bool {
        let owner = self.network.owner_of(chat);
        let is_elsewhere = owner.is_some() && owner != self.network.machine();
        is_elsewhere && self.is_sent_on() && self.network.is_control_plane()
    }

    /// The machines that list the chats that have to be read elsewhere.
    pub fn live_lists(&self) -> BTreeSet<MachineId> {
        if self.is_sent_on() {
            self.network.live_lists()
        } else {
            BTreeSet::new()
        }
    }

    /// A control plane node that asks for its own people hears only what this machine has, so
    /// that two nodes never ask each other in turn.
    fn is_sent_on(&self) -> bool {
        let phone = self.phone.as_ref();
        phone.is_none_or(|phone| self.network.is_viewer(phone))
    }

    /// Whether the log on this machine may be read.
    pub fn may_open(&self, chat: ChatId, group: Option<GroupId>) -> Result<(), CommandError> {
        match &self.phone {
            Some(phone) => self.network.may_open_at_phone(phone, chat, group),
            None => self.network.may_open_here(chat, group),
        }
    }
}

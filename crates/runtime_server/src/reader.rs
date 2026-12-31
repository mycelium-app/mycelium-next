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

    pub fn may_open(&self, chat: ChatId, group: Option<GroupId>) -> Result<(), CommandError> {
        match &self.phone {
            Some(phone) => self.network.may_open_at_phone(phone, chat, group),
            None => self.network.may_open_here(chat, group),
        }
    }
}

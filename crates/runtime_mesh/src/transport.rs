use std::{io, time::Duration};

use runtime_protocol::{command::RelayStatus, id::MachineId};

use crate::{
    iroh::{IrohConnection, IrohTransport},
    key::RelayAddress,
    memory::{MemoryConnection, MemoryTransport},
    mesh::Route,
    stream::Stream,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Network,
    Join,
}

/// Where connections come from. New ones from other machines arrive on the
/// channel each implementation returns beside itself.
pub enum Transport {
    Iroh(IrohTransport),
    Memory(MemoryTransport),
}

impl Transport {
    pub async fn connect(
        &self,
        machine: &MachineId,
        purpose: Purpose,
        extra_relays: &[RelayAddress],
    ) -> io::Result<Connection> {
        let link = match self {
            Self::Iroh(transport) => {
                Link::Iroh(transport.connect(machine, purpose, extra_relays).await?)
            }
            Self::Memory(transport) => Link::Memory(transport.connect(machine, purpose).await?),
        };

        Ok(Connection {
            machine: machine.clone(),
            purpose,
            link,
        })
    }

    pub async fn announce_invitation(&self) {
        if let Self::Iroh(transport) = self {
            transport.announce_invitation().await;
        }
    }

    pub async fn connect_to_inviter_nearby(&self, machine: &MachineId) -> io::Result<Connection> {
        let Self::Iroh(transport) = self else {
            return std::future::pending().await;
        };
        let connection = transport.connect_to_inviter_nearby(machine).await?;

        Ok(Connection {
            machine: machine.clone(),
            purpose: Purpose::Join,
            link: Link::Iroh(connection),
        })
    }

    pub fn set_relays(&self, own: Vec<RelayAddress>, public: Vec<RelayAddress>) {
        if let Self::Iroh(transport) = self {
            transport.set_relays(own, public);
        }
    }

    pub async fn network_changed(&self) {
        if let Self::Iroh(transport) = self {
            transport.network_changed().await;
        }
    }

    pub async fn relays(&self) -> Vec<RelayStatus> {
        match self {
            Self::Iroh(transport) => transport.relays().await,
            Self::Memory(_) => Vec::new(),
        }
    }

    pub async fn close(&self) {
        if let Self::Iroh(transport) = self {
            transport.close().await;
        }
    }
}

/// A connection to a machine whose key has been proven.
#[derive(Clone)]
pub struct Connection {
    pub machine: MachineId,
    pub purpose: Purpose,
    pub link: Link,
}

#[derive(Clone)]
pub enum Link {
    Iroh(IrohConnection),
    Memory(MemoryConnection),
}

impl Connection {
    /// The other side sees the stream once something is written to it.
    pub async fn open(&self) -> io::Result<Stream> {
        match &self.link {
            Link::Iroh(connection) => connection.open().await,
            Link::Memory(connection) => connection.open(),
        }
    }

    /// Streams arrive in the order they were opened.
    pub async fn accept(&self) -> io::Result<Stream> {
        match &self.link {
            Link::Iroh(connection) => connection.accept().await,
            Link::Memory(connection) => connection.accept().await,
        }
    }

    pub fn route(&self) -> Route {
        match &self.link {
            Link::Iroh(connection) => connection.route(),
            Link::Memory(_) => Route::Direct,
        }
    }

    /// The relay in use, if any, and the time there and back.
    pub fn measure(&self) -> Option<(Option<String>, Duration)> {
        match &self.link {
            Link::Iroh(connection) => connection.measure(),
            Link::Memory(connection) => Some((None, connection.round_trip())),
        }
    }

    /// Reports each change of route until the connection is lost.
    pub async fn follow_route(&self, report: impl Fn(Route)) {
        if let Link::Iroh(connection) = &self.link {
            connection.follow_route(report).await;
        }

        self.closed().await;
    }

    pub async fn closed(&self) {
        match &self.link {
            Link::Iroh(connection) => connection.closed().await,
            Link::Memory(connection) => connection.closed().await,
        }
    }

    pub fn is_closed(&self) -> bool {
        match &self.link {
            Link::Iroh(connection) => connection.is_closed(),
            Link::Memory(connection) => connection.is_closed(),
        }
    }

    /// What [`close_as_removed`](Self::close_as_removed) told this side. Nothing if the
    /// connection ended in another way.
    pub fn removed_at(&self) -> Option<u64> {
        match &self.link {
            Link::Iroh(connection) => connection.removed_at(),
            Link::Memory(connection) => connection.removed_at(),
        }
    }

    /// Closes it, and tells the other machine that it was removed by this state of the
    /// ledger.
    pub fn close_as_removed(&self, at: u64) {
        match &self.link {
            Link::Iroh(connection) => connection.close_as_removed(at),
            Link::Memory(connection) => connection.close_as_removed(at),
        }
    }

    /// Ends every stream on it at once, on both sides.
    pub fn close(&self) {
        match &self.link {
            Link::Iroh(connection) => connection.close(),
            Link::Memory(connection) => connection.close(),
        }
    }
}

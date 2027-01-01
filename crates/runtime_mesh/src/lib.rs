//! Connects machines by key.
//!
//! A [`Mesh`] keeps a connection to every machine on the list it is given,
//! and refuses every other machine. On those connections it opens named
//! streams with a priority. [`Mesh::start`] uses the real network, and
//! [`MemoryNetwork`] stands in for it in tests.

mod iroh;
mod join;
mod key;
mod memory;
mod mesh;
mod pictures;
mod resting;
mod stream;
mod transport;

pub use iroh::public_relays;
pub use join::{Invitation, JoinCode, JoinError, Joining};
pub use key::{InvalidRelay, RelayAddress, SecretKey};
pub use memory::MemoryNetwork;
pub use mesh::{
    Incoming, Links, Mesh, Network, OpenError, Removals, Removed, Route, Settings, StartError,
};
pub use pictures::{Picture, Pictures};
pub use resting::wait_for_call;
pub use stream::{MAX_MESSAGE, Priority, RecvStream, SendStream, Stream};

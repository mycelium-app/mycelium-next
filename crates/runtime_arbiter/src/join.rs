use std::{collections::BTreeSet, time::Duration};

use runtime_mesh::{JoinCode, JoinError, Joining, Mesh, Network, RelayAddress, public_relays};
use runtime_protocol::id::MachineId;
use tokio::time::timeout;

use crate::folder::Joined;

const LET_IN_WITHIN: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum JoinFailed {
    #[error(transparent)]
    NotConfirmed(#[from] JoinError),
    #[error(
        "the other machine confirmed but did not add this arbiter to the network. Check that \
         machine, then join again with a new code. If you removed this arbiter there before, use \
         an empty folder"
    )]
    NotLetIn,
}

/// Finds the machine that made the code, also through public relays.
pub async fn find(mesh: &Mesh, code: &JoinCode) -> Result<Joining, JoinError> {
    mesh.set_network(network(BTreeSet::new(), code.relays()));
    mesh.join(code, None).await
}

/// Confirms for the person here. Returns once the other machine has added this
/// arbiter to its network and connected to it.
pub async fn confirm(mesh: &Mesh, joining: Joining, code: &JoinCode) -> Result<Joined, JoinFailed> {
    let joined = Joined {
        machine: joining.confirm().await?,
        relays: code.relays().to_vec(),
    };
    mesh.set_network(network(
        BTreeSet::from([joined.machine.clone()]),
        &joined.relays,
    ));
    let mut links = mesh.links();
    let let_in = links.wait_for(|links| links.contains_key(&joined.machine));
    if !matches!(timeout(LET_IN_WITHIN, let_in).await, Ok(Ok(_))) {
        return Err(JoinFailed::NotLetIn);
    }

    Ok(joined)
}

pub(crate) fn network(machines: BTreeSet<MachineId>, relays: &[RelayAddress]) -> Network {
    Network {
        machines,
        relays: relays.to_vec(),
        public_relays: public_relays(),
    }
}

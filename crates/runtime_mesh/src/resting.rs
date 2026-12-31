//! A machine that rests, such as a phone whose app is closed. It has no
//! connections, because one sends something every few seconds.

use std::{collections::BTreeSet, time::Duration};

use iroh::dns::DnsResolver;
use iroh_relay::{
    client::{Client, ClientBuilder},
    protos::relay::{ClientToRelayMsg, RelayToClientMsg},
    tls::{CaTlsConfig, default_provider},
};
use n0_future::{SinkExt, StreamExt};
use runtime_protocol::id::MachineId;
use tokio::time::{sleep, timeout};

use crate::key::{RelayAddress, SecretKey};

const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10);
/// A relay says something at least every 20 seconds.
const SILENT_AFTER: Duration = Duration::from_secs(45);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(5 * 60);

/// Waits at the first of `relays` that lets this machine in, until one of
/// `callers` uses [`Mesh::call`](crate::Mesh::call), and returns that one. Then
/// start a [`Mesh`](crate::Mesh) with the same key within a few seconds.
///
/// No mesh with this key may run meanwhile. Drop it and wait again when the
/// network of this machine changes, or when it has slept: a lost relay is
/// noticed only while the clock runs.
pub async fn wait_for_call(
    secret: &SecretKey,
    relays: &[RelayAddress],
    callers: &BTreeSet<MachineId>,
) -> MachineId {
    let mut retry = FIRST_RETRY;

    loop {
        if let Some(relay) = first_that_lets_in(secret, relays).await {
            retry = FIRST_RETRY;

            if let Some(caller) = next_call(relay, callers).await {
                return caller;
            }
        }

        sleep(retry).await;
        retry = LAST_RETRY.min(retry * 2);
    }
}

async fn first_that_lets_in(secret: &SecretKey, relays: &[RelayAddress]) -> Option<Client> {
    let tls = CaTlsConfig::default()
        .client_config(default_provider())
        .ok()?;
    let resolver = DnsResolver::new();

    for relay in relays {
        let client = ClientBuilder::new(relay.0.clone(), secret.0.clone(), resolver.clone())
            .tls_client_config(tls.clone());

        if let Ok(Ok(signed_in)) = timeout(SIGN_IN_TIMEOUT, client.connect()).await {
            return Some(signed_in);
        }
    }

    None
}

/// `None` once the relay is lost.
async fn next_call(mut relay: Client, callers: &BTreeSet<MachineId>) -> Option<MachineId> {
    loop {
        let message = timeout(SILENT_AFTER, relay.next()).await.ok()??.ok()?;

        match message {
            RelayToClientMsg::Datagrams {
                remote_endpoint_id, ..
            } => {
                let caller = MachineId::new(remote_endpoint_id.to_string());

                if callers.contains(&caller) {
                    return Some(caller);
                }
            }
            RelayToClientMsg::Ping(data) => relay.send(ClientToRelayMsg::Pong(data)).await.ok()?,
            RelayToClientMsg::Restarting { .. } => return None,
            _ => {}
        }
    }
}

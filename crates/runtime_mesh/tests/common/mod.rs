#![allow(dead_code, clippy::unwrap_used)]

use std::time::Duration;

use runtime_mesh::{Links, Mesh, Network, Priority, SecretKey, Stream};
use runtime_protocol::id::MachineId;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

pub const PATIENCE: Duration = Duration::from_secs(40);

/// Machines in the order of their keys, so a test knows which one dials.
pub fn secrets<const N: usize>() -> [SecretKey; N] {
    let mut secrets: [_; N] = std::array::from_fn(|_| SecretKey::generate());
    secrets.sort_by_cached_key(SecretKey::machine);

    secrets
}

pub fn only(machines: &[&MachineId]) -> Network {
    Network {
        machines: machines.iter().copied().cloned().collect(),
        ..Network::default()
    }
}

pub async fn until(mesh: &Mesh, what: impl Fn(&Links) -> bool) -> Links {
    timeout(PATIENCE, mesh.links().wait_for(|links| what(links)))
        .await
        .expect("the links did not change in time")
        .unwrap()
        .clone()
}

pub async fn connected(mesh: &Mesh, machine: &MachineId) {
    until(mesh, |links| links.contains_key(machine)).await;
}

pub async fn lost(mesh: &Mesh, machine: &MachineId) {
    until(mesh, |links| !links.contains_key(machine)).await;
}

/// Opens a stream and waits until the other machine has it.
pub async fn stream_between(from: &Mesh, to: &Mesh) -> (Stream, Stream) {
    connected(from, to.machine()).await;
    connected(to, from.machine()).await;

    let opened = from
        .open(to.machine(), "test", Priority::Normal)
        .await
        .unwrap();
    let incoming = timeout(PATIENCE, to.accept()).await.unwrap();

    assert_eq!(&incoming.from, from.machine());
    assert_eq!(incoming.name, "test");

    (opened, incoming.stream)
}

pub async fn say(stream: &mut Stream, text: &[u8]) {
    timeout(PATIENCE, stream.send.write_all(text))
        .await
        .expect("nothing could be sent in time")
        .unwrap();
}

pub async fn hears(stream: &mut Stream, text: &[u8]) {
    let mut heard = vec![0; text.len()];
    timeout(PATIENCE, stream.recv.read_exact(&mut heard))
        .await
        .expect("nothing arrived in time")
        .unwrap();

    assert_eq!(heard, text);
}

use std::{
    collections::{BTreeSet, VecDeque},
    io::BufReader,
    os::unix::net::UnixStream,
    sync::Arc,
};

use runtime_mesh::{
    Mesh, Network, Priority, RelayAddress, SecretKey, Settings, Stream, wait_for_call,
};
use runtime_protocol::{
    command::{CommandError, FromClient, FromServer, VERSION},
    id::MachineId,
    settings::Role,
};
use serde_json::Value;
use tokio::{
    io::{copy, sink},
    runtime::Runtime,
    time::timeout,
};

use crate::server::{
    Client,
    network::{WITHIN, join_as},
};

/// Only a mesh with the role Viewer, as the app of a phone is.
pub struct Phone {
    mesh: Arc<Mesh>,
    running: Runtime,
    secret: SecretKey,
}

/// A phone whose app is closed.
pub struct Resting {
    running: Runtime,
    secret: SecretKey,
}

impl Resting {
    /// Waits at the relay until `caller` calls, and then connects to it through the relay.
    pub fn wake_when_called(self, relay: &RelayAddress, caller: &MachineId) -> Phone {
        let relays = [relay.clone()];
        let callers = BTreeSet::from([caller.clone()]);
        let waking = async {
            let called = wait_for_call(&self.secret, &relays, &callers);
            assert_eq!(timeout(WITHIN, called).await.unwrap(), *caller);
            let mesh = Mesh::start(Settings {
                secret: self.secret.clone(),
                local_discovery: false,
            });
            let mesh = mesh.await.unwrap();
            mesh.set_network(Network {
                machines: callers.clone(),
                relays: relays.to_vec(),
                ..Network::default()
            });
            mesh
        };
        let mesh = Arc::new(self.running.block_on(waking));

        Phone {
            mesh,
            running: self.running,
            secret: self.secret,
        }
    }
}

impl Phone {
    /// Also returns the machine that let it in.
    pub fn join(inviter: &mut Client, role: Role) -> (Self, MachineId) {
        let running = Runtime::new().unwrap();
        let secret = SecretKey::generate();
        let (mesh, node) = join_as(inviter, &running, secret.clone(), "willow", role);

        let phone = Self {
            mesh,
            running,
            secret,
        };

        (phone, node)
    }

    pub fn machine(&self) -> MachineId {
        self.mesh.machine().clone()
    }

    /// Waits until this node says that the phone was removed.
    pub fn until_removed(&self, node: &MachineId) {
        let mut removals = self.mesh.removals();
        let removed = removals.wait_for(|removals| removals.contains_key(node));
        let removed = self
            .running
            .block_on(async { timeout(WITHIN, removed).await });
        removed.unwrap().unwrap();
    }

    pub fn reach(&self, nodes: &[&MachineId]) {
        let _running = self.running.enter();
        self.mesh.set_network(Network {
            machines: nodes.iter().copied().cloned().collect(),
            ..Network::default()
        });
        let mut links = self.mesh.links();
        let all = links.wait_for(|links| nodes.iter().all(|node| links.contains_key(*node)));
        let linked = self.running.block_on(async { timeout(WITHIN, all).await });
        linked.unwrap().unwrap();
    }

    /// Opens the app of the phone on a node.
    pub fn connect(&self, node: &MachineId) -> Result<Client, CommandError> {
        let opening = async {
            let opened = self.mesh.open(node, "viewer", Priority::Normal).await;
            let mut stream = opened.unwrap();
            stream.write_message(b"null").await.unwrap();
            let answer = stream.read_message().await.unwrap();
            (stream, answer)
        };
        let (stream, answer) = self.running.block_on(opening);
        let admitted: Result<(), CommandError> = serde_json::from_slice(&answer).unwrap();
        admitted?;
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(WITHIN)).unwrap();
        theirs.set_nonblocking(true).unwrap();
        self.running.spawn(async move {
            let theirs = tokio::net::UnixStream::from_std(theirs).unwrap();
            let (mut from_app, mut to_app) = theirs.into_split();
            let Stream { mut send, mut recv } = stream;
            tokio::select! {
                _ = copy(&mut from_app, &mut send) => {}
                _ = copy(&mut recv, &mut to_app) => {}
            }
        });
        let mut client = Client {
            lines: BufReader::new(ours),
            last_request: 0,
            unread: VecDeque::new(),
        };
        client.send(&FromClient::Hello { version: VERSION });
        assert_eq!(client.receive(), FromServer::Hello { version: VERSION });

        Ok(client)
    }

    /// Asks a machine for something without a node in between. Returns the stream if it
    /// agrees.
    pub fn ask_directly(
        &self,
        machine: &MachineId,
        name: &str,
        question: &Value,
    ) -> Result<Stream, CommandError> {
        let asking = async {
            let opened = self.mesh.open(machine, name, Priority::Normal).await;
            let mut stream = opened.unwrap();
            let question = question.to_string();
            stream.write_message(question.as_bytes()).await.unwrap();
            let answer = stream.read_message().await.unwrap();
            let answer: Result<(), CommandError> = serde_json::from_slice(&answer).unwrap();
            answer.map(|()| stream)
        };

        let asked = self
            .running
            .block_on(async { timeout(WITHIN, asking).await });
        asked.unwrap()
    }

    /// Reads until the machine at the other end closes the stream or is gone.
    pub fn until_closed(&self, mut stream: Stream) {
        let read = async { copy(&mut stream.recv, &mut sink()).await };
        let _ = self
            .running
            .block_on(async { timeout(WITHIN, read).await })
            .unwrap();
    }

    /// The next thing that a machine asks about a notification, answered with `answer`.
    pub fn next_notice(&self, answer: &Value) -> Value {
        let asked = async {
            loop {
                let incoming = self.mesh.accept().await;
                if incoming.name != "notice" {
                    continue;
                }

                let mut stream = incoming.stream;
                let question = stream.question().await.unwrap();
                stream.answer(answer.to_string().as_bytes()).await.unwrap();
                return serde_json::from_slice(&question).unwrap();
            }
        };

        let asked = self
            .running
            .block_on(async { timeout(WITHIN, asked).await });
        asked.unwrap()
    }

    /// Closes its connections, as a phone does that rests.
    pub fn rest(self) -> Resting {
        let mesh = Arc::into_inner(self.mesh).unwrap();
        self.running.block_on(mesh.close());

        Resting {
            running: self.running,
            secret: self.secret,
        }
    }
}

//! A phone against a stand-in for a control plane node, over a relay on this
//! machine.

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeSet,
    net::{Ipv4Addr, TcpListener},
    time::Duration,
};

use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use runtime_client::{Connection, Update};
use runtime_mesh::{
    Incoming, Mesh, Network, Priority, RecvStream, RelayAddress, SecretKey, SendStream, Settings,
};
use runtime_protocol::{
    command::{Command, FromClient, FromServer, Reply, VERSION},
    id::MachineId,
    notifications::NoticeQuestion,
};
use runtime_viewer::{App, Found, JoinFailed, Member, NoticeArriving, Phone, Signals};
use serde_json::json;
use tempfile::{TempDir, tempdir};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    sync::{mpsc, watch},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(60);

struct Atlas {
    mesh: Mesh,
    relay: RelayAddress,
    _server: Server,
}

impl Atlas {
    async fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut config = ServerConfig::default();
        config.relay = Some(RelayConfig::from_http_listener(listener).unwrap());
        let server = Server::spawn(config).await.unwrap();
        let relay: RelayAddress = format!("http://{}", server.http_addr().unwrap())
            .parse()
            .unwrap();
        let mesh = Mesh::start(Settings {
            secret: SecretKey::generate(),
            local_discovery: false,
        })
        .await
        .unwrap();
        mesh.set_network(Network {
            relays: vec![relay.clone()],
            ..Network::default()
        });

        Self {
            mesh,
            relay,
            _server: server,
        }
    }

    /// Lets the phone in as `role`, and gives what the phone made of it.
    async fn add(&self, folder: &TempDir, role: &str) -> Result<Member, JoinFailed> {
        let mut invitation = self.mesh.invite(vec![self.relay.clone()]);
        let code = invitation.code().to_string();
        let phone = async {
            let found = Found::by_code(&code, "phone").await?;
            assert_eq!(found.pictures().len(), 7);
            found.confirm(folder.path()).await
        };
        let atlas = async {
            let joining = invitation.next().await.unwrap();
            assert_eq!(joining.name(), Some("phone"));
            let phone = joining.confirm().await.unwrap();
            self.mesh.set_network(Network {
                machines: BTreeSet::from([phone.clone()]),
                called: BTreeSet::from([phone.clone()]),
                relays: vec![self.relay.clone()],
                public_relays: Vec::new(),
            });
            let welcome = self.next("welcome").await;
            let told = self.settings(&phone, role);
            let answer = json!({ "ledger_key": null, "told": told }).to_string();
            welcome.stream.answer(answer.as_bytes()).await.unwrap();
        };
        let (member, ()) = timeout(PATIENCE, async { tokio::join!(phone, atlas) })
            .await
            .unwrap();

        member
    }

    fn settings(&self, phone: &MachineId, role: &str) -> serde_json::Value {
        let machine = |name: &str, role: &str| json!({ "name": name, "role": role, "can_change_settings": false });
        json!({
            "at": 1,
            "settings": [
                [{ "machine": self.mesh.machine() }, machine("atlas", "control_plane")],
                [{ "machine": phone }, machine("phone", role)],
                [{ "named": "relays" }, { "addresses": [self.relay.to_string()], "use_public": false }],
            ],
        })
    }

    /// The next stream of this name. Drops the others.
    async fn next(&self, name: &str) -> Incoming {
        let found = async {
            loop {
                let mut incoming = self.mesh.accept().await;
                let _ = incoming.stream.question().await;

                if incoming.name == name {
                    return incoming;
                }
            }
        };

        timeout(PATIENCE, found).await.unwrap()
    }

    /// Takes the app's connection as a node with this version of the protocol.
    async fn greet(&self, version: u32) -> (Lines<BufReader<RecvStream>>, SendStream) {
        let mut stream = self.next("viewer").await.stream;
        stream.write_message(br#"{"Ok":null}"#).await.unwrap();
        let mut lines = BufReader::new(stream.recv).lines();
        lines.next_line().await.unwrap().unwrap();
        let hello = serde_json::to_string(&FromServer::Hello { version }).unwrap();
        stream
            .send
            .write_all(format!("{hello}\n").as_bytes())
            .await
            .unwrap();

        (lines, stream.send)
    }

    /// Takes the app's connection, and answers its first command.
    async fn serve_one_command(&self) -> Command {
        let (mut lines, mut send) = self.greet(VERSION).await;
        let request = lines.next_line().await.unwrap().unwrap();
        let FromClient::Request { id, command } = serde_json::from_str(&request).unwrap() else {
            panic!("not a request: {request}");
        };
        let answer = FromServer::Answer {
            id,
            result: Ok(Reply::Done),
        };
        let answer = serde_json::to_string(&answer).unwrap();
        send.write_all(format!("{answer}\n").as_bytes())
            .await
            .unwrap();

        command
    }
}

struct Started {
    connection: Connection,
    updates: mpsc::UnboundedReceiver<Update>,
    notices: mpsc::UnboundedReceiver<NoticeArriving>,
    apps: mpsc::UnboundedSender<App>,
    uses: watch::Sender<usize>,
    _network: watch::Sender<u64>,
}

impl Started {
    fn new(member: Member) -> Self {
        let (apps, opened) = mpsc::unbounded_channel();
        let (notices, noticed) = mpsc::unbounded_channel();
        let uses = watch::Sender::new(0);
        let network = watch::Sender::new(0);
        let phone = Phone {
            member,
            signals: Signals {
                uses: uses.subscribe(),
                network: network.subscribe(),
            },
            apps: opened,
            notices,
            connected: watch::Sender::new(false),
        };
        tokio::spawn(phone.run());
        let (connection, updates) = open(&apps);

        Self {
            connection,
            updates,
            notices: noticed,
            apps,
            uses,
            _network: network,
        }
    }

    async fn request(&mut self, command: Command) -> Reply {
        while !matches!(self.updates.recv().await.unwrap(), Update::Connected) {}

        self.connection.request(command).await.unwrap()
    }
}

fn open(apps: &mpsc::UnboundedSender<App>) -> (Connection, mpsc::UnboundedReceiver<Update>) {
    let (connection, requests) = Connection::new();
    let (updates, updated) = mpsc::unbounded_channel();
    assert!(apps.send(App { requests, updates }).is_ok());

    (connection, updated)
}

#[tokio::test(flavor = "multi_thread")]
async fn joins_and_carries_the_connection_of_the_app() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    atlas.add(&folder, "viewer").await.unwrap();
    let after_a_restart = Member::open(folder.path()).unwrap().unwrap();
    let mut app = Started::new(after_a_restart);

    app.uses.send_replace(1);
    let (reply, command) = timeout(PATIENCE, async {
        tokio::join!(
            app.request(Command::ListMachines),
            atlas.serve_one_command()
        )
    })
    .await
    .unwrap();

    assert!(matches!(reply, Reply::Done));
    assert!(matches!(command, Command::ListMachines));
}

#[tokio::test(flavor = "multi_thread")]
async fn takes_a_notice_while_nobody_uses_the_app() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let phone = member.machine();
    let mut app = Started::new(member);
    let chat = "0199b2c0-0000-7000-8000-000000000001";

    let asked = async {
        atlas.mesh.call(&phone).await.unwrap();
        let question = json!({ "withdraw": chat }).to_string();
        atlas
            .mesh
            .ask(&phone, "notice", Priority::Normal, question.as_bytes())
            .await
            .unwrap()
    };
    let taken = async {
        let arriving = app.notices.recv().await.unwrap();
        assert_eq!(&arriving.from, atlas.mesh.machine());
        assert!(matches!(&arriving.notice, NoticeQuestion::Withdraw(it) if it.to_string() == chat));
        arriving.reply.done().await;
    };
    let (answer, ()) = timeout(PATIENCE, async { tokio::join!(asked, taken) })
        .await
        .unwrap();

    assert_eq!(answer, br#"{"Ok":null}"#);
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_a_place_that_is_not_a_viewers() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();

    let joined = atlas.add(&folder, "worker").await;

    assert!(matches!(joined, Err(JoinFailed::NotAViewer)));
    assert!(Member::open(folder.path()).unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_window_takes_over_from_the_last_one() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let mut app = Started::new(member);
    app.uses.send_replace(1);
    timeout(PATIENCE, async {
        tokio::join!(
            app.request(Command::ListMachines),
            atlas.serve_one_command()
        )
    })
    .await
    .unwrap();

    (app.connection, app.updates) = open(&app.apps);
    let (reply, command) = timeout(PATIENCE, async {
        tokio::join!(
            app.request(Command::ListHarnesses),
            atlas.serve_one_command()
        )
    })
    .await
    .unwrap();

    assert!(matches!(reply, Reply::Done));
    assert!(matches!(command, Command::ListHarnesses));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_network_that_is_newer_than_the_app_says_so() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let mut app = Started::new(member);
    app.uses.send_replace(1);

    let said = async {
        loop {
            if let Update::OtherServer(lost) = app.updates.recv().await.unwrap() {
                return lost.reason;
            }
        }
    };
    let ((_lines, _send), reason) = timeout(PATIENCE, async {
        tokio::join!(atlas.greet(VERSION + 1), said)
    })
    .await
    .unwrap();

    assert!(reason.contains("Update this app"), "{reason}");
}

//! A phone against a stand-in for a control plane node, over a relay on this
//! machine.

#![allow(clippy::unwrap_used)]

use std::{
    collections::BTreeSet,
    fs,
    net::{Ipv4Addr, TcpListener},
    os::unix::fs::PermissionsExt,
    time::Duration,
};

use iroh_relay::server::{RelayConfig, Server, ServerConfig};
use runtime_client::{Connection, Update, desktop};
use runtime_mesh::{
    Incoming, Mesh, Network, Priority, RecvStream, RelayAddress, Removed, SecretKey, SendStream,
    Settings,
};
use runtime_protocol::{
    app,
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    id::{ChatId, MachineId},
    notifications::NoticeQuestion,
};
use runtime_viewer::{
    App, Ended, Found, Guest, JoinFailed, Member, MemberCopy, NoticeArriving, Phone, Signals,
};
use serde_json::json;
use tempfile::{TempDir, tempdir};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::UnixStream,
    sync::{mpsc, watch},
    task::JoinHandle,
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
            self.mesh.set_network(self.network(Some(&phone)));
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

    /// With this phone, or without one.
    fn network(&self, phone: Option<&MachineId>) -> Network {
        let phones: BTreeSet<_> = phone.into_iter().cloned().collect();

        Network {
            machines: phones.clone(),
            called: phones,
            relays: vec![self.relay.clone()],
            public_relays: Vec::new(),
        }
    }

    fn remove(&self, phone: &MachineId, at: u64) {
        self.mesh.set_removed(Removed {
            machines: BTreeSet::from([phone.clone()]),
            at,
        });
        self.mesh.set_network(self.network(None));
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

    /// Takes the app's connection, answers its first command, and closes it.
    async fn serve_one_command(&self) -> Command {
        self.answer_one_command(Ok(Reply::Done)).await
    }

    async fn answer_one_command(&self, result: Result<Reply, CommandError>) -> Command {
        let (mut lines, mut send) = self.greet(VERSION).await;
        let request = lines.next_line().await.unwrap().unwrap();
        let FromClient::Request { id, command } = serde_json::from_str(&request).unwrap() else {
            panic!("not a request: {request}");
        };
        let answer = FromServer::Answer { id, result };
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
    streams: mpsc::UnboundedSender<UnixStream>,
    phone: JoinHandle<Ended>,
}

impl Started {
    fn new(member: Member) -> Self {
        let (apps, opened) = mpsc::unbounded_channel();
        let (notices, noticed) = mpsc::unbounded_channel();
        let (streams, asked) = mpsc::unbounded_channel();
        let uses = watch::Sender::new(0);
        let network = watch::Sender::new(0);
        let phone = Phone {
            member,
            signals: Signals {
                uses: uses.subscribe(),
                network: network.subscribe(),
            },
            apps: opened,
            streams: asked,
            notices,
            connected: watch::Sender::new(false),
        };
        let phone = tokio::spawn(phone.run());
        let (connection, updates) = open(&apps);

        Self {
            connection,
            updates,
            notices: noticed,
            apps,
            uses,
            _network: network,
            streams,
            phone,
        }
    }

    /// Another app on this phone, which is used.
    fn guest(&self) -> Window {
        let (apps, opened) = mpsc::unbounded_channel();
        let uses = watch::Sender::new(1);
        let streams = self.streams.clone();
        let guest = Guest {
            uses: uses.subscribe(),
            apps: opened,
            open: move || {
                let (ours, theirs) = UnixStream::pair().unwrap();
                let given = streams.send(theirs).is_ok();
                async move { given.then_some(ours) }
            },
        };
        tokio::spawn(guest.run());
        let (connection, updates) = open(&apps);

        Window {
            connection,
            updates,
            _apps: apps,
            _uses: uses,
        }
    }

    async fn request(&mut self, command: Command) -> Reply {
        request(&self.connection, &mut self.updates, command).await
    }
}

struct Window {
    connection: Connection,
    updates: mpsc::UnboundedReceiver<Update>,
    _apps: mpsc::UnboundedSender<App>,
    _uses: watch::Sender<usize>,
}

impl Window {
    async fn request(&mut self, command: Command) -> Reply {
        request(&self.connection, &mut self.updates, command).await
    }
}

/// Once it is connected.
async fn request(
    connection: &Connection,
    updates: &mut mpsc::UnboundedReceiver<Update>,
    command: Command,
) -> Reply {
    while !matches!(updates.recv().await.unwrap(), Update::Connected) {}

    connection.request(command).await.unwrap()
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

#[tokio::test(flavor = "multi_thread")]
async fn another_app_uses_the_connection_of_a_phone_that_rests() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let app = Started::new(member);
    let mut guest = app.guest();

    for _ in ["at first", "after the node closed the connection"] {
        let (reply, command) = timeout(PATIENCE, async {
            tokio::join!(
                guest.request(Command::ListMachines),
                atlas.serve_one_command()
            )
        })
        .await
        .unwrap();

        assert!(matches!(reply, Reply::Done));
        assert!(matches!(command, Command::ListMachines));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_apps_are_connected_at_the_same_time() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let mut app = Started::new(member);
    app.uses.send_replace(1);
    let mut first = timeout(PATIENCE, atlas.greet(VERSION)).await.unwrap();
    let mut guest = app.guest();
    let (reply, _) = timeout(PATIENCE, async {
        tokio::join!(
            guest.request(Command::ListHarnesses),
            atlas.serve_one_command()
        )
    })
    .await
    .unwrap();
    assert!(matches!(reply, Reply::Done));

    let at_atlas = async {
        let asked = first.0.next_line().await.unwrap().unwrap();
        let FromClient::Request { id, command } = serde_json::from_str(&asked).unwrap() else {
            panic!("not a request: {asked}");
        };
        let answer = FromServer::Answer {
            id,
            result: Ok(Reply::Done),
        };
        let answer = serde_json::to_string(&answer).unwrap() + "\n";
        first.1.write_all(answer.as_bytes()).await.unwrap();
        command
    };
    let (reply, command) = timeout(PATIENCE, async {
        tokio::join!(app.request(Command::ListMachines), at_atlas)
    })
    .await
    .unwrap();

    assert!(matches!(reply, Reply::Done));
    assert!(matches!(command, Command::ListMachines));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_app_hears_why_a_desktop_does_not_open() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let app = Started::new(member);
    let mut guest = app.guest();
    let (_lines, _send) = timeout(PATIENCE, atlas.greet(VERSION)).await.unwrap();
    while !matches!(guest.updates.recv().await.unwrap(), Update::Connected) {}
    let chat: ChatId = "0199b2c0-0000-7000-8000-000000000001".parse().unwrap();
    let refused = CommandError {
        reason: ErrorReason::NotAllowed,
        message: "No".to_owned(),
    };

    let mut desktop = guest.connection.desktop(chat);
    let (command, update) = timeout(PATIENCE, async {
        tokio::join!(
            atlas.answer_one_command(Err(refused.clone())),
            desktop.updates.recv()
        )
    })
    .await
    .unwrap();

    assert!(matches!(
        command,
        Command::App(app::Command::OpenDesktop { chat: it }) if it == chat
    ));
    assert_eq!(update, Some(desktop::Update::Refused(refused)));
}

#[tokio::test(flavor = "multi_thread")]
async fn another_app_goes_on_as_the_same_phone_once_the_first_has_ended() {
    let atlas = Atlas::start().await;
    let (folder, other) = (tempdir().unwrap(), tempdir().unwrap());
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let phone = member.machine();
    let copy = MemberCopy::from_bytes(member.copy().unwrap().as_bytes().to_vec());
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

    let Started {
        apps, phone: ran, ..
    } = app;
    drop(apps);
    let ended = timeout(PATIENCE, ran).await.unwrap().unwrap();
    assert_eq!(ended, Ended::Gone);
    Member::from_copy(other.path(), &copy).unwrap();
    let member = Member::open(other.path()).unwrap().unwrap();
    assert_eq!(member.machine(), phone);
    let mut app = Started::new(member);
    app.uses.send_replace(1);
    let (reply, _) = timeout(PATIENCE, async {
        tokio::join!(
            app.request(Command::ListHarnesses),
            atlas.serve_one_command()
        )
    })
    .await
    .unwrap();

    assert!(matches!(reply, Reply::Done));
    let file = fs::metadata(other.path().join("network.json")).unwrap();
    assert_eq!(file.permissions().mode() & 0o777, 0o600);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_ends_once_it_is_removed_also_if_it_was_away_then() {
    let atlas = Atlas::start().await;

    for is_away in [false, true] {
        let folder = tempdir().unwrap();
        let member = atlas.add(&folder, "viewer").await.unwrap();
        let phone = member.machine();
        let mut app = Started::new(member);

        if !is_away {
            app.uses.send_replace(1);
            timeout(PATIENCE, async {
                tokio::join!(
                    app.request(Command::ListMachines),
                    atlas.serve_one_command()
                )
            })
            .await
            .unwrap();
        }

        atlas.remove(&phone, 2);
        app.uses.send_replace(1);

        let ended = timeout(PATIENCE, app.phone).await.unwrap().unwrap();
        assert_eq!(ended, Ended::Removed);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_is_behind_or_older_does_not_remove_a_phone() {
    let atlas = Atlas::start().await;
    let folder = tempdir().unwrap();
    let member = atlas.add(&folder, "viewer").await.unwrap();
    let phone = member.machine();
    let mut app = Started::new(member);
    app.uses.send_replace(1);
    let mut is_served = async || {
        timeout(PATIENCE, async {
            tokio::join!(
                app.request(Command::ListMachines),
                atlas.serve_one_command()
            )
        })
        .await
        .unwrap()
    };
    is_served().await;

    for says_removed_at in [Some(1), None] {
        match says_removed_at {
            Some(at) => atlas.remove(&phone, at),
            None => {
                atlas.mesh.set_removed(Removed::default());
                atlas.mesh.set_network(atlas.network(None));
            }
        }

        atlas.mesh.set_network(atlas.network(Some(&phone)));
        is_served().await;
    }

    assert!(!app.phone.is_finished());
}

#[test]
fn a_copy_that_cannot_be_read_is_not_saved_and_not_told() {
    let folder = tempdir().unwrap();
    let copy =
        MemberCopy::from_bytes(br#"{"secret":[300],"told":{"at":1,"settings":[]}}"#.to_vec());

    let error = Member::from_copy(folder.path(), &copy).err().unwrap();

    assert!(!error.to_string().contains("300"), "{error}");
    assert!(Member::open(folder.path()).unwrap().is_none());
}

/// The bytes of a place in a network, with the state of the ledger that it is from.
fn place(secret: u8, at: u64) -> Vec<u8> {
    let saved = json!({ "secret": vec![secret; 32], "told": { "at": at, "settings": [] } });
    saved.to_string().into_bytes()
}

#[test]
fn a_copy_replaces_what_is_older_or_of_another_phone_and_nothing_newer() {
    let folder = tempdir().unwrap();
    let take = |secret, at| {
        let copy = MemberCopy::from_bytes(place(secret, at));
        Member::from_copy(folder.path(), &copy).unwrap();
        fs::read(folder.path().join("network.json")).unwrap()
    };

    assert_eq!(take(7, 5), place(7, 5));
    assert_eq!(take(7, 4), place(7, 5));
    assert_eq!(take(7, 6), place(7, 6));
    assert_eq!(take(8, 1), place(8, 1));
}

#[test]
fn opens_the_place_that_an_older_app_saved() {
    let folder = tempdir().unwrap();
    fs::write(folder.path().join("network.json"), place(7, 1)).unwrap();

    assert!(Member::open(folder.path()).unwrap().is_some());
}

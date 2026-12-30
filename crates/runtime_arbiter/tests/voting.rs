#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    sync::Arc,
    time::Duration,
};

use runtime_arbiter::{JoinFailed, Joined, confirm, find, serve};
use runtime_ledger::{
    Ledger, LedgerError, LedgerKey, Outgoing,
    voter::{STREAM, VoterError},
};
use runtime_mesh::{MemoryNetwork, Mesh, Network, Priority, SecretKey};
use runtime_protocol::{
    id::MachineId,
    raw::RawJson,
    settings::{Machine, Role, SettingId},
};
use tempfile::TempDir;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

const SECRET: &str = "a secret the arbiter must not see";
const SECRET_NAME: &str = "the name of that secret";

fn machine(role: Role) -> RawJson {
    RawJson::of(&Machine {
        name: "machine".to_owned(),
        role,
        can_change_settings: role == Role::ControlPlane,
        vnc: false,
    })
    .unwrap()
}

/// A control plane node, connected the way `runtime_server` does it.
struct Node {
    id: MachineId,
    ledger: Arc<Ledger>,
    task: JoinHandle<()>,
}

impl Node {
    fn start(
        mesh: Mesh,
        ledger: Ledger,
        outgoing: mpsc::UnboundedReceiver<Outgoing>,
        others: &[&MachineId],
    ) -> Self {
        let id = mesh.machine().clone();
        mesh.set_network(Network {
            machines: others.iter().map(|id| (*id).clone()).collect(),
            ..Network::default()
        });
        let ledger = Arc::new(ledger);
        let task = tokio::spawn(connect(Arc::new(mesh), ledger.clone(), outgoing));
        Self { id, ledger, task }
    }

    async fn set(&self, id: &MachineId, value: Option<RawJson>) -> Result<(), LedgerError> {
        let setting = SettingId::Machine(id.clone());
        self.ledger
            .change_settings(&[(setting, value)], &[], |_, _| Ok(()))
            .await
    }

    async fn voters_become(&self, expected: &[&MachineId]) {
        let expected: BTreeSet<_> = expected.iter().map(|id| (*id).clone()).collect();
        eventually(|| self.ledger.voters() == expected).await;
    }
}

async fn connect(
    mesh: Arc<Mesh>,
    ledger: Arc<Ledger>,
    mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
) {
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(asked) = outgoing.recv() => {
                let mesh = mesh.clone();
                tasks.spawn(async move {
                    let answer = mesh.ask(&asked.to, STREAM, Priority::High, &asked.question).await;
                    if let Ok(answer) = answer {
                        let _ = asked.reply.send(answer);
                    }
                });
            }
            mut incoming = mesh.accept() => {
                let ledger = ledger.clone();
                tasks.spawn(async move {
                    let question = incoming.stream.question().await;
                    let Ok(question) = question else { return };
                    let answer = ledger.answer(&incoming.from, &question).await;
                    if let Ok(answer) = answer {
                        let _ = incoming.stream.answer(&answer).await;
                    }
                });
            }
        }
    }
}

async fn eventually(mut check: impl FnMut() -> bool) {
    timeout(Duration::from_secs(60), async {
        while !check() {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap();
}

/// atlas leads, and orion follows. The arbiter is on, but nobody has added it.
struct Three {
    folder: TempDir,
    network: MemoryNetwork,
    atlas: Node,
    orion: Node,
    arbiter: MachineId,
    arbiter_task: JoinHandle<Result<Infallible, VoterError>>,
}

impl Three {
    async fn start(joins_through_the_leader: bool) -> Self {
        let folder = TempDir::new_in("/dev/shm")
            .or_else(|_| TempDir::new())
            .unwrap();
        let network = MemoryNetwork::new();
        let key = LedgerKey::generate();
        let [atlas, orion, arbiter] = [(); 3].map(|()| SecretKey::generate().machine());
        let first = SettingId::Machine(atlas.clone());
        let (ledger, outgoing) = Ledger::create(
            atlas.clone(),
            BTreeMap::from([(first, machine(Role::ControlPlane))]),
            key.clone(),
            &folder.path().join("atlas"),
        )
        .await
        .unwrap();
        let mesh = network.start(atlas.clone());
        let at_atlas = Node::start(mesh, ledger, outgoing, &[&orion, &arbiter]);
        let (ledger, outgoing) = Ledger::open(orion.clone(), key, &folder.path().join("orion"))
            .await
            .unwrap();
        let mesh = network.start(orion.clone());
        let at_orion = Node::start(mesh, ledger, outgoing, &[&atlas, &arbiter]);
        at_atlas
            .set(&orion, Some(machine(Role::ControlPlane)))
            .await
            .unwrap();
        at_atlas.voters_become(&[&atlas, &orion]).await;

        let through = if joins_through_the_leader {
            &atlas
        } else {
            &orion
        };
        let joined = Joined {
            machine: through.clone(),
            relays: Vec::new(),
        };
        let mesh = Arc::new(network.start(arbiter.clone()));
        let path = folder.path().join("arbiter");
        let arbiter_task = tokio::spawn(async move { serve(mesh, &joined, &path).await });
        Self {
            folder,
            network,
            atlas: at_atlas,
            orion: at_orion,
            arbiter,
            arbiter_task,
        }
    }

    async fn add_arbiter(&self) {
        self.atlas
            .set(&self.arbiter, Some(machine(Role::Arbiter)))
            .await
            .unwrap();
        self.atlas
            .voters_become(&[&self.atlas.id, &self.orion.id, &self.arbiter])
            .await;
    }

    fn arbiter_disk(&self) -> Vec<u8> {
        let files = std::fs::read_dir(self.folder.path()).unwrap();
        files
            .map(Result::unwrap)
            .filter(|file| file.file_name().to_string_lossy().starts_with("arbiter"))
            .flat_map(|file| std::fs::read(file.path()).unwrap())
            .collect()
    }
}

impl Drop for Three {
    fn drop(&mut self) {
        for task in [&self.atlas.task, &self.orion.task] {
            task.abort();
        }

        self.arbiter_task.abort();
    }
}

fn holds(disk: &[u8], text: &str) -> bool {
    disk.windows(text.len()).any(|part| part == text.as_bytes())
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_keeps_one_node_working_and_can_be_removed() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    let (atlas, orion) = (&three.atlas, &three.orion);
    let only_atlas = std::slice::from_ref(&atlas.id);

    three.network.split(only_atlas);
    eventually(|| orion.ledger.leader().as_ref() == Some(&orion.id)).await;
    let secret = "changed without atlas";
    orion
        .ledger
        .set_secret("secret", None, Some(secret))
        .await
        .unwrap();
    let alone = atlas.ledger.set_secret("secret", None, Some("alone")).await;
    assert!(matches!(alone, Err(LedgerError::Unavailable)));

    three.network.unsplit(only_atlas);
    eventually(|| {
        let facts = atlas.ledger.facts().unwrap();
        facts.secrets.get("secret").map(String::as_str) == Some(secret)
    })
    .await;
    orion.set(&three.arbiter, None).await.unwrap();
    orion.voters_become(&[&atlas.id, &orion.id]).await;
    assert!(!three.arbiter_task.is_finished());
}

#[tokio::test(start_paused = true)]
async fn an_arbiter_that_joined_through_a_node_that_does_not_lead_gets_its_vote() {
    let three = Three::start(false).await;
    assert_eq!(three.atlas.ledger.leader().as_ref(), Some(&three.atlas.id));

    three.add_arbiter().await;
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_stores_what_it_cannot_read() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    let rows = || {
        let disk = rusqlite::Connection::open(three.folder.path().join("arbiter")).unwrap();
        let mut rows = disk.prepare("SELECT value FROM row").unwrap();
        let rows = rows.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<Result<Vec<Vec<u8>>, _>>().unwrap()
    };
    let before = rows().len();

    three
        .atlas
        .ledger
        .set_secret(SECRET_NAME, None, Some(SECRET))
        .await
        .unwrap();
    eventually(|| rows().len() > before).await;

    let disk = three.arbiter_disk();
    for text in [SECRET, SECRET_NAME] {
        assert!(!rows().iter().any(|row| holds(row, text)));
        assert!(!holds(&disk, text));
    }
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_stops_when_its_storage_fails() {
    let mut three = Three::start(true).await;
    three.add_arbiter().await;
    let disk = rusqlite::Connection::open(three.folder.path().join("arbiter")).unwrap();
    disk.execute("DROP TABLE log", []).unwrap();

    let _ = three
        .atlas
        .ledger
        .set_secret("secret", None, Some(SECRET))
        .await;

    let ended = timeout(Duration::from_secs(60), &mut three.arbiter_task).await;
    assert!(ended.unwrap().unwrap().is_err());
}

#[tokio::test(start_paused = true)]
async fn joining_succeeds_only_once_the_other_machine_adds_the_arbiter() {
    for is_added in [true, false] {
        let network = MemoryNetwork::new();
        let [atlas, arbiter] = [(); 2].map(|()| network.start(SecretKey::generate().machine()));
        let mut invitation = atlas.invite(Vec::new());
        let code = invitation.code().to_string().parse().unwrap();
        let at_arbiter = find(&arbiter, &code).await.unwrap();
        let at_atlas = invitation.next().await.unwrap();

        let let_in = async {
            let machine = at_atlas.confirm().await.unwrap();
            if is_added {
                atlas.set_network(Network {
                    machines: BTreeSet::from([machine]),
                    ..Network::default()
                });
            }
        };
        let (joined, ()) = tokio::join!(confirm(&arbiter, at_arbiter, &code), let_in);

        if is_added {
            assert_eq!(&joined.unwrap().machine, atlas.machine());
        } else {
            assert!(matches!(joined, Err(JoinFailed::NotLetIn)));
        }
    }
}

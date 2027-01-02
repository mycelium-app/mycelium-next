#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    convert::Infallible,
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use runtime_arbiter::{Folder, JoinFailed, Joined, confirm, find, serve};
use runtime_ledger::{
    Ledger, LedgerError, LedgerKey, Outgoing,
    voter::{STREAM, VoterError},
};
use runtime_mesh::{
    MemoryNetwork, Mesh, Network, OpenError, Priority, RelayAddress, SecretKey, public_relays,
};
use runtime_protocol::{
    id::MachineId,
    raw::RawJson,
    settings::{Machine, RELAYS_FOR_ARBITER, Relays, Role, SettingId},
    updates::{ArbiterOrder, ArbiterReport, Installed, UPDATES_FOR_ARBITER, UpdateState},
};
use runtime_update::Installation;
use tempfile::TempDir;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

const SECRET: &str = "a secret the arbiter must not see";
/// Nothing listens there.
const NO_RELEASES: &str = "http://127.0.0.1:1";
const VERSION: &str = "1.2.3";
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
    mesh: Arc<Mesh>,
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
        let mesh = Arc::new(mesh);
        let task = tokio::spawn(connect(mesh.clone(), ledger.clone(), outgoing));
        Self {
            id,
            mesh,
            ledger,
            task,
        }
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

    /// Tells it again until it takes it, because it may still be learning who
    /// votes, or starting.
    async fn tell_arbiter(&self, arbiter: &MachineId, relays: &Relays) -> Vec<u8> {
        let message = serde_json::to_vec(relays).unwrap();
        timeout(Duration::from_secs(60), async {
            loop {
                if let Ok(answer) =
                    ask_arbiter(&self.mesh, arbiter, RELAYS_FOR_ARBITER, &message).await
                {
                    return answer;
                }

                sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap()
    }
}

async fn ask_arbiter(
    mesh: &Mesh,
    arbiter: &MachineId,
    name: &str,
    message: &[u8],
) -> Result<Vec<u8>, OpenError> {
    let mut links = mesh.links();
    let linked = links.wait_for(|links| links.contains_key(arbiter));
    timeout(Duration::from_secs(60), linked)
        .await
        .unwrap()
        .unwrap();
    mesh.ask(arbiter, name, Priority::Normal, message).await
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

fn start_arbiter(
    network: &MemoryNetwork,
    arbiter: &MachineId,
    folder: &TempDir,
    joined: Joined,
) -> JoinHandle<Result<Infallible, VoterError>> {
    let mesh = Arc::new(network.start(arbiter.clone()));
    let at = folder.path();
    let folder = Folder::open(&at.join("arbiter")).unwrap();
    let installation = Installation::of(&program(at), NO_RELEASES, VERSION);
    tokio::spawn(async move { serve(mesh, joined, &folder, installation).await })
}

/// The arbiter's program, if a test installs one there.
fn program(folder: &Path) -> PathBuf {
    folder.join("runtime/versions/0.0.1/bin/runtime_arbiter")
}

fn own_relays() -> Relays {
    Relays {
        addresses: vec!["https://relay.example.com/".to_owned()],
        use_public: false,
    }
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
            told_relays: None,
        };
        let arbiter_folder = Folder::open(&folder.path().join("arbiter")).unwrap();
        arbiter_folder.save_joined(&joined).unwrap();
        let arbiter_task = start_arbiter(&network, &arbiter, &folder, joined);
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

    fn arbiter_folder(&self) -> Folder {
        Folder::open(&self.folder.path().join("arbiter")).unwrap()
    }

    fn told_relays(&self) -> Option<Relays> {
        let joined = self.arbiter_folder().joined().unwrap();
        joined.and_then(|joined| joined.told_relays)
    }

    async fn restart_arbiter(&mut self) {
        self.arbiter_task.abort();
        let _ = (&mut self.arbiter_task).await;
        let lock = self.arbiter_folder().ledger().with_added_extension("lock");
        let lock = File::open(lock).unwrap();
        eventually(|| lock.try_lock().is_ok()).await;
        drop(lock);

        let joined = self.arbiter_folder().joined().unwrap().unwrap();
        self.arbiter_task = start_arbiter(&self.network, &self.arbiter, &self.folder, joined);
    }

    fn arbiter_disk(&self) -> Vec<u8> {
        let files = std::fs::read_dir(self.folder.path().join("arbiter")).unwrap();
        files
            .map(Result::unwrap)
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
        let disk = rusqlite::Connection::open(three.arbiter_folder().ledger()).unwrap();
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
    let disk = rusqlite::Connection::open(three.arbiter_folder().ledger()).unwrap();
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

#[tokio::test(start_paused = true)]
async fn what_a_voter_tells_about_relays_is_saved_answered_and_kept() {
    let mut three = Three::start(true).await;
    three.add_arbiter().await;

    let answer = three
        .atlas
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;

    assert!(answer.is_empty());
    assert_eq!(three.told_relays(), Some(own_relays()));

    three.restart_arbiter().await;
    three
        .atlas
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;

    assert_eq!(three.told_relays(), Some(own_relays()));
}

#[tokio::test(start_paused = true)]
async fn relays_that_the_arbiter_already_has_are_answered_and_not_saved_again() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    let saved = three.folder.path().join("arbiter/joined.json");
    let file = || std::fs::metadata(&saved).unwrap().ino();
    three
        .atlas
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;
    let first = file();

    let answer = three
        .orion
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;

    assert!(answer.is_empty());
    assert_eq!(file(), first);
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_does_not_vote_cannot_tell_the_arbiter_relays() {
    let three = Three::start(true).await;
    let message = serde_json::to_vec(&own_relays()).unwrap();

    let answer = ask_arbiter(
        &three.atlas.mesh,
        &three.arbiter,
        RELAYS_FOR_ARBITER,
        &message,
    )
    .await;

    assert!(answer.is_err());
    assert_eq!(three.told_relays(), None);
}

#[tokio::test(start_paused = true)]
async fn a_control_plane_node_that_does_not_vote_cannot_tell_the_arbiter_relays() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    three
        .atlas
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;
    let cedar = three.network.start(SecretKey::generate().machine());
    cedar.set_network(Network {
        machines: BTreeSet::from([three.arbiter.clone()]),
        ..Network::default()
    });
    three
        .atlas
        .set(cedar.machine(), Some(machine(Role::ControlPlane)))
        .await
        .unwrap();
    let other = Relays {
        addresses: vec!["https://other.example.com/".to_owned()],
        use_public: false,
    };
    let message = serde_json::to_vec(&other).unwrap();

    let answer = ask_arbiter(&cedar, &three.arbiter, RELAYS_FOR_ARBITER, &message).await;

    assert!(answer.is_err());
    assert_eq!(three.told_relays(), Some(own_relays()));
    assert!(!three.atlas.ledger.voters().contains(cedar.machine()));
}

#[tokio::test(start_paused = true)]
async fn the_arbiter_refuses_relays_that_would_cut_it_off_and_goes_on_voting() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    three
        .atlas
        .tell_arbiter(&three.arbiter, &own_relays())
        .await;
    let none = Relays {
        addresses: Vec::new(),
        use_public: false,
    };
    let none_that_parses = Relays {
        addresses: vec!["relay".to_owned()],
        use_public: false,
    };

    for message in [
        serde_json::to_vec(&none).unwrap(),
        serde_json::to_vec(&none_that_parses).unwrap(),
        b"nonsense".to_vec(),
    ] {
        let answer = ask_arbiter(
            &three.atlas.mesh,
            &three.arbiter,
            RELAYS_FOR_ARBITER,
            &message,
        )
        .await;
        assert!(answer.is_err());
    }

    assert_eq!(three.told_relays(), Some(own_relays()));
    three.network.split(std::slice::from_ref(&three.orion.id));
    let changed = three.atlas.ledger.set_secret("secret", None, Some(SECRET));
    changed.await.unwrap();
}

async fn order(three: &Three, order: ArbiterOrder) -> ArbiterReport {
    order_from(&three.atlas, three, order).await.unwrap()
}

async fn order_from(
    node: &Node,
    three: &Three,
    order: ArbiterOrder,
) -> Result<ArbiterReport, OpenError> {
    let order = serde_json::to_vec(&order).unwrap();
    let answer = ask_arbiter(&node.mesh, &three.arbiter, UPDATES_FOR_ARBITER, &order).await?;
    Ok(serde_json::from_slice(&answer).unwrap())
}

const NEWER: &str = "999.0.0";
const NEWEST: &str = "999.1.0";

fn wait_for(to: &str) -> ArbiterOrder {
    ArbiterOrder::Wait { to: to.to_owned() }
}

fn update_to(to: &str) -> ArbiterOrder {
    ArbiterOrder::Update { to: to.to_owned() }
}

fn update() -> ArbiterOrder {
    update_to(NEWER)
}

fn waiting(to: &str) -> UpdateState {
    UpdateState::Waiting { to: to.to_owned() }
}

/// An arbiter that votes and can replace itself.
async fn with_installed_arbiter() -> Three {
    let mut three = Three::start(true).await;
    three.add_arbiter().await;
    let program = program(three.folder.path());
    let version = program.parent().unwrap().parent().unwrap();
    let share = version.join("share/mycelium-runtime");
    std::fs::create_dir_all(program.parent().unwrap()).unwrap();
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(&program, "").unwrap();
    std::fs::write(share.join("portable"), "").unwrap();
    three.restart_arbiter().await;
    let started = three.folder.path().join("runtime/started/runtime_arbiter");
    eventually(|| started.exists()).await;
    three
}

/// What the arbiter reports to this node once no update runs.
async fn ended(node: &Node, three: &Three) -> ArbiterReport {
    let ended = timeout(Duration::from_secs(120), async {
        loop {
            let report = order_from(node, three, ArbiterOrder::Report).await.unwrap();
            if !matches!(report.updates.state, UpdateState::Updating { .. }) {
                return report;
            }

            sleep(Duration::from_secs(1)).await;
        }
    });
    ended.await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn an_arbiter_that_was_installed_through_nix_says_so_and_does_not_update() {
    let three = Three::start(true).await;
    three.add_arbiter().await;

    for told in [ArbiterOrder::Report, wait_for(NEWER), update()] {
        let report = order(&three, told).await;

        assert_eq!(report.version, VERSION);
        assert_eq!(report.updates.installed, Installed::Nix);
        assert_eq!(report.updates.state, UpdateState::Idle);
    }
}

#[tokio::test(start_paused = true)]
async fn an_arbiter_updates_when_a_voter_says_so_and_reports_how_it_went() {
    let three = with_installed_arbiter().await;
    let joined = three.arbiter_folder().joined().unwrap();

    let begun = order(&three, update()).await.updates;

    let running = UpdateState::Updating {
        to: "999.0.0".to_owned(),
    };
    assert_eq!(begun.installed, Installed::Download);
    assert_eq!(begun.state, running);
    let ended = ended(&three.atlas, &three).await.updates.state;
    let UpdateState::NotDownloaded { version, .. } = ended else {
        panic!("downloaded: {ended:?}");
    };
    assert_eq!(version, "999.0.0");
    assert_eq!(three.arbiter_folder().joined().unwrap(), joined);
    assert_eq!(order(&three, update()).await.updates.state, running);
}

#[tokio::test(start_paused = true)]
async fn an_order_waits_for_its_turn_under_the_next_leader_too_and_outlasts_a_failed_download() {
    let three = with_installed_arbiter().await;
    let orion = &three.orion;
    let told = order(&three, wait_for(NEWER)).await;
    assert_eq!(told.updates.state, waiting(NEWER));

    three.network.split(std::slice::from_ref(&three.atlas.id));
    eventually(|| orion.ledger.leader().as_ref() == Some(&orion.id)).await;
    let told = order_from(orion, &three, ArbiterOrder::Report).await;
    assert_eq!(told.unwrap().updates.state, waiting(NEWER));

    let begun = order_from(orion, &three, update()).await.unwrap();
    let running = UpdateState::Updating {
        to: NEWER.to_owned(),
    };
    assert_eq!(begun.updates.state, running);
    let ended = ended(orion, &three).await.updates.state;
    assert!(
        matches!(&ended, UpdateState::NotDownloaded { version, .. } if version == NEWER),
        "{ended:?}"
    );

    sleep(Duration::from_secs(60 * 60)).await;
    let later = order_from(orion, &three, ArbiterOrder::Report).await;
    assert_eq!(later.unwrap().updates.state, waiting(NEWER));
}

#[tokio::test(start_paused = true)]
async fn a_later_order_replaces_the_one_before_and_none_goes_back_to_an_older_version() {
    let three = with_installed_arbiter().await;

    for (told, expected) in [
        (wait_for("1.0.0"), UpdateState::Idle),
        (wait_for(VERSION), UpdateState::Idle),
        (wait_for(NEWER), waiting(NEWER)),
        (wait_for(NEWEST), waiting(NEWEST)),
        (update_to(NEWER), waiting(NEWEST)),
        (wait_for("1.0.0"), waiting(NEWEST)),
    ] {
        assert_eq!(order(&three, told).await.updates.state, expected);
    }
}

#[tokio::test(start_paused = true)]
async fn an_order_during_an_update_that_cannot_be_downloaded_waits_for_its_turn() {
    let three = with_installed_arbiter().await;
    order(&three, update()).await;

    order(&three, wait_for(NEWEST)).await;

    let ended = ended(&three.atlas, &three).await;
    assert_eq!(ended.updates.state, waiting(NEWEST));
}

#[tokio::test(start_paused = true)]
async fn an_order_outlasts_an_update_that_could_not_begin() {
    let three = with_installed_arbiter().await;
    order(&three, wait_for(NEWER)).await;
    let lock = File::create(three.folder.path().join("runtime/update.lock")).unwrap();
    lock.lock().unwrap();

    let refused = order(&three, update()).await;
    assert_eq!(refused.updates.state, waiting(NEWER));

    drop(lock);
    let begun = order(&three, update()).await;
    let running = UpdateState::Updating {
        to: NEWER.to_owned(),
    };
    assert_eq!(begun.updates.state, running);
}

#[tokio::test(start_paused = true)]
async fn an_order_ends_with_a_version_that_does_not_work_until_a_person_gives_it_again() {
    let three = with_installed_arbiter().await;
    let runtime = three.folder.path().join("runtime");
    let broken = runtime.join("versions").join(NEWER);
    std::fs::create_dir_all(broken.join("bin")).unwrap();
    std::fs::write(broken.join("bin/runtime_arbiter"), "").unwrap();
    std::os::unix::fs::symlink(&broken, runtime.join("current")).unwrap();
    order(&three, wait_for(NEWER)).await;

    order(&three, update()).await;

    let ended = ended(&three.atlas, &three).await;
    let state = ended.updates.state;
    assert!(
        matches!(&state, UpdateState::Failed { version, .. } if version == NEWER),
        "{state:?}"
    );
    assert_eq!(ended.failed.as_deref(), Some(NEWER));
    let again = order(&three, wait_for(NEWER)).await;
    assert_eq!(again.updates.state, waiting(NEWER));
    assert_eq!(again.failed.as_deref(), Some(NEWER));
}

#[tokio::test(start_paused = true)]
async fn a_voter_that_does_not_lead_can_ask_for_the_report_but_not_update_the_arbiter() {
    let three = Three::start(true).await;
    three.add_arbiter().await;
    let mesh = &three.orion.mesh;
    let ask = async |order| {
        let order = serde_json::to_vec(&order).unwrap();
        ask_arbiter(mesh, &three.arbiter, UPDATES_FOR_ARBITER, &order).await
    };

    assert!(ask(ArbiterOrder::Report).await.is_ok());
    assert!(ask(update()).await.is_err());
    assert!(ask(wait_for(NEWER)).await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_does_not_vote_cannot_update_the_arbiter() {
    let three = Three::start(true).await;
    let message = serde_json::to_vec(&update()).unwrap();
    let mesh = &three.atlas.mesh;

    let answer = ask_arbiter(mesh, &three.arbiter, UPDATES_FOR_ARBITER, &message).await;

    assert!(answer.is_err());
}

#[test]
fn relays_that_a_newer_arbiter_saved_do_not_keep_an_older_one_from_starting() {
    let folder = TempDir::new().unwrap();
    let folder = Folder::open(&folder.path().join("arbiter")).unwrap();
    let machine = SecretKey::generate().machine();
    let joining = "https://joining.example.com/";
    let newer = serde_json::json!({
        "machine": machine,
        "relays": [joining],
        "told_relays": { "addresses": [], "use_public": false, "unknown": true },
    });
    std::fs::write(
        folder.ledger().with_file_name("joined.json"),
        newer.to_string(),
    )
    .unwrap();

    let joined = folder.joined().unwrap().unwrap();

    let expected = Joined {
        machine,
        relays: vec![joining.parse().unwrap()],
        told_relays: None,
    };
    assert_eq!(joined, expected);
}

#[test]
fn the_mesh_gets_the_relays_that_the_arbiter_was_last_told() {
    let folder = TempDir::new().unwrap();
    let folder = Folder::open(&folder.path().join("arbiter")).unwrap();
    let machine = SecretKey::generate().machine();
    let [joining, own] = ["https://joining.example.com/", "https://own.example.com/"];
    let [joining_relay, own_relay]: [RelayAddress; 2] =
        [joining, own].map(|address| address.parse().unwrap());
    let todays = serde_json::json!({ "machine": machine, "relays": [joining] });
    std::fs::write(
        folder.ledger().with_file_name("joined.json"),
        todays.to_string(),
    )
    .unwrap();
    let joined = folder.joined().unwrap().unwrap();
    let machines = BTreeSet::from([machine]);
    let mesh_gets = |addresses: Option<(&[&str], bool)>| {
        let told_relays = addresses.map(|(addresses, use_public)| Relays {
            addresses: addresses.iter().map(|it| (*it).to_owned()).collect(),
            use_public,
        });
        let joined = Joined {
            told_relays,
            ..joined.clone()
        };
        let network = joined.network(machines.clone());
        assert_eq!(network.machines, machines);
        (network.relays, network.public_relays)
    };

    assert_eq!(
        mesh_gets(None),
        (vec![joining_relay.clone()], public_relays())
    );
    assert_eq!(
        mesh_gets(Some((&[own, "relay"], true))),
        (vec![own_relay.clone()], public_relays())
    );
    assert_eq!(
        mesh_gets(Some((&[own], false))),
        (vec![own_relay.clone(), joining_relay.clone()], Vec::new())
    );
    assert_eq!(
        mesh_gets(Some((&[joining, own], false))),
        (vec![joining_relay, own_relay], Vec::new())
    );
}

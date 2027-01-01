use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File},
    future::pending,
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::{StreamExt, stream::FuturesUnordered};
use runtime_mesh::{
    JoinCode, JoinError, Joining, Mesh, Network, Pictures, Priority, RecvStream, RelayAddress,
    Route, SecretKey, SendStream, Settings, StartError, public_relays, wait_for_call,
};
use runtime_protocol::{
    command::CommandError,
    id::MachineId,
    raw::RawJson,
    settings::{Relays, Role, SettingId},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::time::{sleep, timeout};

use crate::{
    connection::{Nodes, NotOpened},
    notice::{NoticeArriving, NoticeReply},
};

const WELCOME: &str = "welcome";
const SETTINGS: &str = "settings";
const VIEWER: &str = "viewer";
const NOTICE: &str = "notice";
const FILE: &str = "network.json";
const RELAYS: &str = "relays";
const WELCOME_WITHIN: Duration = Duration::from_secs(60);
const ASK_AGAIN: Duration = Duration::from_secs(1);
const OPENS_WITHIN: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub enum JoinFailed {
    #[error(transparent)]
    Code(#[from] JoinError),
    #[error("no network connection could be opened")]
    Start(#[from] StartError),
    #[error("the other machine did not let this one in. Get a new code and try again")]
    NotLetIn,
    #[error("this phone was not added as a viewer. Get a new code for the role Viewer")]
    NotAViewer,
    #[error("the place in the network could not be saved: {0}")]
    NotSaved(#[from] io::Error),
}

/// A network that was found, and waits for the person to compare the pictures.
/// Dropping it refuses the other machine.
pub struct Found {
    joining: Joining,
    mesh: Mesh,
    secret: SecretKey,
    relays: Vec<RelayAddress>,
}

impl Found {
    /// `name` is what the other machine shows for this phone.
    pub async fn by_code(code: &str, name: &str) -> Result<Self, JoinFailed> {
        let code: JoinCode = code.parse()?;
        let secret = SecretKey::generate();
        let mesh = Mesh::start(Settings {
            secret: secret.clone(),
            local_discovery: true,
        })
        .await?;
        let relays = code.relays().to_vec();
        mesh.set_network(network(BTreeSet::new(), relays.clone()));
        let joining = mesh.join(&code, Some(name)).await?;

        Ok(Self {
            joining,
            mesh,
            secret,
            relays,
        })
    }

    pub fn pictures(&self) -> &Pictures {
        self.joining.pictures()
    }

    /// Call it when the person says that the pictures match. Returns once the
    /// other machine has let this one in, and the place is saved in `folder`.
    pub async fn confirm(self, folder: &Path) -> Result<Member, JoinFailed> {
        let contact = self.joining.confirm().await?;
        self.mesh
            .set_network(network(BTreeSet::from([contact.clone()]), self.relays));
        let welcome = timeout(WELCOME_WITHIN, async {
            loop {
                let answer: Option<Option<Welcome>> = ask(&self.mesh, &contact, WELCOME, &()).await;

                match answer.flatten() {
                    Some(welcome) => return welcome,
                    None => sleep(ASK_AGAIN).await,
                }
            }
        });
        let welcome = welcome.await.map_err(|_| JoinFailed::NotLetIn)?;

        if welcome.told.role_of(self.mesh.machine()) != Some(Role::Viewer) {
            return Err(JoinFailed::NotAViewer);
        }

        let saved = Saved {
            secret: self.secret.to_bytes(),
            told: welcome.told,
        };
        saved.write(folder)?;
        self.mesh.close().await;

        Ok(Member::new(folder, saved))
    }
}

/// This phone's place in its network.
pub struct Member {
    folder: PathBuf,
    secret: SecretKey,
    saved: Mutex<Saved>,
}

/// A phone's place for another app on the same phone. It holds the key: whoever has it is
/// this machine, so it goes only to an app that is known to be ours.
pub struct MemberCopy(Vec<u8>);

impl MemberCopy {
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Saved {
    secret: [u8; 32],
    told: Told,
}

/// The settings as a control plane node last told them.
#[derive(Clone, Serialize, Deserialize)]
struct Told {
    at: u64,
    settings: Vec<(SettingId, RawJson)>,
}

#[derive(Deserialize)]
struct Welcome {
    told: Told,
}

#[derive(Deserialize)]
struct WithRole {
    role: Role,
}

impl Member {
    /// `None` if this phone has not joined a network.
    pub fn open(folder: &Path) -> io::Result<Option<Self>> {
        let saved = match fs::read(folder.join(FILE)) {
            Ok(saved) => Saved::read(&saved)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };

        Ok(Some(Self::new(folder, saved)))
    }

    /// Saves the place of another app's [`Member::copy`] in `folder`, instead of the one
    /// there, unless that is the same phone and knows as much. Only one of the two
    /// may run a [`Phone`](crate::Phone) at a time. An error never tells what the copy holds.
    pub fn from_copy(folder: &Path, copy: &MemberCopy) -> io::Result<Self> {
        let saved = Saved::read(copy.as_bytes())?;
        if let Ok(Some(known)) = Self::open(folder)
            && known.knows_as_much_as(&saved)
        {
            return Ok(known);
        }

        saved.write(folder)?;

        Ok(Self::new(folder, saved))
    }

    fn new(folder: &Path, saved: Saved) -> Self {
        Self {
            folder: folder.to_owned(),
            secret: SecretKey::from_bytes(&saved.secret),
            saved: Mutex::new(saved),
        }
    }

    pub fn machine(&self) -> MachineId {
        self.secret.machine()
    }

    /// What this phone knows now. Take a new one each time, because the machines and relays
    /// of a network change.
    pub fn copy(&self) -> io::Result<MemberCopy> {
        Ok(MemberCopy(serde_json::to_vec(&*self.saved())?))
    }

    /// Waits without connections until a machine of the network calls. Drop it
    /// and wait again when the phone changes its network.
    pub(crate) async fn rest(&self) -> MachineId {
        let network = self.network();
        let relays = [network.relays, network.public_relays].concat();

        wait_for_call(&self.secret, &relays, &network.machines).await
    }

    /// Connects to every machine of the network, or only to the one that called.
    pub(crate) async fn visit(&self, caller: Option<&MachineId>) -> Result<Visit<'_>, StartError> {
        let mesh = Mesh::start(Settings {
            secret: self.secret.clone(),
            local_discovery: caller.is_none(),
        })
        .await?;
        let visit = Visit { member: self, mesh };

        match caller {
            Some(caller) => visit.mesh.set_network(Network {
                machines: BTreeSet::from([caller.clone()]),
                called: BTreeSet::from([caller.clone()]),
                ..self.network()
            }),
            None => visit.connect_to_all(),
        }

        Ok(visit)
    }

    fn network(&self) -> Network {
        let told = self.saved().told.clone();
        let mut machines = told.machines_with(|role| role != Role::Viewer);
        machines.remove(&self.machine());
        let relays = told.relays();

        Network {
            machines,
            called: BTreeSet::new(),
            relays: relays
                .addresses
                .iter()
                .filter_map(|address| address.parse().ok())
                .collect(),
            public_relays: match relays.use_public {
                true => public_relays(),
                false => Vec::new(),
            },
        }
    }

    fn knows_as_much_as(&self, other: &Saved) -> bool {
        let saved = self.saved();
        saved.secret == other.secret && saved.told.at >= other.told.at
    }

    fn take_in(&self, told: Told) -> io::Result<()> {
        let mut saved = self.saved();
        saved.told = told;
        saved.write(&self.folder)
    }

    fn saved(&self) -> MutexGuard<'_, Saved> {
        self.saved.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Saved {
    /// An error never tells what is in `bytes`.
    fn read(bytes: &[u8]) -> io::Result<Self> {
        serde_json::from_slice(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the place in the network cannot be read",
            )
        })
    }

    fn write(&self, folder: &Path) -> io::Result<()> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let part = folder.join(FILE).with_extension("part");
        let mut file = File::options()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(0o600)
            .open(&part)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        file.sync_all()?;
        fs::rename(part, folder.join(FILE))
    }
}

impl Told {
    fn machines_with(&self, wanted: impl Fn(Role) -> bool) -> BTreeSet<MachineId> {
        let machines = self.settings.iter().filter_map(|(id, value)| match id {
            SettingId::Machine(id) => {
                let machine: WithRole = value.read().ok()?;
                wanted(machine.role).then(|| id.clone())
            }
            _ => None,
        });

        machines.collect()
    }

    fn role_of(&self, machine: &MachineId) -> Option<Role> {
        let setting = SettingId::Machine(machine.clone());
        let (_, value) = self.settings.iter().find(|(id, _)| *id == setting)?;
        let machine: WithRole = value.read().ok()?;

        Some(machine.role)
    }

    /// Without the setting, and with one that cannot be read, machines meet at
    /// public relays only.
    fn relays(&self) -> Relays {
        let setting = SettingId::Named(RELAYS.to_owned());
        let relays = self.settings.iter().find(|(id, _)| *id == setting);
        let relays = relays.and_then(|(_, value)| value.read().ok());

        relays.unwrap_or(Relays {
            addresses: Vec::new(),
            use_public: true,
        })
    }
}

/// The time in which this phone is connected to its network.
pub(crate) struct Visit<'a> {
    member: &'a Member,
    mesh: Mesh,
}

impl Visit<'_> {
    pub(crate) fn connect_to_all(&self) {
        self.mesh.set_network(self.member.network());
    }

    /// Returns once a control plane node says that this phone was removed, by a state of the
    /// ledger that is newer than what the phone knows. A node that is behind, is silent or is
    /// too old to say so never counts.
    pub(crate) async fn removed(&self) {
        let mut removals = self.mesh.removals();
        let removed = removals.wait_for(|removals| {
            let told = self.member.saved().told.clone();
            let nodes = told.machines_with(|role| role == Role::ControlPlane);

            removals
                .iter()
                .any(|(node, at)| *at > told.at && nodes.contains(node))
        });

        if removed.await.is_err() {
            pending().await
        }
    }

    pub(crate) async fn network_changed(&self) {
        self.mesh.network_changed().await;
    }

    pub(crate) async fn close(self) {
        self.mesh.close().await;
    }

    pub(crate) async fn next_notice(&self) -> NoticeArriving {
        loop {
            let mut incoming = self.mesh.accept().await;

            if incoming.name != NOTICE {
                continue;
            }

            let question = timeout(OPENS_WITHIN, incoming.stream.question()).await;
            let Ok(Ok(question)) = question else {
                continue;
            };

            if let Ok(notice) = serde_json::from_slice(&question) {
                return NoticeArriving {
                    from: incoming.from,
                    notice,
                    reply: NoticeReply(incoming.stream),
                };
            }
        }
    }

    /// Keeps the list of machines and relays up to date. Never returns.
    pub(crate) async fn follow_settings(&self) {
        loop {
            let seen = self.member.saved().told.at;
            let asked: FuturesUnordered<_> = self
                .nodes()
                .into_iter()
                .map(|node| async move {
                    let told: Option<Option<Told>> = ask(&self.mesh, &node, SETTINGS, &seen).await;
                    told.flatten().filter(|told| told.at > seen)
                })
                .collect();
            let newer = asked.filter_map(std::future::ready).next().await;

            let Some(newer) = newer else {
                sleep(ASK_AGAIN).await;
                continue;
            };

            match self.member.take_in(newer) {
                Ok(()) => self.connect_to_all(),
                Err(_) => sleep(WELCOME_WITHIN).await,
            }
        }
    }
}

impl Nodes for Visit<'_> {
    type Node = MachineId;
    type Read = RecvStream;
    type Write = SendStream;

    /// The control plane nodes that are connected, those without a relay in
    /// between first.
    fn nodes(&self) -> Vec<MachineId> {
        let told = self.member.saved().told.clone();
        let nodes = told.machines_with(|role| role == Role::ControlPlane);
        let links = self.mesh.links().borrow().clone();
        let (direct, through_relay): (Vec<_>, Vec<_>) = nodes
            .into_iter()
            .filter(|node| links.contains_key(node))
            .partition(|node| links.get(node) == Some(&Route::Direct));

        [direct, through_relay].concat()
    }

    async fn open(&self, node: &MachineId) -> Result<(RecvStream, SendStream), NotOpened> {
        let opened = timeout(OPENS_WITHIN, async {
            let mut stream = self.mesh.open(node, VIEWER, Priority::Normal).await.ok()?;
            stream.write_message(b"null").await.ok()?;
            let answer = stream.read_message().await.ok()?;
            let answer: Result<(), CommandError> = serde_json::from_slice(&answer).ok()?;

            Some(answer.map(|()| (stream.recv, stream.send)))
        });

        match opened.await.ok().flatten() {
            Some(opened) => opened.map_err(NotOpened::Refused),
            None => Err(NotOpened::NoNode),
        }
    }
}

fn network(machines: BTreeSet<MachineId>, relays: Vec<RelayAddress>) -> Network {
    Network {
        machines,
        called: BTreeSet::new(),
        relays,
        public_relays: public_relays(),
    }
}

/// `None` if the machine did not answer.
async fn ask<A: DeserializeOwned>(
    mesh: &Mesh,
    machine: &MachineId,
    name: &str,
    question: &impl Serialize,
) -> Option<A> {
    let question = serde_json::to_vec(question).ok()?;
    let answer = mesh.ask(machine, name, Priority::Normal, &question).await;

    serde_json::from_slice(&answer.ok()?).ok()
}

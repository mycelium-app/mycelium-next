#![allow(dead_code, clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use runtime_ledger::{
    Facts, Ledger, LedgerError, LedgerKey, Outgoing,
    voter::{Seat, Voter},
};
use runtime_protocol::{
    id::{GroupId, MachineId},
    raw::RawJson,
    settings::{Group, GroupPolicy, Machine, Role, SettingId},
};
use tempfile::TempDir;
use tokio::{
    sync::mpsc,
    time::{Instant, sleep, timeout},
};

pub type Name = &'static str;

pub const ATLAS: Name = "atlas";
pub const ORION: Name = "orion";
pub const ARBITER: Name = "arbiter";
pub const WILLOW: Name = "willow";
pub const CEDAR: Name = "cedar";
pub const MAPLE: Name = "maple";
pub const EVERYONE: [Name; 6] = [ATLAS, ORION, ARBITER, WILLOW, CEDAR, MAPLE];

pub const LONG_ENOUGH: Duration = Duration::from_secs(25);
const STOPS_WITHIN: Duration = Duration::from_secs(120);

pub fn id(name: Name) -> MachineId {
    MachineId::new(name)
}

pub fn name(id: &MachineId) -> Name {
    EVERYONE
        .into_iter()
        .find(|name| *name == id.as_str())
        .unwrap()
}

pub fn machine(role: Role) -> RawJson {
    RawJson::of(&Machine {
        name: "machine".to_owned(),
        role,
        can_change_settings: role == Role::ControlPlane,
        vnc: false,
    })
    .unwrap()
}

pub fn group(move_when_offline: bool) -> RawJson {
    RawJson::of(&Group {
        name: "group".to_owned(),
        icon: "folder".to_owned(),
        colour: "blue".to_owned(),
        machines: BTreeSet::new(),
        move_when_offline,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::None,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    })
    .unwrap()
}

/// For changes that every machine may make.
pub fn anyone<T: Default>(_: &Facts) -> Result<T, Box<dyn Error + Send + Sync>> {
    Ok(T::default())
}

pub async fn set_machine(ledger: &Ledger, name: Name, role: Role) -> Result<(), LedgerError> {
    set(ledger, SettingId::Machine(id(name)), Some(machine(role))).await
}

pub async fn remove_machine(ledger: &Ledger, name: Name) -> Result<(), LedgerError> {
    set(ledger, SettingId::Machine(id(name)), None).await
}

pub async fn set_group(ledger: &Ledger, group: GroupId, moves: bool) -> Result<(), LedgerError> {
    let value = self::group(moves);
    set(ledger, SettingId::Group(Some(group)), Some(value)).await
}

pub async fn set(
    ledger: &Ledger,
    setting: SettingId,
    value: Option<RawJson>,
) -> Result<(), LedgerError> {
    ledger
        .change_settings(&[(setting, value)], &[], |_, _| Ok(()))
        .await
}

enum Running {
    ControlPlane(Ledger),
    Arbiter(Voter),
}

impl Running {
    async fn answer(&self, from: Name, question: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::ControlPlane(ledger) => ledger.answer(&id(from), question).await.ok(),
            Self::Arbiter(voter) => voter.answer(question).await.ok(),
        }
    }

    fn leader(&self) -> Option<Name> {
        match self {
            Self::ControlPlane(ledger) => ledger.leader().as_ref().map(name),
            Self::Arbiter(voter) => voter.leader().as_ref().map(name),
        }
    }
}

/// How badly the network treats messages, in percent.
#[derive(Clone, Copy, Default)]
pub struct Trouble {
    pub lost: u32,
    pub repeated: u32,
    pub longest_delay: u64,
}

#[derive(Default)]
struct State {
    running: BTreeMap<Name, Arc<Running>>,
    cut: BTreeSet<(Name, Name)>,
    trouble: Trouble,
    random: fastrand::Rng,
}

impl State {
    fn connected(&self, from: Name, to: Name) -> bool {
        self.running.contains_key(&from)
            && self.running.contains_key(&to)
            && !self.cut.contains(&(from.min(to), from.max(to)))
    }

    fn delay(&mut self) -> Duration {
        Duration::from_millis(self.random.u64(5..=self.trouble.longest_delay.max(5)))
    }

    fn chance(&mut self, percent: u32) -> bool {
        self.random.u32(0..100) < percent
    }
}

#[derive(Clone)]
pub struct Network {
    folder: Arc<TempDir>,
    key: LedgerKey,
    state: Arc<Mutex<State>>,
}

async fn deliver(
    state: Arc<Mutex<State>>,
    from: Name,
    mut delivery: mpsc::UnboundedReceiver<Outgoing>,
) {
    while let Some(outgoing) = delivery.recv().await {
        let Outgoing {
            to,
            question,
            reply,
        } = outgoing;
        let to = name(&to);
        let repeated = {
            let mut state = state.lock().unwrap();
            let percent = state.trouble.repeated;
            state.chance(percent)
        };
        if repeated {
            let (reply, _) = tokio::sync::oneshot::channel();
            let question = question.clone();
            tokio::spawn(pass(state.clone(), from, to, question, reply));
        }

        tokio::spawn(pass(state.clone(), from, to, question, reply));
    }
}

async fn pass(
    state: Arc<Mutex<State>>,
    from: Name,
    to: Name,
    question: Vec<u8>,
    reply: tokio::sync::oneshot::Sender<Vec<u8>>,
) {
    if !travel(&state, from, to).await {
        return;
    }

    let target = state.lock().unwrap().running.get(&to).cloned();
    let Some(target) = target else { return };
    let Some(answer) = target.answer(from, &question).await else {
        return;
    };
    drop(target);
    if travel(&state, to, from).await {
        let _ = reply.send(answer);
    }
}

async fn travel(state: &Mutex<State>, from: Name, to: Name) -> bool {
    let (delay, lost) = {
        let mut state = state.lock().unwrap();
        let percent = state.trouble.lost;
        (state.delay(), state.chance(percent))
    };
    sleep(delay).await;
    !lost && state.lock().unwrap().connected(from, to)
}

impl Network {
    pub async fn alone() -> Self {
        let network = Self {
            folder: Arc::new(folder()),
            key: LedgerKey::generate(),
            state: Arc::default(),
        };
        let (ledger, delivery) = Ledger::create(
            id(ATLAS),
            BTreeMap::from([
                (SettingId::Machine(id(ATLAS)), machine(Role::ControlPlane)),
                (SettingId::Group(None), group(true)),
            ]),
            network.key.clone(),
            &network.path(ATLAS),
        )
        .await
        .unwrap();
        network.run(ATLAS, Running::ControlPlane(ledger), delivery);
        network
    }

    pub async fn three() -> Self {
        let network = Self::alone().await;
        network.start(ORION).await;
        network.start(ARBITER).await;
        for (id, role) in [(ORION, Role::ControlPlane), (ARBITER, Role::Arbiter)] {
            network.let_vote(id, role).await;
        }

        network
    }

    /// Through atlas, which has to be on.
    pub async fn add_control_plane_node(&self, new: Name) {
        self.start(new).await;
        self.let_vote(new, Role::ControlPlane).await;
    }

    async fn let_vote(&self, new: Name, role: Role) {
        self.change(ATLAS, async |ledger| set_machine(ledger, new, role).await)
            .await;
        eventually("the new machine to vote", || {
            self.is_voter(ATLAS, new).then_some(())
        })
        .await;
    }

    pub fn path(&self, id: Name) -> PathBuf {
        self.folder.path().join(format!("{id}.db"))
    }

    pub fn key(&self) -> LedgerKey {
        self.key.clone()
    }

    fn run(&self, id: Name, running: Running, delivery: mpsc::UnboundedReceiver<Outgoing>) {
        self.state
            .lock()
            .unwrap()
            .running
            .insert(id, Arc::new(running));
        tokio::spawn(deliver(self.state.clone(), id, delivery));
    }

    pub async fn start(&self, id: Name) {
        let path = self.path(id);
        if id == ARBITER {
            let (voter, delivery) = Voter::open(self::id(id), Seat::Arbiter, &path)
                .await
                .unwrap();
            self.run(id, Running::Arbiter(voter), delivery);
        } else {
            let (ledger, delivery) = Ledger::open(self::id(id), self.key.clone(), &path)
                .await
                .unwrap();
            self.run(id, Running::ControlPlane(ledger), delivery);
        }
    }

    /// Stops a machine without warning, as far as the others can tell.
    pub async fn stop(&self, id: Name) {
        let mut running = self.state.lock().unwrap().running.remove(&id).unwrap();
        let users_end = async {
            loop {
                match Arc::try_unwrap(running) {
                    Ok(running) => break running,
                    Err(still_used) => {
                        running = still_used;
                        sleep(Duration::from_millis(5)).await;
                    }
                }
            }
        };
        let running = timeout(STOPS_WITHIN, users_end)
            .await
            .unwrap_or_else(|_| panic!("a question to {id} never ends"));
        let closed = async {
            match running {
                Running::ControlPlane(ledger) => ledger.close().await.unwrap(),
                Running::Arbiter(voter) => voter.close().await.unwrap(),
            }
        };
        timeout(STOPS_WITHIN, closed)
            .await
            .unwrap_or_else(|_| panic!("{id} never closes"));
    }

    pub fn trouble(&self, seed: u64, trouble: Trouble) {
        let mut state = self.state.lock().unwrap();
        state.random = fastrand::Rng::with_seed(seed);
        state.trouble = trouble;
    }

    pub fn cut(&self, one: Name, other: Name) {
        let link = (one.min(other), one.max(other));
        self.state.lock().unwrap().cut.insert(link);
    }

    pub fn cut_off(&self, id: Name) {
        for other in EVERYONE {
            self.cut(id, other);
        }
    }

    pub fn is_cut(&self, one: Name, other: Name) -> bool {
        let link = (one.min(other), one.max(other));
        self.state.lock().unwrap().cut.contains(&link)
    }

    pub fn heal(&self) {
        self.state.lock().unwrap().cut.clear();
    }

    /// Runs `work` with the ledger of a machine that is on.
    pub async fn with<T>(&self, id: Name, work: impl AsyncFnOnce(&Ledger) -> T) -> Option<T> {
        let running = self.state.lock().unwrap().running.get(&id).cloned()?;
        match &*running {
            Running::ControlPlane(ledger) => Some(work(ledger).await),
            Running::Arbiter(_) => None,
        }
    }

    pub async fn change<T, E: std::fmt::Debug>(
        &self,
        id: Name,
        work: impl AsyncFnOnce(&Ledger) -> Result<T, E>,
    ) -> T {
        self.with(id, work).await.unwrap().unwrap()
    }

    pub fn facts(&self, id: Name) -> Arc<Facts> {
        let running = self.state.lock().unwrap().running[&id].clone();
        match &*running {
            Running::ControlPlane(ledger) => ledger.facts().unwrap(),
            Running::Arbiter(_) => panic!("an arbiter cannot read"),
        }
    }

    pub fn leader_seen_by(&self, id: Name) -> Option<Name> {
        self.state.lock().unwrap().running.get(&id)?.leader()
    }

    pub fn leads(&self, id: Name) -> bool {
        self.leader_seen_by(id) == Some(id)
    }

    fn is_voter(&self, asked: Name, id: Name) -> bool {
        self.voters(asked).contains(&id)
    }

    pub fn voters(&self, asked: Name) -> BTreeSet<Name> {
        let running = self.state.lock().unwrap().running[&asked].clone();
        let voters = match &*running {
            Running::ControlPlane(ledger) => ledger.voters(),
            Running::Arbiter(voter) => voter.voters(),
        };
        voters.iter().map(name).collect()
    }

    pub fn members(&self, asked: Name) -> BTreeSet<Name> {
        let running = self.state.lock().unwrap().running[&asked].clone();
        let members = match &*running {
            Running::ControlPlane(ledger) => ledger.members(),
            Running::Arbiter(voter) => voter.members(),
        };
        members.iter().map(name).collect()
    }

    pub async fn tells_members(&self, asked: Name, from: Name) -> bool {
        let running = self.state.lock().unwrap().running[&asked].clone();
        running.answer(from, br#""members""#).await.is_some()
    }

    pub fn arbiter_is_in_touch(&self) -> bool {
        let running = self.state.lock().unwrap().running[ARBITER].clone();
        match &*running {
            Running::Arbiter(voter) => voter.is_in_touch(),
            Running::ControlPlane(_) => false,
        }
    }

    pub async fn leader_among(&self, ids: &[Name]) -> Name {
        eventually("a leader", || ids.iter().copied().find(|id| self.leads(id))).await
    }

    pub async fn secret_arrives(&self, id: Name, value: &str) {
        eventually(value, || {
            let facts = self.facts(id);
            (facts.secrets.get("secret").map(String::as_str) == Some(value)).then_some(())
        })
        .await;
    }

    pub async fn set_secret(&self, id: Name, value: &str) {
        self.change(id, async |ledger| {
            ledger.set_secret("secret", None, Some(value)).await
        })
        .await;
    }
}

pub async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = check() {
            return found;
        }

        assert!(
            started.elapsed() < LONG_ENOUGH,
            "waited {LONG_ENOUGH:?} for {what}"
        );
        sleep(Duration::from_millis(20)).await;
    }
}

/// In memory where there is such a folder, because the simulations write to
/// disk thousands of times.
fn folder() -> TempDir {
    TempDir::new_in("/dev/shm")
        .or_else(|_| TempDir::new())
        .unwrap()
}

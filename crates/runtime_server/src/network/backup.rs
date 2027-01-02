//! What the ledger keeps about backup, and a new network from a backed up ledger.

use runtime_backup::KeyId;
use runtime_protocol::{
    backup::{Request, Storage},
    command::Reply,
};

use super::*;

/// The name of the secret that holds the [`Plan`].
const PLAN: &str = "backup";

/// How this network is backed up. It is one secret, so that all of it changes at
/// once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub series: String,
    pub storage: Storage,
    /// Those that still have to be removed from the repository.
    pub replaced_keys: Vec<KeyId>,
    pub every_hours: u32,
    pub keep: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupQuestion {
    /// A person asks, on the machine that sends this.
    Person(Request),
    /// What a control plane node knows of the backups.
    Known,
    /// Has a control plane node read the plan again, and back up if it is told to.
    LookAgain { back_up: bool },
}

/// What a copy of the ledger belongs to.
pub struct LedgerCopy {
    pub at: u64,
    pub key: [u8; 32],
    pub machine: MachineId,
    pub machine_name: String,
}

/// What a new network starts from.
pub struct StartOver {
    pub name: String,
    pub ledger: PathBuf,
    pub key: [u8; 32],
    /// The control plane nodes that were backed up. This machine takes their place in
    /// each group.
    pub nodes: BTreeSet<MachineId>,
    pub storage: Storage,
    pub series: String,
}

impl Network {
    pub fn backup_plan(&self) -> Answer<Option<Plan>> {
        let facts = self.place()?.facts()?;
        let plan = facts.secrets.get(PLAN).map(|plan| {
            serde_json::from_str(plan).map_err(|_| {
                refusal(
                    ErrorReason::Unavailable,
                    "A newer version of Mycelium Runtime set up the backup. Update this machine",
                )
            })
        });
        plan.transpose()
    }

    /// Refuses if the plan is not `before` any more.
    pub async fn save_backup_plan(&self, before: Option<&Plan>, next: Option<&Plan>) -> Answer<()> {
        let place = self.place()?;
        let [before, next] = [before, next].map(|plan| plan.map(json).transpose());
        let (before, next) = (before?, next?);
        let [before, next] = [&before, &next].map(|plan| plan.as_ref().map(RawJson::as_str));
        let saved = place.ledger()?.set_secret(PLAN, before, next);
        saved.await.map_err(not_changed)
    }

    /// `None` if the node did not answer.
    pub async fn ask_about_backup<A: DeserializeOwned>(
        &self,
        node: &MachineId,
        question: &BackupQuestion,
    ) -> Option<A> {
        ask(&self.place().ok()?.mesh, node, BACKUP, question).await
    }

    pub async fn pass_on_backup(&self, request: Request) -> Answer<Reply> {
        let question = BackupQuestion::Person(request);
        self.place()?.ask_control_plane(BACKUP, &question).await
    }

    /// Writes the ledger as this control plane node knows it to a new file.
    pub async fn copy_ledger(&self, to: PathBuf) -> Answer<LedgerCopy> {
        let place = self.place()?;
        let key = place.saved.ledger_key.ok_or_else(out_of_contact)?;
        let machine = place.mesh.machine().clone();
        let machine_name = place.name_of(&machine);
        let copied = blocking(move || {
            let ledger = place.ledger()?;
            ledger.copy_to(&to).map_err(not_changed)
        });
        Ok(LedgerCopy {
            at: copied.await?,
            key,
            machine,
            machine_name,
        })
    }

    pub fn name_of(&self, machine: &MachineId) -> String {
        let place = self.place();
        place.map_or_else(|_| machine.to_string(), |place| place.name_of(machine))
    }

    pub fn left_chats(&self) -> BTreeSet<ChatId> {
        self.0.left.all()
    }

    /// Keeps chats from running here, although this machine has them.
    pub async fn set_aside(&self, chats: BTreeSet<ChatId>) -> Answer<()> {
        let network = self.clone();
        let set_aside = blocking(move || network.0.left.add(chats)).await;
        set_aside.map_err(|error| failed(&error))
    }

    /// Makes this machine the first of a new network that has everything the ledger
    /// at `from.ledger` says. `bring` gets the chats of that ledger, brings what
    /// there is of them to this machine with [`Network::set_aside`], and returns those
    /// that can go on here. Until all of that is done this machine is in no network.
    pub async fn start_over(
        &self,
        from: StartOver,
        bring: impl AsyncFnOnce(BTreeSet<ChatId>) -> Answer<BTreeSet<ChatId>>,
    ) -> Answer<()> {
        let _changing = self.0.changing.lock().await;
        self.refuse_second_network()?;
        let secret = SecretKey::generate();
        let me = secret.machine();
        let folder = self.0.folder.clone();
        let made = blocking(move || fs::create_dir_all(folder)).await;
        made.map_err(|error| failed(&error.into()))?;
        let path = self.0.folder.join(format!("ledger-{me}.db"));
        let key = from.key;
        let chats = match prepare(&me, from, &path, bring).await {
            Ok(chats) => chats,
            Err(error) => {
                let _ = blocking(move || fs::remove_file(path)).await;
                return Err(error);
            }
        };

        let saved = Saved {
            secret: secret.to_bytes(),
            ledger_key: Some(key),
            contact: None,
            joined_at: Some(now()),
            told: Told::default(),
        };
        let started = async {
            let mesh = self.reach(secret).await?;
            self.run(mesh.into(), None, saved, None).await?;
            for chat in chats {
                self.take_back(chat).await?;
            }

            Ok(())
        };
        started.await.map_err(|error| failed(&error))
    }
}

/// Makes the new ledger, and returns every chat it has.
async fn prepare(
    me: &MachineId,
    from: StartOver,
    path: &Path,
    bring: impl AsyncFnOnce(BTreeSet<ChatId>) -> Answer<BTreeSet<ChatId>>,
) -> Answer<BTreeSet<ChatId>> {
    let machine = json(&Machine {
        name: from.name,
        role: Role::ControlPlane,
        can_change_settings: true,
        vnc: false,
    })?;
    let key = LedgerKey::from_bytes(from.key);
    let started = Ledger::start_over(me.clone(), machine, key, &from.ledger, path).await;
    let (ledger, _delivery) = started.map_err(|error| failed(&error.into()))?;
    let facts = ledger.facts().map_err(not_changed)?;
    let groups = facts.settings.iter().filter_map(|(id, value)| {
        let SettingId::Group(_) = id else {
            return None;
        };
        let mut group: Group = value.read().ok()?;
        let is_for_nodes = !group.machines.is_disjoint(&from.nodes);
        group.machines = is_for_nodes.then(|| me.clone()).into_iter().collect();
        Some(json(&group).map(|group| (id.clone(), Some(group))))
    });
    let groups: Vec<_> = groups.collect::<Answer<_>>()?;
    let changed = ledger.change_settings(&groups, &[], |_, _| Ok(())).await;
    changed.map_err(not_changed)?;

    let plan = facts.secrets.get(PLAN);
    if let Some(plan) = plan.and_then(|plan| serde_json::from_str::<Plan>(plan).ok()) {
        let plan = json(&Plan {
            series: from.series,
            replaced_keys: Vec::new(),
            storage: from.storage,
            ..plan
        })?;
        let saved = ledger.set_secret(PLAN, None, Some(plan.as_str())).await;
        saved.map_err(not_changed)?;
    }

    let chats: BTreeSet<ChatId> = facts.chats.keys().copied().collect();
    for chat in bring(chats.clone()).await? {
        let Some(known) = facts.chats.get(&chat) else {
            continue;
        };
        let allowed = |facts: &Facts| {
            may_host(facts, known.group, me)?;
            Ok(NewOwner {
                keeps_answers: keeps_answers(facts, known),
                clears_machine: false,
            })
        };
        let moved = ledger.move_chat(chat, known.term, me, allowed).await;
        if let Err(error) = moved {
            eprintln!("Chat {chat} can only be read after the restore: {error}");
        }
    }

    ledger.close().await.map_err(not_changed)?;
    Ok(chats)
}

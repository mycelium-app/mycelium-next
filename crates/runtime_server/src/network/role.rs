//! A machine that becomes a control plane node or a worker while it runs.

use super::*;

pub(super) const LET_GO: &str = "let_go";
const LET_GO_WITHIN: Duration = Duration::from_secs(5);
const ASK_AS_VOTER: Duration = Duration::from_secs(10);
const IN_USE_AGAIN: Duration = Duration::from_millis(100);

impl Network {
    /// Gives this machine the role that the settings name, each time that is another one.
    /// Its chats, channels and connections go on. Never returns.
    pub async fn keep_role(&self) {
        let mut settings = self.follow_settings();
        let mut told = None;
        loop {
            let taken = self.take_role().await;
            let problem = taken.err().map(|error| format!("{error:#}"));
            if let Some(problem) = &problem
                && told.as_ref() != Some(problem)
            {
                eprintln!("This machine cannot take its new role yet: {problem}");
            }

            told = problem;
            let is_waiting = self.place().is_ok_and(|place| place.waits_for_role());
            let ask_again = if is_waiting { ASK_AGAIN } else { ASK_AS_VOTER };
            tokio::select! {
                _ = settings.changed() => {}
                () = sleep(ask_again) => {}
            }
        }
    }

    async fn take_role(&self) -> Result<()> {
        let Ok(place) = self.place() else {
            return Ok(());
        };
        let Some(saved) = place.saved_for_new_role().await else {
            return Ok(());
        };

        {
            let _changing = self.0.changing.lock().await;
            let is_still_here = |now: Arc<Place>| Arc::ptr_eq(&now, &place);
            if !self.place().is_ok_and(is_still_here) {
                return Ok(());
            }

            let _last = place.taking_in.acquire().await?;
            let told = place.told.borrow().clone();
            let saved = Saved { told, ..saved };
            let (mesh, rights) = (place.mesh.clone(), place.rights.clone());
            self.run(mesh, Some(rights), saved, None).await?;
            place.taking_in.close();
        }

        let had_ledger = place.ledger.is_some();
        let me = place.mesh.machine().clone();
        place.close().await?;
        let _changing = self.0.changing.lock().await;
        let is_back = self.place().is_ok_and(|now| now.ledger.is_some());
        if had_ledger && !is_back {
            self.delete_ledger(&me).await?;
        }

        Ok(())
    }

    /// Nothing may have the ledger open.
    pub(super) async fn delete_ledger(&self, me: &MachineId) -> Result<()> {
        let ledger = format!("ledger-{me}.db");
        let files =
            ["", "-wal", "-shm", ".lock"].map(|end| self.0.folder.join(format!("{ledger}{end}")));
        blocking(move || {
            for file in files {
                match fs::remove_file(&file) {
                    Err(error) if error.kind() != io::ErrorKind::NotFound => {
                        return Err(error).context("The copy of the ledger could not be deleted");
                    }
                    _ => {}
                }
            }

            Ok(())
        })
        .await
    }
}

impl Place {
    /// Whether this node can answer from its ledger. One that is about to become a control
    /// plane node, or to stop being one, asks the others.
    pub(super) fn takes_part(&self) -> bool {
        let facts = self.facts();
        facts.is_ok_and(|facts| role_in(&facts, self.mesh.machine()) == Some(Role::ControlPlane))
    }

    /// `None` as long as this machine stays as it is. A control plane node asks the others too,
    /// as nobody can tell it about its new role once it has no vote.
    async fn saved_for_new_role(&self) -> Option<Saved> {
        let role = self.settings_of(self.mesh.machine())?.role;
        match &self.ledger {
            None if role == Role::ControlPlane => {
                let (contact, key) = self.ask_for_key().await?;
                Some(Saved {
                    ledger_key: Some(key),
                    contact: Some(contact),
                    ..self.saved.clone()
                })
            }
            Some(ledger) => {
                let is_let_go = self.is_let_go(ledger).await;
                is_let_go.then(|| Saved {
                    ledger_key: None,
                    ..self.saved.clone()
                })
            }
            None => None,
        }
    }

    fn waits_for_role(&self) -> bool {
        self.takes_part() != self.ledger.is_some()
    }

    async fn ask_for_key(&self) -> Option<(MachineId, [u8; 32])> {
        for node in self.other_nodes() {
            let asked = ask::<_, Option<Welcome>>(&self.mesh, &node, WELCOME, &());
            let welcome = timeout(LET_GO_WITHIN, asked).await.ok().flatten().flatten();
            if let Some(key) = welcome.and_then(|welcome| welcome.ledger_key) {
                return Some((node, key));
            }
        }

        None
    }

    /// Whether a control plane node says so that knows at least as much as this one. Until
    /// then the others may still need the vote of this machine.
    async fn is_let_go(&self, ledger: &Ledger) -> bool {
        let known = ledger.facts().map_or(0, |facts| facts.at);
        let asked = self.other_nodes().into_iter().map(|node| async move {
            let asked = ask::<_, Option<u64>>(&self.mesh, &node, LET_GO, &());
            timeout(LET_GO_WITHIN, asked).await.ok().flatten().flatten()
        });
        let answers = join_all(asked).await;
        answers.into_iter().flatten().any(|at| at >= known)
    }

    /// The state of the ledger in which `machine` is a worker and has no vote any more.
    pub(super) fn let_go(&self, machine: &MachineId) -> Option<u64> {
        let ledger = self.ledger.as_ref()?;
        let facts = ledger.facts().ok()?;
        let is_worker = role_in(&facts, machine) == Some(Role::Worker);
        (is_worker && !ledger.members().contains(machine)).then_some(facts.at)
    }

    /// Refuses another role for a machine whose version could not take it.
    pub(super) async fn check_new_roles(&self, changes: &SettingChanges) -> Answer<()> {
        for (id, value) in changes {
            let (SettingId::Machine(id), Some(value)) = (id, value) else {
                continue;
            };
            let next = value.read::<Machine>().ok();
            let (Some(now), Some(next)) = (self.settings_of(id), next) else {
                continue;
            };
            let is_connected = || self.mesh.links().borrow().contains_key(id);
            if now.role == next.role || id == self.mesh.machine() || !is_connected() {
                continue;
            }

            let asked = ask::<_, Option<u64>>(&self.mesh, id, LET_GO, &());
            let answer = timeout(LET_GO_WITHIN, asked).await.ok().flatten();
            if answer.is_none() && is_connected() {
                return Err(refusal(
                    ErrorReason::Unavailable,
                    format!(
                        "{} has a version of Mycelium Runtime that cannot change its role. Update it first",
                        now.name
                    ),
                ));
            }
        }

        Ok(())
    }

    pub(super) fn other_nodes(&self) -> Vec<MachineId> {
        let mut nodes = self.control_plane();
        nodes.retain(|node| node != self.mesh.machine());
        nodes
    }

    /// Waits until nobody uses this place any more, and closes its ledger.
    async fn close(mut self: Arc<Self>) -> Result<()> {
        let place = loop {
            match Arc::try_unwrap(self) {
                Ok(place) => break place,
                Err(in_use) => self = in_use,
            }

            sleep(IN_USE_AGAIN).await;
        };
        if let Some(ledger) = place.ledger {
            ledger.close().await?;
        }

        Ok(())
    }
}

pub(super) fn role_in(facts: &Facts, machine: &MachineId) -> Option<Role> {
    let settings = facts.settings.get(&SettingId::Machine(machine.clone()))?;
    settings.read::<Machine>().ok().map(|machine| machine.role)
}

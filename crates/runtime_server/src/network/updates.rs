//! Which machine of the network gets a new version of Runtime next. The leader
//! of the ledger decides.

use runtime_protocol::updates::{
    ArbiterOrder, ArbiterReport, Installed, UPDATES_FOR_ARBITER, UpdateState, Updates,
};
use serde_json::json;
use tokio::sync::Notify;

use super::*;
use crate::updates::{Installer, Order, Told, failed_version};

pub const UPDATES: &str = "updates";
pub const UPDATE_MACHINE: &str = "update_machine";
const SHOW_STATE_EVERY: Duration = Duration::from_secs(1);
const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(10 * 60);
const TRY_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);
const ANSWER_ORDER_WITHIN: Duration = Duration::from_secs(5);
const COMES_BACK_WITHIN: Duration = Duration::from_secs(10 * 60);
/// A machine that no leader asks for this long goes on without one.
const WITHOUT_LEADER_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Between two voters that go on without a leader.
const TURNS_APART: Duration = Duration::from_secs(10 * 60);
const CHOOSE_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(5)
};
/// A new leader first has to be connected to every machine.
const LEADS_FOR: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(30)
};

/// What people ordered at this node, while it leads.
#[derive(Default)]
pub struct Orders {
    /// For arbiters, which cannot remember an order themselves.
    arbiters: StdMutex<BTreeMap<MachineId, OrderForArbiter>>,
    is_new: Notify,
}

struct OrderForArbiter {
    to: String,
    is_sent: bool,
}

enum Reached {
    /// It is offline, or does not answer in time.
    No,
    /// Its version tells nothing about updates.
    ToldNothing,
    Told(Told),
}

/// A machine as the leader sees it.
struct Seen {
    machine: MachineId,
    role: Role,
    is_leader: bool,
    is_online: bool,
    /// Also while it restarts for the update.
    is_updating: bool,
    told: Option<Told>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Next {
    is_automatic: bool,
    role: Role,
    machine: MachineId,
    to: String,
}

/// What a leader remembers from one choice to the next.
#[derive(Default)]
struct Queue {
    leads_since: Option<Instant>,
    /// The version that does not work on a machine, also while that is offline.
    failed: BTreeMap<MachineId, String>,
    ordered: BTreeMap<(MachineId, String), Instant>,
}

impl Network {
    /// Follows which versions there are, and updates this machine by itself
    /// while no leader can order it. The machine tells its own state at once.
    pub fn keep_updated(self, installer: impl Installer) -> impl Future<Output = ()> + Send {
        self.0.updates.start(installer);
        async move {
            let updates = &self.0.updates;
            let mut due = interval(SHOW_STATE_EVERY);
            let mut next_look = Instant::now();
            let mut next_try = Instant::now();
            let mut is_in_reach = true;
            loop {
                due.tick().await;
                updates.tell();
                let place = self.place().ok();
                let is_alone = place.is_none_or(|place| place.may_update_alone());
                if is_alone && Instant::now() >= next_try && updates.install_newest() {
                    next_try = Instant::now() + TRY_AGAIN_AFTER;
                }

                if Instant::now() < next_look {
                    continue;
                }

                let looked = updates.look().await;
                let wait = match &looked {
                    Ok(()) => LOOK_EVERY,
                    Err(error) => {
                        if is_in_reach {
                            eprintln!("The newest version could not be read: {error:#}");
                        }

                        LOOK_AGAIN_AFTER
                    }
                };
                is_in_reach = looked.is_ok();
                next_look = Instant::now() + wait;
            }
        }
    }

    /// Returns once the machine has agreed to update when its turn comes.
    pub async fn update_machine(&self, machine: &MachineId) -> Answer<()> {
        let place = self.place()?;
        let answer = place.update_machine(place.mesh.machine(), machine).await;
        if let Some(answer) = answer {
            return answer;
        }

        for node in place.control_plane() {
            let answer = ask(&place.mesh, &node, UPDATE_MACHINE, machine).await;
            let answer: Option<Option<Answer<()>>> = answer;
            if let Some(answer) = answer.flatten() {
                return answer;
            }
        }

        Err(out_of_contact())
    }
}

impl Place {
    /// `None` if this node does not lead.
    pub(super) async fn update_machine(
        &self,
        caller: &MachineId,
        machine: &MachineId,
    ) -> Option<Answer<()>> {
        if !self.leads() {
            return None;
        }

        Some(self.take_order(caller, machine).await)
    }

    async fn take_order(&self, caller: &MachineId, machine: &MachineId) -> Answer<()> {
        let allowed = self.rules().may_change_settings(caller);
        allowed.map_err(not_allowed)?;
        let settings = self.settings_of(machine).ok_or_else(|| {
            refusal(
                ErrorReason::InvalidRequest,
                "This machine is not in the network",
            )
        })?;
        let Machine { name, role, .. } = settings;
        let told = match self.order(machine, role, Order::Report).await {
            Reached::Told(told) => told,
            Reached::No => return Err(no_answer_from(&name)),
            Reached::ToldNothing => {
                return Err(refusal(
                    ErrorReason::NotAllowed,
                    format!("{name} has a version of Mycelium Runtime that cannot update itself"),
                ));
            }
        };
        if told.status.installed == Installed::Nix {
            return Err(refusal(
                ErrorReason::NotAllowed,
                format!("{name} was installed through Nix, so only Nix can update it"),
            ));
        }

        let is_under_way = matches!(
            told.status.state,
            UpdateState::Updating { .. } | UpdateState::Waiting { .. }
        );
        if is_under_way {
            return Ok(());
        }

        let to = told.status.newer.ok_or_else(|| {
            refusal(
                ErrorReason::InvalidRequest,
                format!("{name} knows of no newer version of Mycelium Runtime"),
            )
        })?;
        let seen = self.look_at_machines().await;
        let is_there = |it: &&Seen| it.is_online || it.is_updating;
        let online = seen.iter().filter(is_there);
        let online = online.map(|it| it.machine.clone()).collect();
        if !self.ledger()?.can_restart(machine, &online) {
            return Err(refusal(
                ErrorReason::Unavailable,
                format!(
                    "Too many control plane nodes and arbiters are offline, so the network would stop while {name} restarts. Try again when they are online"
                ),
            ));
        }

        let agreed = self.order(machine, role, Order::Wait { to }).await;
        if !matches!(agreed, Reached::Told(_)) {
            return Err(no_answer_from(&name));
        }

        self.orders.is_new.notify_one();
        Ok(())
    }

    /// Lets one machine after another update, while this node leads.
    pub(super) async fn keep_updates_in_order(self: Arc<Self>) {
        let Some(ledger) = &self.ledger else {
            return;
        };
        let mut due = interval(CHOOSE_EVERY);
        let mut queue = Queue::default();
        loop {
            tokio::select! {
                _ = due.tick() => {}
                () = self.orders.is_new.notified() => {}
            }
            if !self.leads() {
                queue = Queue::default();
                self.ordered_arbiters().clear();
                continue;
            }

            let seen = self.look_at_machines().await;
            queue.remember_failures(&seen);
            let since = queue.leads_since.get_or_insert_with(Instant::now);
            if since.elapsed() < LEADS_FOR {
                continue;
            }

            let online = seen.iter().filter(|it| it.is_online);
            let online = online.map(|it| it.machine.clone()).collect();
            let by_hand = self.updated_by_hand();
            let can_restart = |machine: &MachineId| ledger.can_restart(machine, &online);
            let next = queue.next(&seen, by_hand.as_ref(), can_restart);
            if let Some(next) = next {
                let Next {
                    role, machine, to, ..
                } = next;
                let order = Order::Update { to: to.clone() };
                self.order(&machine, role, order).await;
                queue.ordered.insert((machine, to), Instant::now());
            }
        }
    }

    /// Whether this machine goes on without a leader: none has asked it for a
    /// day, it is not updated by hand, and the network loses no vote.
    fn may_update_alone(&self) -> bool {
        let unasked = self.updates.unasked_for();
        if unasked < WITHOUT_LEADER_AFTER {
            return false;
        }

        let me = self.mesh.machine();
        let by_hand = self.updated_by_hand();
        if by_hand.is_none_or(|by_hand| by_hand.contains(me)) {
            return false;
        }

        let Some(ledger) = &self.ledger else {
            return true;
        };
        let mut online: BTreeSet<_> = self.mesh.links().borrow().keys().cloned().collect();
        let nodes = self.control_plane();
        let before = nodes.iter().take_while(|node| *node != me).count();
        let is_my_turn = unasked >= WITHOUT_LEADER_AFTER + TURNS_APART * before as u32;
        let is_updating = |node: &MachineId| {
            let updates = self.routing.about(node).and_then(|about| about.updates);
            updates.is_some_and(|it| matches!(it.state, UpdateState::Updating { .. }))
        };
        let another_updates = nodes
            .iter()
            .any(|node| online.contains(node) && is_updating(node));
        if !is_my_turn || another_updates {
            return false;
        }

        online.insert(me.clone());
        let voters = ledger.voters();
        let is_vote_lost = voters.intersection(&online).count() * 2 <= voters.len();
        is_vote_lost || ledger.can_restart(me, &online)
    }

    async fn look_at_machines(&self) -> Vec<Seen> {
        let leader = self.mesh.machine();
        let gone = self.gone.borrow().clone();
        let links = self.mesh.links().borrow().clone();
        let machines = self.machines().into_iter().map(|(machine, role)| {
            let away = gone.get(&machine).map(|at| now().0.saturating_sub(at.0));
            let is_away_briefly =
                away.is_some_and(|ms| u128::from(ms) < COMES_BACK_WITHIN.as_millis());
            let comes_back = links.contains_key(&machine) || is_away_briefly;
            async move {
                let reached = self.order(&machine, role, Order::Report).await;
                let is_online = !matches!(reached, Reached::No);
                let told = match reached {
                    Reached::Told(told) => Some(told),
                    Reached::No | Reached::ToldNothing => None,
                };
                let is_updating = match &told {
                    Some(told) => matches!(told.status.state, UpdateState::Updating { .. }),
                    None => {
                        let about = self.routing.about(&machine);
                        let state = about.and_then(|about| about.updates).map(|it| it.state);
                        matches!(state, Some(UpdateState::Updating { .. })) && comes_back
                    }
                };
                Seen {
                    is_leader: machine == *leader,
                    machine,
                    role,
                    is_online,
                    is_updating,
                    told,
                }
            }
        });
        join_all(machines).await
    }

    /// Gives an order to a machine, and hears what it tells then.
    async fn order(&self, machine: &MachineId, role: Role, order: Order) -> Reached {
        if machine == self.mesh.machine() {
            let told = self.updates.follow(order);
            return told.map_or(Reached::ToldNothing, Reached::Told);
        }

        let is_connected = self.mesh.links().borrow().contains_key(machine);
        if !is_connected {
            return Reached::No;
        }

        let asked = async {
            if role == Role::Arbiter {
                return self.order_arbiter(machine, order).await;
            }

            let answer: Option<Option<Told>> = ask(&self.mesh, machine, UPDATES, &order).await;
            answer.flatten()
        };
        match timeout(ANSWER_ORDER_WITHIN, asked).await {
            Ok(Some(told)) => Reached::Told(told),
            Ok(None) => Reached::ToldNothing,
            Err(_) => Reached::No,
        }
    }

    /// Lets every machine see what the arbiter reports.
    async fn order_arbiter(&self, arbiter: &MachineId, order: Order) -> Option<Told> {
        let question = match &order {
            Order::Update { to } => ArbiterOrder::Update { to: to.clone() },
            Order::Report | Order::Wait { .. } => ArbiterOrder::Report,
        };
        let report = ask(&self.mesh, arbiter, UPDATES_FOR_ARBITER, &question).await;
        let ArbiterReport {
            version,
            updates: mut status,
        } = report?;
        let failed = failed_version(&status.state);
        {
            let mut ordered = self.ordered_arbiters();
            match order {
                Order::Report => {}
                Order::Wait { to } => {
                    let order = OrderForArbiter { to, is_sent: false };
                    ordered.insert(arbiter.clone(), order);
                }
                Order::Update { .. } => {
                    if let Some(order) = ordered.get_mut(arbiter) {
                        order.is_sent = true;
                    }
                }
            }

            let is_over = |order: &mut OrderForArbiter| {
                status.newer.is_none() || (order.is_sent && failed.is_some())
            };
            if ordered.get_mut(arbiter).is_some_and(is_over) {
                ordered.remove(arbiter);
            }

            if let Some(order) = ordered.get(arbiter) {
                let is_shown = match status.state {
                    UpdateState::Updating { .. } => false,
                    UpdateState::NotDownloaded { .. } => !order.is_sent,
                    _ => true,
                };
                if is_shown {
                    status.state = UpdateState::Waiting {
                        to: order.to.clone(),
                    };
                }
            }
        }

        let report = json!({ "about": { "version": version, "updates": status } });
        self.routing.hear(arbiter.clone(), report, Duration::ZERO);
        Some(Told { status, failed })
    }

    fn ordered_arbiters(&self) -> std::sync::MutexGuard<'_, BTreeMap<MachineId, OrderForArbiter>> {
        let ordered = self.orders.arbiters.lock();
        ordered.unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `None` if the setting cannot be read.
    fn updated_by_hand(&self) -> Option<BTreeSet<MachineId>> {
        let told = self.told.borrow();
        let id = Updates::setting_id();
        let setting = told.settings.iter().find(|(setting, _)| *setting == id);
        match setting {
            Some((_, value)) => value.read::<Updates>().ok().map(|it| it.by_hand),
            None => Some(BTreeSet::new()),
        }
    }
}

impl Queue {
    fn remember_failures(&mut self, seen: &[Seen]) {
        let is_member = |machine: &MachineId| seen.iter().any(|it| it.machine == *machine);
        self.failed.retain(|machine, _| is_member(machine));
        for it in seen {
            let Some(told) = &it.told else {
                continue;
            };
            match &told.failed {
                Some(version) => self.failed.insert(it.machine.clone(), version.clone()),
                None => self.failed.remove(&it.machine),
            };
        }
    }

    /// What people ordered goes first. A machine that has to stay up holds back
    /// no other. There are no automatic updates without `by_hand`.
    fn next(
        &self,
        seen: &[Seen],
        by_hand: Option<&BTreeSet<MachineId>>,
        can_restart: impl Fn(&MachineId) -> bool,
    ) -> Option<Next> {
        if seen.iter().any(|it| it.is_updating) {
            return None;
        }

        let mut seen: Vec<_> = seen.iter().collect();
        seen.sort_by_key(|it| (turn_of(it.role), it.is_leader, it.machine.clone()));
        let waiting = seen.iter().filter_map(|it| self.wants(it, by_hand));
        let (automatic, ordered): (Vec<_>, Vec<_>) = waiting.partition(|it| it.is_automatic);
        let mut in_order = ordered.into_iter().chain(automatic);
        in_order.find(|it| can_restart(&it.machine))
    }

    fn wants(&self, seen: &Seen, by_hand: Option<&BTreeSet<MachineId>>) -> Option<Next> {
        let status = &seen.told.as_ref()?.status;
        if status.installed == Installed::Nix {
            return None;
        }

        let next = |is_automatic, to: &String| Next {
            is_automatic,
            role: seen.role,
            machine: seen.machine.clone(),
            to: to.clone(),
        };
        if let UpdateState::Waiting { to } = &status.state {
            return Some(next(false, to));
        }

        if matches!(status.state, UpdateState::NotDownloaded { .. }) {
            return None;
        }

        let newer = status.newer.as_ref()?;
        let is_by_hand = by_hand.is_none_or(|it| it.contains(&seen.machine));
        let has_failed = self.failed.values().any(|version| version == newer);
        let ordered_at = self.ordered.get(&(seen.machine.clone(), newer.clone()));
        let is_too_soon = ordered_at.is_some_and(|at| at.elapsed() < TRY_AGAIN_AFTER);
        let may_go = !is_by_hand && !has_failed && !is_too_soon;
        may_go.then(|| next(true, newer))
    }
}

fn turn_of(role: Role) -> u8 {
    match role {
        Role::ControlPlane => 0,
        Role::Arbiter => 1,
        Role::Worker | Role::Viewer => 2,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::updates::UpdateStatus;
    use tempfile::TempDir;
    use tokio::sync::watch;

    use super::{
        super::tools::tests::{LONG_ENOUGH, atlas_and_another, open},
        *,
    };
    use crate::updates::tests::{All, Outcome, StandIn};

    const NEWEST: &str = "1.1.0";

    struct Updating {
        network: Network,
        installer: StandIn,
        keeping: tokio::task::JoinHandle<()>,
        _folder: TempDir,
    }

    /// The first is alone in a new network until others join it.
    async fn first(name: &'static str, all: &Arc<All>) -> Updating {
        let (network, folder) = open().await;
        network.create(name.to_owned()).await.unwrap();
        started(network, folder, name, all)
    }

    async fn joined(to: &Updating, name: &'static str, role: Role, all: &Arc<All>) -> Updating {
        let (network, folder) = open().await;
        atlas_and_another(&to.network, &network, name, role).await;
        started(network, folder, name, all)
    }

    fn started(network: Network, folder: TempDir, name: &'static str, all: &Arc<All>) -> Updating {
        let installer = StandIn::new(name, all);
        let keeping = tokio::spawn(network.clone().keep_updated(installer.clone()));
        Updating {
            network,
            installer,
            keeping,
            _folder: folder,
        }
    }

    impl Updating {
        fn machine(&self) -> MachineId {
            self.network.machine().unwrap()
        }

        async fn has_newest(&self) {
            let reached = self.installer.wait_for(NEWEST, &UpdateState::Idle);
            timeout(LONG_ENOUGH, reached).await.unwrap();
        }

        /// Loses its network at once, as a machine that is switched off.
        fn stop(&self) {
            self.keeping.abort();
            self.network.0.running.send_replace(None);
        }
    }

    async fn begun(all: &All, count: usize) -> Vec<&'static str> {
        timeout(LONG_ENOUGH, all.begun(count)).await.unwrap()
    }

    async fn update_by_hand(on: &Updating, machines: &[MachineId]) {
        let by_hand = machines.iter().cloned().collect();
        let value = json(&Updates { by_hand }).unwrap();
        let changes = vec![(Updates::setting_id(), Some(value))];
        let changed = on.network.change_settings(changes, Vec::new());
        timeout(LONG_ENOUGH, changed).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn control_plane_nodes_update_one_at_a_time_and_settings_can_be_changed_meanwhile() {
        let all = All::new();
        let atlas = first("atlas", &all).await;
        let orion = joined(&atlas, "orion", Role::ControlPlane, &all).await;
        let willow = joined(&atlas, "willow", Role::ControlPlane, &all).await;

        for count in 1..=3 {
            let begun = begun(&all, count).await;
            assert_eq!(begun.len(), count);
            for node in [&atlas, &orion, &willow] {
                let unknown = SecretKey::generate().machine();
                update_by_hand(node, &[unknown]).await;
            }

            assert_eq!(all.begun.borrow().len(), count);
            all.may_end.add_permits(1);
        }

        for node in [&atlas, &orion, &willow] {
            node.has_newest().await;
        }
        let mut updated = all.begun.borrow().clone();
        updated.sort_unstable();
        assert_eq!(updated, ["atlas", "orion", "willow"]);
    }

    #[tokio::test]
    async fn a_single_control_plane_node_updates() {
        let all = All::new();
        all.may_end.add_permits(1);

        first("atlas", &all).await.has_newest().await;
    }

    #[tokio::test]
    async fn a_machine_in_no_network_updates_by_itself() {
        let all = All::new();
        all.may_end.add_permits(1);
        let (network, folder) = open().await;

        started(network, folder, "atlas", &all).has_newest().await;
    }

    #[tokio::test]
    async fn a_version_that_failed_goes_nowhere_else_until_a_person_tries_it_again() {
        let all = All::new();
        all.outcome.send_replace(Outcome::Fails);
        let atlas = first("atlas", &all).await;
        update_by_hand(&atlas, &[atlas.machine()]).await;
        let orion = joined(&atlas, "orion", Role::Worker, &all).await;
        assert_eq!(begun(&all, 1).await, ["orion"]);
        update_by_hand(&atlas, &[]).await;
        all.may_end.add_permits(1);
        let failed = UpdateState::Failed {
            version: NEWEST.to_owned(),
            reason: "1.1.0 did not start".to_owned(),
        };
        let has_failed = orion.installer.wait_for("1.0.0", &failed);
        timeout(LONG_ENOUGH, has_failed).await.unwrap();

        all.outcome.send_replace(Outcome::Works);
        let machine = orion.machine();
        let again = atlas.network.update_machine(&machine);
        timeout(LONG_ENOUGH, again).await.unwrap().unwrap();

        assert_eq!(begun(&all, 2).await, ["orion", "orion"]);
        all.may_end.add_permits(2);
        atlas.has_newest().await;
        orion.has_newest().await;
    }

    #[tokio::test]
    async fn a_new_leader_goes_on_with_the_queue() {
        let all = All::new();
        all.may_end.add_permits(3);
        let atlas = first("atlas", &all).await;
        update_by_hand(&atlas, &[atlas.machine()]).await;
        let orion = joined(&atlas, "orion", Role::ControlPlane, &all).await;
        let willow = joined(&atlas, "willow", Role::ControlPlane, &all).await;
        orion.has_newest().await;
        willow.has_newest().await;
        let (birch, folder) = open().await;
        atlas_and_another(&atlas.network, &birch, "birch", Role::Worker).await;
        let leader = async {
            loop {
                let nodes = [&atlas, &orion, &willow].into_iter();
                let mut leading = nodes.filter(|it| it.network.place().unwrap().leads());
                if let Some(leader) = leading.next() {
                    return leader;
                }

                tokio::task::yield_now().await;
            }
        };
        let leader = timeout(LONG_ENOUGH, leader).await.unwrap();
        leader.stop();

        let birch = started(birch, folder, "birch", &all);
        birch.has_newest().await;
    }

    #[tokio::test]
    async fn a_worker_whose_only_control_plane_node_is_away_updates_after_a_day() {
        let all = All::new();
        all.may_end.add_permits(1);
        let atlas = first("atlas", &all).await;
        atlas.has_newest().await;
        let (orion, folder) = open().await;
        atlas_and_another(&atlas.network, &orion, "orion", Role::Worker).await;
        atlas.stop();
        let place = orion.place().unwrap();
        place
            .updates
            .was_asked(WITHOUT_LEADER_AFTER - LOOK_AGAIN_AFTER);
        assert!(!place.may_update_alone());

        place.updates.was_asked(WITHOUT_LEADER_AFTER);
        all.may_end.add_permits(1);

        started(orion, folder, "orion", &all).has_newest().await;
    }

    #[tokio::test]
    async fn a_worker_updated_by_hand_stays_on_its_version_without_a_leader() {
        let all = All::new();
        let atlas = first("atlas", &all).await;
        let (orion, _folder) = open().await;
        atlas_and_another(&atlas.network, &orion, "orion", Role::Worker).await;
        let place = orion.place().unwrap();
        let me = place.mesh.machine().clone();
        update_by_hand(&atlas, &[me]).await;
        let mut settings = orion.follow_settings();
        let is_known = async {
            while place.updated_by_hand().is_none_or(|it| it.is_empty()) {
                settings.changed().await.unwrap();
            }
        };
        timeout(LONG_ENOUGH, is_known).await.unwrap();

        place.updates.was_asked(WITHOUT_LEADER_AFTER * 2);

        assert!(!place.may_update_alone());
    }

    #[tokio::test]
    async fn a_voter_without_a_leader_that_asks_updates_only_if_the_network_loses_no_vote() {
        let (atlas, _of_atlas) = open().await;
        atlas.create("atlas".to_owned()).await.unwrap();
        let (orion, _of_orion) = open().await;
        atlas_and_another(&atlas, &orion, "orion", Role::ControlPlane).await;
        let (willow, _of_willow) = open().await;
        atlas_and_another(&atlas, &willow, "willow", Role::ControlPlane).await;
        let place = orion.place().unwrap();
        let nodes = [&atlas, &orion, &willow].map(|it| it.machine().unwrap());
        let mut links = place.mesh.links();
        let all_vote = async {
            let ledger = place.ledger.as_ref().unwrap();
            let mut due = interval(CHOOSE_EVERY);
            while ledger.voters() != BTreeSet::from(nodes.clone()) {
                due.tick().await;
            }

            links.wait_for(|links| links.len() == 2).await.unwrap();
        };
        timeout(LONG_ENOUGH, all_vote).await.unwrap();
        let may_update = || {
            place.updates.was_asked(WITHOUT_LEADER_AFTER * 2);
            place.may_update_alone()
        };
        assert!(may_update());

        willow.0.running.send_replace(None);
        let away = links.wait_for(|links| links.len() == 1);
        timeout(LONG_ENOUGH, away).await.unwrap().unwrap();
        assert!(!may_update());

        atlas.0.running.send_replace(None);
        let away = links.wait_for(|links| links.is_empty());
        timeout(LONG_ENOUGH, away).await.unwrap().unwrap();
        assert!(may_update());
    }

    #[tokio::test]
    async fn a_machine_that_tells_nothing_about_updates_is_left_alone() {
        let all = All::new();
        all.may_end.add_permits(1);
        let atlas = first("atlas", &all).await;
        let (older, _folder) = open().await;
        atlas_and_another(&atlas.network, &older, "orion", Role::ControlPlane).await;

        atlas.has_newest().await;
        let orion = older.machine().unwrap();
        let refused = async {
            loop {
                let answer = atlas.network.update_machine(&orion).await;
                match answer {
                    Err(error) if error.reason == ErrorReason::NotAllowed => return error,
                    Err(_) => tokio::task::yield_now().await,
                    Ok(()) => panic!("a machine without updates agreed to one"),
                }
            }
        };

        let refused = timeout(LONG_ENOUGH, refused).await.unwrap();
        assert!(refused.message.contains("cannot update itself"));
    }

    #[tokio::test]
    async fn a_machine_that_may_not_change_settings_cannot_order_an_update() {
        let all = All::new();
        let atlas = first("atlas", &all).await;
        update_by_hand(&atlas, &[atlas.machine()]).await;
        let orion = joined(&atlas, "orion", Role::Viewer, &all).await;

        let refused = orion.network.update_machine(&atlas.machine()).await;

        assert_eq!(refused.unwrap_err().reason, ErrorReason::NotAllowed);
    }

    #[tokio::test]
    async fn an_arbiter_reports_through_the_leader_and_updates_when_a_person_orders_it() {
        let all = All::new();
        let atlas = first("atlas", &all).await;
        let place = atlas.network.place().unwrap();
        let secret = SecretKey::generate();
        let cedar = secret.machine();
        update_by_hand(&atlas, &[atlas.machine(), cedar.clone()]).await;
        let mesh = atlas.network.reach(secret).await.unwrap();
        mesh.set_network(runtime_mesh::Network {
            machines: BTreeSet::from([atlas.machine()]),
            called: BTreeSet::new(),
            relays: Vec::new(),
            public_relays: Vec::new(),
        });
        let let_in = place.let_in(cedar.clone(), "cedar".to_owned(), Role::Arbiter);
        let_in.await.unwrap();
        let (told, mut orders) = watch::channel(None);
        let answering = tokio::spawn(async move {
            loop {
                let Incoming {
                    name, mut stream, ..
                } = mesh.accept().await;
                if name != UPDATES_FOR_ARBITER {
                    continue;
                }

                let order = stream.question().await.unwrap();
                let order: ArbiterOrder = serde_json::from_slice(&order).unwrap();
                let state = match order {
                    ArbiterOrder::Report => UpdateState::Idle,
                    ArbiterOrder::Update { to } => {
                        told.send_replace(Some(to.clone()));
                        UpdateState::Updating { to }
                    }
                };
                let report = ArbiterReport {
                    version: "1.0.0".to_owned(),
                    updates: UpdateStatus {
                        installed: Installed::Download,
                        newer: Some(NEWEST.to_owned()),
                        state,
                    },
                };
                let report = serde_json::to_vec(&report).unwrap();
                let _ = stream.answer(&report).await;
            }
        });

        let mut news = atlas.network.routing().follow();
        let told = async {
            loop {
                let mut machines = atlas.network.machines().into_iter();
                let summary = machines.find(|it| it.machine == cedar);
                if let Some(updates) = summary.and_then(|it| it.updates) {
                    return updates;
                }

                news.changed().await.unwrap();
            }
        };
        let told = timeout(LONG_ENOUGH, told).await.unwrap();
        assert_eq!(told.state, UpdateState::Idle);
        let ordered = atlas.network.update_machine(&cedar);
        timeout(LONG_ENOUGH, ordered).await.unwrap().unwrap();

        let order = timeout(LONG_ENOUGH, orders.wait_for(Option::is_some));
        assert_eq!(*order.await.unwrap().unwrap(), Some(NEWEST.to_owned()));
        answering.abort();
    }

    fn seen(role: Role, state: UpdateState) -> Seen {
        Seen {
            machine: SecretKey::generate().machine(),
            role,
            is_leader: false,
            is_online: true,
            is_updating: matches!(state, UpdateState::Updating { .. }),
            told: Some(Told {
                failed: failed_version(&state),
                status: UpdateStatus {
                    installed: Installed::Download,
                    newer: Some(NEWEST.to_owned()),
                    state,
                },
            }),
        }
    }

    fn next(seen: &[Seen], can_restart: impl Fn(&MachineId) -> bool) -> Option<MachineId> {
        let mut queue = Queue::default();
        queue.remember_failures(seen);
        let next = queue.next(seen, Some(&BTreeSet::new()), can_restart);
        next.map(|next| next.machine)
    }

    #[test]
    fn the_leader_is_the_last_control_plane_node_and_workers_come_after_the_arbiter() {
        let worker = seen(Role::Worker, UpdateState::Idle);
        let arbiter = seen(Role::Arbiter, UpdateState::Idle);
        let node = seen(Role::ControlPlane, UpdateState::Idle);
        let leader = Seen {
            is_leader: true,
            ..seen(Role::ControlPlane, UpdateState::Idle)
        };
        let expected = [&node, &leader, &arbiter, &worker].map(|it| it.machine.clone());
        let mut all = vec![worker, arbiter, leader, node];

        for machine in expected {
            assert_eq!(next(&all, |_| true), Some(machine.clone()));
            all.retain(|it| it.machine != machine);
        }
    }

    #[test]
    fn nothing_starts_while_the_vote_would_be_lost_or_another_machine_updates() {
        let node = seen(Role::ControlPlane, UpdateState::Idle);
        let to = NEWEST.to_owned();
        let ordered = seen(Role::ControlPlane, UpdateState::Waiting { to: to.clone() });
        let worker = seen(Role::Worker, UpdateState::Idle);
        let mut all = vec![node, ordered, worker];
        assert_eq!(next(&all, |_| false), None);

        all.push(seen(Role::Worker, UpdateState::Updating { to }));
        assert_eq!(next(&all, |_| true), None);
    }

    #[test]
    fn a_control_plane_node_that_cannot_be_next_holds_back_nobody() {
        let mut from_nix = seen(Role::ControlPlane, UpdateState::Idle);
        from_nix.is_leader = true;
        from_nix.told.as_mut().unwrap().status.installed = Installed::Nix;
        let stays_up = seen(Role::ControlPlane, UpdateState::Idle);
        let worker = seen(Role::Worker, UpdateState::Idle);
        let (stays, expected) = (stays_up.machine.clone(), worker.machine.clone());

        let next = next(&[from_nix, stays_up, worker], |machine| *machine != stays);

        assert_eq!(next, Some(expected));
    }

    #[test]
    fn an_order_goes_first_and_overtakes_one_that_has_to_wait() {
        let node = seen(Role::ControlPlane, UpdateState::Idle);
        let waiting = || UpdateState::Waiting {
            to: NEWEST.to_owned(),
        };
        let stays_up = seen(Role::ControlPlane, waiting());
        let worker = seen(Role::Worker, waiting());
        let (stays, expected) = (stays_up.machine.clone(), worker.machine.clone());

        let next = next(&[node, stays_up, worker], |machine| *machine != stays);

        assert_eq!(next, Some(expected));
    }

    #[test]
    fn a_machine_that_could_not_fetch_a_version_holds_back_no_other() {
        let not_downloaded = UpdateState::NotDownloaded {
            version: NEWEST.to_owned(),
            again_at: now(),
        };
        let node = seen(Role::ControlPlane, not_downloaded);
        let worker = seen(Role::Worker, UpdateState::Idle);
        let expected = worker.machine.clone();

        assert_eq!(next(&[node, worker], |_| true), Some(expected));
    }

    #[test]
    fn a_failure_counts_for_all_also_once_its_machine_is_offline() {
        let version = NEWEST.to_owned();
        let failed = UpdateState::Failed {
            version,
            reason: String::new(),
        };
        let mut all = vec![
            seen(Role::Worker, failed),
            seen(Role::Worker, UpdateState::Idle),
        ];
        let nobody = BTreeSet::new();
        let mut queue = Queue::default();
        queue.remember_failures(&all);
        all[0].told = None;
        queue.remember_failures(&all);
        assert_eq!(queue.next(&all, Some(&nobody), |_| true), None);

        all.remove(0);
        queue.remember_failures(&all);
        assert!(queue.next(&all, Some(&nobody), |_| true).is_some());
    }

    #[test]
    fn a_machine_updated_by_hand_or_through_nix_is_never_next() {
        let all = [seen(Role::Worker, UpdateState::Idle)];
        let by_hand = BTreeSet::from([all[0].machine.clone()]);
        let queue = Queue::default();
        assert_eq!(queue.next(&all, Some(&by_hand), |_| true), None);
        assert_eq!(queue.next(&all, None, |_| true), None);

        let [mut from_nix] = all;
        let told = from_nix.told.as_mut().unwrap();
        told.status.installed = Installed::Nix;
        assert_eq!(next(&[from_nix], |_| true), None);
    }
}

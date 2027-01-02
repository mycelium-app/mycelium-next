//! Agreement on rows nobody here can read. Control plane nodes and the arbiter
//! run the same code.

mod message;
mod store;
mod types;
mod writer;

use std::{
    collections::BTreeSet,
    io,
    path::Path,
    pin::pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use futures_util::{StreamExt, stream};
use openraft::{
    Config, Raft, RaftMetrics, ServerState, SnapshotPolicy,
    async_runtime::{Instant as _, WatchReceiver},
    error::{ClientWriteError, Fatal},
    raft::{StreamAppendError, WriteOption},
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{mpsc, watch},
    task::AbortHandle,
    time::{Instant, sleep, timeout, timeout_at},
};

use message::AppendAnswer;
pub use message::Outgoing;
pub(crate) use message::{Post, Proposed, Question, SAVED_WITHIN};
pub(crate) use store::{Applied, Store, rows_of};
pub use types::Seat;
pub(crate) use types::{Change, LeaderId, LogId, Row, RowId, Sealed, Types, Write};
use writer::Writes;

use runtime_protocol::id::MachineId;

/// Names the stream that carries one question and its answer.
pub const STREAM: &str = "ledger";

/// A shorter wait for the disk is normal on a busy machine.
pub(crate) const DISK_IS_SLOW_AFTER: Duration = Duration::from_secs(3);
/// Several heartbeats.
const ANSWERS_WITHIN: Duration = Duration::from_secs(2);
const HAND_OVER_RETRY: Duration = Duration::from_secs(4);
const TIDY_EVERY: Duration = Duration::from_secs(60);
const LOOK_FOR_LEADER_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum VoterError {
    #[error("the ledger's storage failed: {0}")]
    Storage(#[from] io::Error),
    #[error("the ledger has stopped: {0}")]
    Stopped(String),
    #[error("another machine sent something that is not a question for a voter: {0}")]
    Unreadable(#[from] serde_json::Error),
}

/// One machine's vote, and its copy of the rows.
pub struct Voter {
    pub(crate) raft: Raft<Types, Store>,
    pub(crate) store: Store,
    pub(crate) post: Post,
    seat: Seat,
    contact: Arc<Mutex<Contact>>,
    tasks: Vec<AbortHandle>,
}

struct Contact {
    leader_heard: Option<Instant>,
    /// When most votes last answered this voter as their leader.
    majority_heard: Option<Instant>,
    /// Also counts what this voter could not answer yet.
    leader_asked: Option<Instant>,
    /// Machines to reach besides the members, until this voter knows its
    /// leader as a member: the one that let it in, or the newest list that
    /// others have.
    named: Members,
}

/// Machines, and the log entry that made them the members.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Members {
    at: Option<LogId>,
    machines: BTreeSet<MachineId>,
}

pub(crate) fn stopped(error: impl std::fmt::Display) -> VoterError {
    VoterError::Stopped(error.to_string())
}

fn config(seat: Seat) -> Config {
    Config {
        cluster_name: "runtime_ledger".to_owned(),
        heartbeat_interval: 500,
        election_timeout_min: 2_000,
        election_timeout_max: 3_000,
        enable_elect: seat == Seat::ControlPlane,
        enable_pre_vote: Some(true),
        snapshot_policy: SnapshotPolicy::LogsSinceLast(100),
        max_in_snapshot_log_to_keep: 0,
        purge_batch_size: 1,
        max_payload_entries: 8,
        ..Config::default()
    }
}

impl Voter {
    /// Opens the copy at `path`, or starts an empty one that waits to be added
    /// to a network. Fails while another voter has the same path open. The
    /// caller delivers what arrives at the receiver.
    pub async fn open(
        me: MachineId,
        seat: Seat,
        path: &Path,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Outgoing>), VoterError> {
        let store = Store::open(path)?;
        let (post, outgoing) = mpsc::unbounded_channel();
        let post = Post(post);
        let config = Arc::new(config(seat).validate().map_err(stopped)?);
        let raft = Raft::new(
            me.clone(),
            config,
            post.clone(),
            store.clone(),
            store.clone(),
        )
        .await
        .map_err(stopped)?;
        let has_read_its_copy = raft.is_initialized().await;
        has_read_its_copy.map_err(stopped)?;

        let contact = Arc::new(Mutex::new(Contact {
            leader_heard: None,
            majority_heard: None,
            leader_asked: None,
            named: Members::default(),
        }));
        let looking = look_for_leader(me, raft.clone(), post.clone(), contact.clone());
        let mut tasks = vec![
            tokio::spawn(tidy(raft.clone(), store.clone())).abort_handle(),
            tokio::spawn(looking).abort_handle(),
            tokio::spawn(follow_majority(raft.clone(), contact.clone())).abort_handle(),
            tokio::spawn(follow_writes(raft.clone(), store.writes())).abort_handle(),
        ];
        if seat == Seat::Arbiter {
            tasks.push(tokio::spawn(hand_over_when_possible(raft.clone())).abort_handle());
        }

        let voter = Self {
            raft,
            store,
            post,
            seat,
            contact,
            tasks,
        };
        Ok((voter, outgoing))
    }

    /// The machine that let this one in. Without it, a copy that is still
    /// empty waits for the leader to connect. Changes nothing later.
    pub fn joined_through(&self, machine: MachineId) {
        if self.is_empty() {
            lock(&self.contact).named.machines.insert(machine);
        }
    }

    /// The machines that vote, or are about to. They have to reach each other,
    /// also one that was just removed, until it leaves this list. Until this
    /// voter knows its leader as a member, it also has the machines of the
    /// newest list that others have. Empty until this machine is added to a network or
    /// knows who let it in.
    pub fn members(&self) -> BTreeSet<MachineId> {
        let mut members = self.own_members();
        members.extend(self.named());
        members
    }

    pub(crate) fn own_members(&self) -> BTreeSet<MachineId> {
        membership_of(&self.raft).machines
    }

    pub(crate) fn named(&self) -> BTreeSet<MachineId> {
        lock(&self.contact).named.machines.clone()
    }

    /// Whether this voter leads, or a leader was heard in the last seconds. One
    /// that was removed is never told, and only loses touch.
    pub fn is_in_touch(&self) -> bool {
        is_in_touch(&self.raft, &self.contact)
    }

    /// When this voter last knew that most votes can be reached: as the leader,
    /// because they answered, and otherwise because it heard its leader. While
    /// it waits for its disk it cannot answer a new leader, so a question counts.
    pub(crate) fn last_in_touch(&self) -> Option<Instant> {
        let is_writing = self.store.writes().borrow().waiting_since.is_some();
        let asked = lock(&self.contact).leader_asked.filter(|_| is_writing);
        self.last_agreed().max(asked)
    }

    fn last_agreed(&self) -> Option<Instant> {
        let now = majority_heard(&self.raft.metrics().borrow_watched());
        let contact = lock(&self.contact);
        now.max(contact.majority_heard).max(contact.leader_heard)
    }

    /// Nobody has added this machine to a network yet.
    pub(crate) fn is_empty(&self) -> bool {
        self.own_members().is_empty()
    }

    /// The machines whose votes count now.
    pub fn voters(&self) -> BTreeSet<MachineId> {
        let metrics = self.raft.metrics();
        let metrics = metrics.borrow_watched();
        metrics.membership_config.voter_ids().collect()
    }

    /// Whether the network goes on while `machine` restarts: the others of
    /// `online` are still a majority of the votes. One or two voters can never
    /// give that, so there it is enough that all of them are online, unless the
    /// voters are changing right now.
    pub fn can_restart(&self, machine: &MachineId, online: &BTreeSet<MachineId>) -> bool {
        let metrics = self.raft.metrics();
        let metrics = metrics.borrow_watched();
        let majorities = metrics.membership_config.membership().get_joint_config();
        votes_stay(majorities, machine, online)
    }

    pub fn leader(&self) -> Option<MachineId> {
        self.raft.metrics().borrow_watched().current_leader.clone()
    }

    /// The leader, unless it is the arbiter.
    pub(crate) fn leading_node(&self) -> Option<MachineId> {
        self.leader()
            .filter(|leader| self.seat_of(leader) == Some(Seat::ControlPlane))
    }

    pub(crate) fn seat_of(&self, id: &MachineId) -> Option<Seat> {
        let metrics = self.raft.metrics();
        let metrics = metrics.borrow_watched();
        metrics.membership_config.membership().get_node(id).copied()
    }

    /// Answers a question from another control plane node or the arbiter. The
    /// caller has checked that it comes from one of [`Self::members`].
    pub async fn answer(&self, question: &[u8]) -> Result<Vec<u8>, VoterError> {
        self.answer_question(serde_json::from_slice(question)?)
            .await
    }

    pub(crate) async fn answer_question(&self, question: Question) -> Result<Vec<u8>, VoterError> {
        match question {
            Question::Append(request) => {
                lock(&self.contact).leader_asked = Some(Instant::now());
                let mut answers = pin!(self.raft.stream_append(stream::iter([request])));
                let answer = answers.next().await.ok_or_else(|| stopped("no answer"))?;
                let answer: AppendAnswer =
                    answer.map_err(stopped)?.map_err(StreamAppendError::from);
                if answer.is_ok() {
                    lock(&self.contact).leader_heard = Some(Instant::now());
                }

                encode(&answer)
            }
            Question::Vote(request) => {
                let candidate = request.last_log_id;
                let answer = self.raft.vote(request).await.map_err(stopped)?;
                self.lead_if_ahead(answer.vote_granted, candidate, answer.last_log_id)
                    .await?;
                encode(&answer)
            }
            Question::PreVote(request) => {
                let candidate = request.last_log_id;
                let answer = self.raft.pre_vote(request).await.map_err(stopped)?;
                self.lead_if_ahead(answer.vote_granted, candidate, answer.last_log_id)
                    .await?;
                encode(&answer)
            }
            Question::Snapshot { vote, meta, rows } => {
                let snapshot = openraft::Snapshot {
                    meta,
                    snapshot: rows,
                };
                let answer = self
                    .raft
                    .install_full_snapshot(vote, snapshot)
                    .await
                    .map_err(stopped)?;
                encode(&answer)
            }
            Question::HandOver(request) => {
                let answer = self
                    .raft
                    .handle_transfer_leader(request)
                    .await
                    .map_err(stopped)?;
                encode(&answer)
            }
            Question::Members => encode(&membership_of(&self.raft)),
            Question::Propose { seen, change } => encode(&self.propose(None, seen, change).await?),
            Question::Renew { .. } => encode(&None::<crate::renewal::Renewal>),
        }
    }

    /// Makes a change if this voter leads and nothing changed since `seen`. An
    /// empty change only checks that.
    pub(crate) async fn propose(
        &self,
        leader: Option<LeaderId>,
        seen: LogId,
        change: Change,
    ) -> Result<Proposed, VoterError> {
        if self.seat == Seat::Arbiter {
            return Ok(Proposed::NotLeading);
        }

        if change.writes.is_empty() {
            return Ok(self.is_newest(seen).await);
        }

        let mut option = WriteOption::expect_last_log_id(seen);
        if let Some(leader) = leader {
            option = option.with_leader(leader);
        }

        let mut results = self
            .raft
            .client_write_many([change], option)
            .await
            .map_err(|fatal| self.why_stopped(fatal))?;
        let result = results
            .next()
            .await
            .ok_or_else(|| stopped("no result"))?
            .map_err(|fatal: Fatal<Types>| self.why_stopped(fatal))?;
        match result {
            Ok(written) => Ok(Proposed::Done(written.log_id)),
            Err(ClientWriteError::PreconditionFailed(_)) => Ok(Proposed::Outdated),
            Err(ClientWriteError::ForwardToLeader(_) | ClientWriteError::LogEntryDiscarded(_)) => {
                Ok(Proposed::NotLeading)
            }
            Err(error) => Err(stopped(error)),
        }
    }

    fn why_stopped(&self, fatal: impl std::fmt::Display) -> VoterError {
        let failure = self.store.writes().borrow().failure.clone();
        failure.map_or_else(
            || stopped(fatal),
            |first| VoterError::Storage(io::Error::other(first.to_string())),
        )
    }

    async fn is_newest(&self, seen: LogId) -> Proposed {
        if !self.still_leads().await {
            return Proposed::NotLeading;
        }

        if self.raft.metrics().borrow_watched().last_log_index == Some(seen.index) {
            Proposed::Done(seen)
        } else {
            Proposed::Outdated
        }
    }

    /// Asks the other voters. If true, this voter still led after the call
    /// began, and has applied everything agreed before it.
    pub(crate) async fn still_leads(&self) -> bool {
        self.raft
            .ensure_linearizable(openraft::ReadPolicy::ReadIndex)
            .await
            .is_ok()
    }

    /// Returns once the file can be opened again, which takes up to five
    /// seconds while another voter does not answer. Fails if the voter had
    /// already stopped by itself.
    pub async fn close(self) -> Result<(), VoterError> {
        close(self, |voter| voter).await
    }

    async fn lead_if_ahead(
        &self,
        granted: bool,
        candidate: Option<LogId>,
        mine: Option<LogId>,
    ) -> Result<(), VoterError> {
        if self.seat == Seat::Arbiter && !granted && candidate < mine {
            self.raft.trigger().elect(true).await.map_err(stopped)?;
        }

        Ok(())
    }
}

impl Drop for Voter {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Closes the voter that `owner` holds, as [`Voter::close`] does.
pub(crate) async fn close<Owner>(
    owner: Owner,
    voter: impl Fn(&Owner) -> &Voter,
) -> Result<(), VoterError> {
    let voter = voter(&owner);
    let mut file_in_use = voter.store.applied();
    let writes = voter.store.writes();
    let running = voter.raft.metrics().borrow_watched().running_state.clone();
    let ended = voter.raft.try_shutdown().await;
    drop(owner);
    while file_in_use.changed().await.is_ok() {}

    let failure = writes.borrow().failure.clone();
    if let Some(first) = failure {
        return Err(VoterError::Storage(io::Error::other(first.to_string())));
    }

    running.map_err(stopped)?;
    ended.map_err(stopped)
}

/// While the voters change there are two sets, and each needs its majority.
fn votes_stay(
    majorities: &[BTreeSet<MachineId>],
    without: &MachineId,
    online: &BTreeSet<MachineId>,
) -> bool {
    let is_changing = majorities.len() > 1;
    majorities.iter().all(|voters| {
        let others = voters
            .iter()
            .filter(|id| *id != without && online.contains(*id));
        let is_majority = others.count() * 2 > voters.len();
        is_majority || (!is_changing && voters.len() <= 2 && voters.is_subset(online))
    })
}

pub(crate) fn encode(answer: &impl Serialize) -> Result<Vec<u8>, VoterError> {
    Ok(serde_json::to_vec(answer)?)
}

fn lock(contact: &Mutex<Contact>) -> MutexGuard<'_, Contact> {
    contact.lock().unwrap_or_else(PoisonError::into_inner)
}

fn membership_of(raft: &Raft<Types, Store>) -> Members {
    let metrics = raft.metrics();
    let metrics = metrics.borrow_watched();
    let membership = &metrics.membership_config;
    Members {
        at: *membership.log_id(),
        machines: membership.nodes().map(|(id, _)| id.clone()).collect(),
    }
}

/// `None` unless this voter leads.
fn majority_heard(now: &RaftMetrics<Types>) -> Option<Instant> {
    if now.state != ServerState::Leader {
        return None;
    }

    let is_only_voter = now.membership_config.voter_ids().eq([now.id.clone()]);
    if is_only_voter {
        return Some(Instant::now());
    }

    let acked = now.last_quorum_acked.as_ref()?;
    Instant::now().checked_sub(acked.elapsed())
}

/// Openraft forgets when a majority answered as soon as the voter stops leading.
async fn follow_majority(raft: Raft<Types, Store>, contact: Arc<Mutex<Contact>>) {
    let mut metrics = raft.metrics();
    loop {
        let heard = majority_heard(&metrics.borrow_and_update());
        if heard.is_some() {
            lock(&contact).majority_heard = heard;
        }

        if metrics.changed().await.is_err() {
            return;
        }
    }
}

fn is_in_touch(raft: &Raft<Types, Store>, contact: &Mutex<Contact>) -> bool {
    let leads = raft.metrics().borrow_watched().state == ServerState::Leader;
    let heard = lock(contact).leader_heard;
    leads || heard.is_some_and(|heard| heard.elapsed() < LOOK_FOR_LEADER_EVERY)
}

/// The leader may be a machine this one has never heard of, which the others
/// know. Only the newest list counts, so a machine that was away cannot bring
/// back one that the newest list no longer has.
async fn look_for_leader(
    me: MachineId,
    raft: Raft<Types, Store>,
    post: Post,
    contact: Arc<Mutex<Contact>>,
) {
    loop {
        sleep(LOOK_FOR_LEADER_EVERY).await;
        let own = membership_of(&raft);
        let in_touch = is_in_touch(&raft, &contact);
        let leader = raft.metrics().borrow_watched().current_leader.clone();
        let knows_leader = in_touch && leader.is_some_and(|leader| own.machines.contains(&leader));
        let named = {
            let mut contact = lock(&contact);
            let is_outdated = contact.named.at.is_some() && contact.named.at <= own.at;
            if knows_leader || is_outdated {
                contact.named = Members::default();
            }

            contact.named.clone()
        };
        if in_touch {
            continue;
        }

        let asked: BTreeSet<_> = own.machines.union(&named.machines).cloned().collect();
        let mut newest = if named.at > own.at {
            named
        } else {
            own.clone()
        };
        for other in asked.iter().filter(|other| **other != me) {
            let answer = post.peer(other.clone()).ask(&Question::Members).await;
            let theirs: Members = answer.unwrap_or_default();
            if theirs.at > newest.at {
                newest = theirs;
            }
        }

        if newest.at > own.at {
            lock(&contact).named = newest;
        }
    }
}

/// Replaced and removed values stay in the log until it is folded into the
/// rows, and then in the write-ahead file until nobody reads it.
async fn tidy(raft: Raft<Types, Store>, store: Store) {
    loop {
        sleep(TIDY_EVERY).await;
        if store.empty_write_ahead_file().await.is_err() {
            continue;
        }

        let (applied, snapshot, purged) = {
            let metrics = raft.metrics();
            let metrics = metrics.borrow_watched();
            (metrics.last_applied, metrics.snapshot, metrics.purged)
        };
        if applied.is_none() {
            continue;
        }

        let tidied = match snapshot {
            Some(snapshot) if applied <= Some(snapshot) => {
                if purged >= Some(snapshot) {
                    continue;
                }

                raft.trigger().purge_log(snapshot.index).await
            }
            _ => raft.trigger().snapshot().await,
        };
        if tidied.is_err() {
            return;
        }
    }
}

/// Stops the voter once its file cannot be written any more. While the disk of
/// a leader is slow, another node leads if there is a majority without this one.
async fn follow_writes(raft: Raft<Types, Store>, mut writes: watch::Receiver<Writes>) {
    loop {
        let now = writes.borrow_and_update().clone();
        if now.failure.is_some() {
            let _ = raft.shutdown().await;
            return;
        }

        let changed = match now.waiting_since {
            Some(since) => timeout_at(since + DISK_IS_SLOW_AFTER, writes.changed()).await,
            None => Ok(writes.changed().await),
        };
        match changed {
            Ok(Ok(())) => continue,
            Ok(Err(_)) => return,
            Err(_) => {}
        }

        let successor = successor(&raft.metrics().borrow_watched(), true);
        if let Some(successor) = successor
            && raft.trigger().transfer_leader(successor).await.is_err()
        {
            return;
        }

        let _ = timeout(HAND_OVER_RETRY, writes.changed()).await;
    }
}

/// A node that can lead at once, if this voter leads.
fn successor(now: &RaftMetrics<Types>, needs_majority_without_leader: bool) -> Option<MachineId> {
    if now.state != ServerState::Leader {
        return None;
    }

    let caught_up = |id: &MachineId| {
        let matched = now.replication.as_ref().and_then(|all| all.get(id));
        let answered = now.heartbeat.as_ref().and_then(|all| all.get(id));
        let answered = answered.and_then(Option::as_ref);
        *id != now.id
            && answered.is_some_and(|answered| answered.elapsed() < ANSWERS_WITHIN)
            && matched
                .is_some_and(|matched| matched.as_ref().map(|log| log.index) == now.last_log_index)
    };
    let membership = now.membership_config.membership();
    let have_majority = membership.get_joint_config().iter().all(|voters| {
        let ready = voters.iter().filter(|id| caught_up(id));
        ready.count() * 2 > voters.len()
    });
    if needs_majority_without_leader && !have_majority {
        return None;
    }

    now.membership_config
        .voter_ids()
        .find(|id| membership.get_node(id) == Some(&Seat::ControlPlane) && caught_up(id))
}

async fn hand_over_when_possible(raft: Raft<Types, Store>) {
    let mut metrics = raft.metrics();
    loop {
        let successor = successor(&metrics.borrow_and_update(), false);
        if let Some(successor) = successor {
            if raft.trigger().transfer_leader(successor).await.is_err() {
                return;
            }

            sleep(HAND_OVER_RETRY).await;
        } else if metrics.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn while_the_voters_change_both_sets_keep_their_majority() {
        let [atlas, orion, willow] = ["atlas", "orion", "willow"].map(MachineId::new);
        let two = BTreeSet::from([atlas.clone(), orion.clone()]);
        let three = BTreeSet::from([atlas.clone(), orion, willow]);

        assert!(votes_stay(std::slice::from_ref(&two), &atlas, &three));
        assert!(votes_stay(std::slice::from_ref(&three), &atlas, &three));
        assert!(!votes_stay(&[two, three.clone()], &atlas, &three));
    }
}

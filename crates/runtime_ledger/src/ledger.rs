use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io,
    path::Path,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use openraft::{ChangeMembers, ServerState, async_runtime::WatchReceiver, vote::RaftLeaderId};
use runtime_protocol::{
    app::{self, Address, Record, Scope},
    id::{AppId, ChatId, MachineId, Term},
    raw::RawJson,
    settings::{PlaceChoice, Role, SettingId},
};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, watch},
    task::AbortHandle,
    time::{Instant, sleep, sleep_until, timeout},
};

use crate::{
    change::{self, NewOwner, Refusal},
    contents::{Contents, Reader},
    facts::{Edit, Fact, FactError, Facts, NewChat, WhenCutOff},
    key::LedgerKey,
    records::{self, Limit, News, Page, WriteId, Writer},
    renewal::{OwnedChat, Renewal, RenewalRequest, STOP_AFTER},
    voter::{
        self, Change, LeaderId, LogId, Outgoing, Proposed, Question, SAVED_WITHIN, Seat, Voter,
        VoterError, encode, rows_of,
    },
};

const ANSWER_WITHIN: Duration = Duration::from_secs(10);
const RETRY_AFTER: Duration = Duration::from_millis(250);
const CHECK_VOTERS_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, thiserror::Error)]
pub enum LedgerError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The check that the caller passed said no.
    #[error("{0}")]
    NotAllowed(Box<dyn Error + Send + Sync>),
    /// No quorum was reached in time. The change may still be made later, and
    /// it is safe to ask for it again.
    #[error("not enough control plane nodes answered. Try again")]
    Unavailable,
    /// The control plane nodes are in touch, but the change did not reach their
    /// disks in time. As with [`LedgerError::Unavailable`], it may still be made.
    #[error("the disk of a control plane node is slow. The change may still be made")]
    SlowDisk,
    /// This node hears of changes, but others came faster than it could catch up.
    #[error("this control plane node is still catching up with the others. Try again in a moment")]
    Behind,
    #[error("another control plane node leads")]
    NotLeading,
    #[error("the ledger at this path already belongs to a network")]
    AlreadyStarted,
    #[error("there is no ledger to start from at this path")]
    NothingToStartFrom,
    #[error("a newer version wrote part of this ledger. Update this machine first")]
    WrittenByNewerVersion,
    #[error(transparent)]
    Voter(#[from] VoterError),
    #[error(transparent)]
    Fact(#[from] FactError),
}

/// This control plane node's copy of the ledger, and its part in agreeing on
/// changes. Any control plane node can make a change. Each one is safe to
/// repeat.
pub struct Ledger {
    inner: Arc<Inner>,
    upkeep: AbortHandle,
}

struct Inner {
    me: MachineId,
    key: LedgerKey,
    voter: Voter,
    reader: Mutex<Option<Reader>>,
    leadership: AsyncMutex<Option<Leadership>>,
    /// Held while an app writes, so that the writes of this node only compete
    /// with those of others.
    writing: AsyncMutex<()>,
}

/// What this node has promised since it began to lead. Holding the lock keeps
/// renewals and takeovers from crossing.
struct Leadership {
    id: LeaderId,
    since: Instant,
    renewed: BTreeMap<MachineId, Instant>,
}

impl Leadership {
    fn may_be_running(&self, owner: &MachineId) -> bool {
        let last_promise = self.renewed.get(owner).copied().unwrap_or(self.since);
        last_promise.elapsed() < STOP_AFTER
    }
}

type Delivery = mpsc::UnboundedReceiver<Outgoing>;

impl Ledger {
    /// Starts a network with this machine alone in it. `settings` holds at
    /// least this machine, as a control plane node.
    pub async fn create(
        me: MachineId,
        settings: BTreeMap<SettingId, RawJson>,
        key: LedgerKey,
        path: &Path,
    ) -> Result<(Self, Delivery), LedgerError> {
        let first = settings.into_iter();
        let first = first.map(|(id, value)| Fact::Setting(id, value)).collect();
        let (voter, delivery) = Voter::open(me.clone(), Seat::ControlPlane, path).await?;
        let voter = write_first(voter, &me, &key, first).await?;
        Self::with(me, key, voter, delivery).await
    }

    /// Opens this machine's copy, or an empty one that waits for a control
    /// plane node to add this machine.
    pub async fn open(
        me: MachineId,
        key: LedgerKey,
        path: &Path,
    ) -> Result<(Self, Delivery), LedgerError> {
        let (voter, delivery) = Voter::open(me.clone(), Seat::ControlPlane, path).await?;
        Self::with(me, key, voter, delivery).await
    }

    /// Starts a new network from the copy at `from`, with only this machine in
    /// it. For when a person has confirmed that the other voters are gone, or
    /// restores a backup. Every other machine has to join again, and this one
    /// discards its [`RightToRun`](crate::renewal::RightToRun). Chats of the
    /// other machines keep their old owner until [`Ledger::move_chat`].
    pub async fn start_over(
        me: MachineId,
        machine: RawJson,
        key: LedgerKey,
        from: &Path,
        path: &Path,
    ) -> Result<(Self, Delivery), LedgerError> {
        if !from.exists() {
            return Err(LedgerError::NothingToStartFrom);
        }

        let (applied, rows) = rows_of(from).map_err(VoterError::from)?;
        let Some(applied) = applied else {
            return Err(LedgerError::NothingToStartFrom);
        };
        let (contents, names) = Contents::open(applied.index, &rows, &key)?;
        if names.len() != rows.len() {
            return Err(LedgerError::WrittenByNewerVersion);
        }

        let mut facts = Facts::clone(&contents.facts);

        let removed: Vec<_> = facts
            .machines()
            .map(|(id, _)| id.clone())
            .filter(|id| *id != me)
            .collect();
        for id in &removed {
            facts.settings.remove(&SettingId::Machine(id.clone()));
        }

        facts.removed_machines.extend(removed.iter().cloned());
        facts.removed_machines.remove(&me);
        facts
            .settings
            .insert(SettingId::Machine(me.clone()), machine);
        for id in &removed {
            for edit in change::chats_without(&facts, id) {
                facts.apply(&edit);
            }
        }

        for holders in facts.deleted_chats.values_mut() {
            *holders = BTreeSet::from([me.clone()]);
        }

        for chat in facts.chats.values_mut().filter(|chat| chat.owner == me) {
            if chat.when_cut_off != WhenCutOff::KeepsRunning {
                chat.when_cut_off = WhenCutOff::Stops;
            }
        }

        let mut first = facts.everything();
        first.extend(contents.records.for_new_network(applied.index));
        let (voter, delivery) = Voter::open(me.clone(), Seat::ControlPlane, path).await?;
        let voter = write_first(voter, &me, &key, first).await?;
        Self::with(me, key, voter, delivery).await
    }

    async fn with(
        me: MachineId,
        key: LedgerKey,
        voter: Voter,
        delivery: Delivery,
    ) -> Result<(Self, Delivery), LedgerError> {
        let inner = Arc::new(Inner {
            me,
            key,
            voter,
            reader: Mutex::default(),
            leadership: AsyncMutex::default(),
            writing: AsyncMutex::default(),
        });
        let upkeep = tokio::spawn(keep_up(inner.clone())).abort_handle();
        let ledger = Self { inner, upkeep };
        if let Err(error) = ledger.facts() {
            let _ = ledger.close().await;
            return Err(error);
        }

        Ok((ledger, delivery))
    }

    /// What this node knows now. A node that is cut off keeps its last state.
    pub fn facts(&self) -> Result<Arc<Facts>, LedgerError> {
        Ok(self.contents()?.facts.clone())
    }

    /// What an app stores at this address.
    pub fn record(&self, app: &AppId, address: &Address) -> Result<Option<Record>, LedgerError> {
        Ok(self.contents()?.records.get(app, address).cloned())
    }

    /// An app's records in these scopes whose keys begin with `prefix`, ordered
    /// by address, only those behind `after`. The caller has checked who may
    /// read the scopes. There can be fewer than `limit` although there are
    /// more, if they are large.
    pub fn records(
        &self,
        app: &AppId,
        scopes: &BTreeSet<Scope>,
        prefix: &str,
        after: Option<&Address>,
        limit: usize,
    ) -> Result<Page, LedgerError> {
        let contents = self.contents()?;
        Ok(contents.records.page(app, scopes, prefix, after, limit))
    }

    /// What changed in an app's records after `since`, which is the
    /// [`News::at`] of an earlier answer of this node. Gives everything without
    /// it, and if this node does not remember that far back. Ask for everything
    /// when the scopes are no longer the same.
    pub fn records_since(
        &self,
        app: &AppId,
        scopes: &BTreeSet<Scope>,
        prefix: &str,
        since: Option<u64>,
    ) -> Result<News, LedgerError> {
        let contents = self.contents()?;
        let at = contents.facts.at;
        Ok(contents.records.since(at, app, scopes, prefix, since))
    }

    fn contents(&self) -> Result<Arc<Contents>, LedgerError> {
        let read = self.inner.read()?;
        Ok(read.map(|(_, contents)| contents).unwrap_or_default())
    }

    /// Writes what this node knows now to a new file that [`Ledger::start_over`] can
    /// start from, and returns the [`Facts::at`] of it. The copy is as unreadable
    /// without the key as the ledger is.
    pub fn copy_to(&self, path: &Path) -> Result<u64, LedgerError> {
        let copied = self.inner.voter.store.copy_to(path);
        let applied = copied.map_err(VoterError::from)?;
        Ok(applied.map_or(0, |applied| applied.index))
    }

    /// Wakes each time [`Ledger::facts`] may have changed. What apps write
    /// does not wake it, although it makes [`Facts::at`] go up.
    pub fn changes(&self) -> Changes {
        self.changes_of(None)
    }

    /// Returns once this copy has everything up to this [`Facts::at`], and [`Ledger::facts`]
    /// says so. A node that is cut off can wait for ever, so put a limit on it.
    pub async fn has_reached(&self, at: u64) {
        let mut applied = self.inner.voter.store.applied();
        let _ = applied
            .wait_for(|now| now.is_some_and(|now| now.index >= at))
            .await;
    }

    /// Wakes each time the records of this app may have changed.
    pub fn record_changes(&self, app: AppId) -> Changes {
        self.changes_of(Some(app))
    }

    fn changes_of(&self, app: Option<AppId>) -> Changes {
        let applied = self.inner.voter.store.applied();
        let seen = self.inner.newest_of(app.as_ref()).unwrap_or_default();
        Changes {
            applied,
            inner: Arc::downgrade(&self.inner),
            app,
            seen,
        }
    }

    #[cfg(test)]
    pub(crate) fn voter(&self) -> &Voter {
        &self.inner.voter
    }

    /// The machine that let this one in. Without it, a copy that is still
    /// empty waits for the leader to connect. Changes nothing later.
    pub fn joined_through(&self, machine: MachineId) {
        self.inner.voter.joined_through(machine);
    }

    /// The machines to exchange questions with. One that was removed stays
    /// until its vote has ended. Until this node knows its leader as a member,
    /// it also has the machines of the newest list that others have.
    pub fn members(&self) -> BTreeSet<MachineId> {
        let mut members = self.inner.voter.named();
        if let Ok(facts) = self.facts() {
            members.retain(|named| !facts.removed_machines.contains(named));
        }

        members.extend(self.inner.voter.own_members());
        members
    }

    /// The machines whose votes count now.
    pub fn voters(&self) -> BTreeSet<MachineId> {
        self.inner.voter.voters()
    }

    /// Whether the network goes on while `machine` restarts, if `online` are the
    /// machines that are there now, `machine` too. The leader knows best.
    pub fn can_restart(&self, machine: &MachineId, online: &BTreeSet<MachineId>) -> bool {
        self.inner.voter.can_restart(machine, online)
    }

    pub fn leader(&self) -> Option<MachineId> {
        self.inner.voter.leader()
    }

    /// Whether this node hears of changes: in the last ten seconds, the leader was heard,
    /// or this node led and most votes answered it. [`Ledger::leader`] can still name one
    /// that is gone.
    pub fn is_in_touch(&self) -> bool {
        let in_touch = self.inner.voter.last_in_touch();
        in_touch.is_some_and(|at| at.elapsed() < ANSWER_WITHIN)
    }

    /// Returns once this copy has everything that was agreed before the call.
    pub async fn catch_up(&self, within: Duration) -> Result<(), LedgerError> {
        let catching_up = timeout(within, self.change(|_| Ok(Vec::new()))).await;
        catching_up.unwrap_or_else(|_| {
            Err(if self.is_in_touch() {
                LedgerError::Behind
            } else {
                LedgerError::Unavailable
            })
        })
    }

    /// Answers another control plane node or the arbiter. `from` is the key
    /// the connection proved. A copy that is still empty answers anyone, so
    /// until then the caller only lets in the machine this one is joining.
    pub async fn answer(&self, from: &MachineId, question: &[u8]) -> Result<Vec<u8>, LedgerError> {
        let question = serde_json::from_slice(question).map_err(VoterError::from)?;
        let has_seat = self.inner.voter.seat_of(from) == Some(Seat::ControlPlane);
        let is_member = || self.inner.voter.is_empty() || self.members().contains(from);
        let may_ask = match &question {
            Question::Renew { .. } | Question::Propose { .. } => {
                let facts = self.facts()?;
                let has_or_had_seat = has_seat || facts.removed_machines.contains(from);
                let for_itself = question.is_renewal_of(from) && has_or_had_seat;
                for_itself
                    || match facts.machine(from) {
                        Some(asks) => asks.role == Role::ControlPlane,
                        None => facts.has_machine(from) && has_seat,
                    }
            }
            Question::Members => {
                let machine = self.facts()?.machine(from);
                let will_vote = machine.is_some_and(|machine| {
                    matches!(machine.role, Role::ControlPlane | Role::Arbiter)
                });
                will_vote || is_member()
            }
            _ => is_member(),
        };
        if !may_ask {
            return Err(Refusal::UnknownMachine.into());
        }

        let question = match question {
            Question::Propose { change, .. } if change.is_too_large() => {
                return Ok(encode(&Proposed::OutOfTouch)?);
            }
            Question::Propose { seen, change } => {
                let voter = &self.inner.voter;
                let proposing = async { Ok(voter.propose(None, seen, change).await?) };
                let proposed = self.inner.in_time(proposing).await;
                let has_lost_touch = || {
                    let in_touch = voter.last_in_touch();
                    in_touch.is_some_and(|at| at.elapsed() >= ANSWER_WITHIN)
                };
                let proposed = match proposed {
                    Err(LedgerError::Unavailable) => Proposed::OutOfTouch,
                    Ok(Proposed::Outdated | Proposed::NotLeading) if has_lost_touch() => {
                        Proposed::OutOfTouch
                    }
                    proposed => proposed?,
                };
                return Ok(encode(&proposed)?);
            }
            question => question,
        };
        let answer_within = question.answer_within();
        let answer = async {
            if let Question::Renew { machine, request } = question {
                let answer = match self.inner.renew_here(&machine, request).await {
                    Ok(renewal) => Some(Ok(renewal)),
                    Err(LedgerError::Refused(refusal)) => Some(Err(refusal)),
                    Err(_) => None,
                };
                return Ok(encode(&answer)?);
            }

            Ok(self.inner.voter.answer_question(question).await?)
        };
        timeout(answer_within, answer)
            .await
            .map_err(|_| LedgerError::Unavailable)?
    }

    /// Sets each setting, or removes it if it has no value, all together or not
    /// at all. `allowed` is given the facts before and after, and is asked
    /// again if another change came first, but not if the settings are so
    /// already. A machine is removed for good. What apps store for a group goes
    /// with it. Nothing changes if a setting in `based_on` has another value by then.
    pub async fn change_settings(
        &self,
        wanted: &[(SettingId, Option<RawJson>)],
        based_on: &[(SettingId, Option<RawJson>)],
        allowed: impl Fn(&Facts, &Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change(|now| {
            let mut edits = change::change_settings(&now.facts, &self.voters(), wanted, based_on)?;
            if !edits.is_empty() {
                let after = now.facts.after(&edits);
                allowed(&now.facts, &after).map_err(LedgerError::NotAllowed)?;
                edits.extend(now.records.without_missing_groups(&after));
            }

            Ok(edits)
        })
        .await
    }

    /// Sets the secret, or removes it if `next` is `None`. With `replaces`, only
    /// if that is still its value. An old value is gone from every voter's disk
    /// about two minutes after it learns of the change, unless that disk fails.
    pub async fn set_secret(
        &self,
        name: &str,
        replaces: Option<&str>,
        next: Option<&str>,
    ) -> Result<(), LedgerError> {
        self.change(|now| Ok(change::set_secret(&now.facts, name, replaces, next)?))
            .await
    }

    /// Makes all of the changes or none, and returns the version that the
    /// records now have. It counts once, however often it is delivered. A write that only
    /// deletes what is not there saves nothing.
    /// [`LedgerError::Unavailable`] and [`LedgerError::SlowDisk`] leave open whether it
    /// was or will be made.
    /// `allowed` is given the facts just before the write, and is asked again
    /// if another change came first.
    pub async fn write_records(
        &self,
        app: &AppId,
        changes: &[app::Change],
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<u64, LedgerError> {
        let id = WriteId::generate();
        self.write_records_once(app, changes, id, None, allowed)
            .await
    }

    /// As [`Ledger::write_records`], for what Mycelium Runtime keeps for itself. Apps that
    /// have filled the store for all of them together do not stop it.
    pub async fn write_own_records(
        &self,
        app: &AppId,
        changes: &[app::Change],
    ) -> Result<u64, LedgerError> {
        let id = WriteId::generate();
        self.write_as(Writer::Runtime, app, changes, id, None, |_| Ok(()))
            .await
    }

    /// As [`Ledger::write_records`], for a write that another node may have made already, or
    /// makes now: the one that has `id`. It is then not made again, and the answer is its
    /// version. `tried_since` is when it was first asked for, if it was before. An earlier
    /// write that this node cannot rule out is [`LedgerError::Unavailable`].
    pub async fn write_records_once(
        &self,
        app: &AppId,
        changes: &[app::Change],
        id: WriteId,
        tried_since: Option<Instant>,
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<u64, LedgerError> {
        self.write_as(Writer::App, app, changes, id, tried_since, allowed)
            .await
    }

    async fn write_as(
        &self,
        writer: Writer,
        app: &AppId,
        changes: &[app::Change],
        id: WriteId,
        mut tried_since: Option<Instant>,
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<u64, LedgerError> {
        records::check(changes)?;
        let mut written = None;
        let write = async {
            let _turn = self.inner.writing.lock().await;
            let planned = self.inner.change(|now| {
                written = now.records.find_write(app, id);
                if written.is_some() {
                    return Ok(Vec::new());
                }

                if tried_since.is_some_and(|since| !now.records.remembers_since(app, since)) {
                    return Err(LedgerError::Unavailable);
                }

                allowed(&now.facts).map_err(LedgerError::NotAllowed)?;
                let version = now.records.version_at(now.facts.at + 1);
                let edits = now
                    .records
                    .write(&now.facts, app, changes, version, id, writer)?;
                if edits.is_empty() {
                    written = Some(now.records.version_at(now.facts.at));
                } else {
                    written = Some(version);
                    tried_since.get_or_insert_with(Instant::now);
                }

                Ok(edits)
            });
            planned.await
        };
        self.inner.in_time(write).await?;
        written.ok_or(LedgerError::Unavailable)
    }

    /// Does nothing if `owner` already owns the chat. `allowed` is given the
    /// facts just before the change, and is asked again if another change came
    /// first, but not if the change was made already. The other changes to a
    /// chat ask theirs in the same way. Its answer is whether the chosen policy is
    /// protected.
    pub async fn create_chat(
        &self,
        id: ChatId,
        new: &NewChat,
        owner: &MachineId,
        allowed: impl Fn(&Facts) -> Result<bool, Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change_if(allowed, |facts, is_protected| {
            change::create_chat(facts, id, new, is_protected, owner)
        })
        .await
    }

    /// Records for chats of an older version whether they were started in a folder. Leaves
    /// out those that are known already.
    pub async fn record_folder_kinds(
        &self,
        kinds: &BTreeMap<ChatId, bool>,
    ) -> Result<(), LedgerError> {
        self.change(|now| Ok(change::record_folder_kinds(&now.facts, kinds)))
            .await
    }

    /// Turns "Keep working offline" on or off for one chat.
    pub async fn set_keeps_working_offline(
        &self,
        id: ChatId,
        keeps: bool,
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change_if(allowed, |facts, ()| {
            change::set_keeps_working_offline(facts, id, keeps)
        })
        .await
    }

    /// Replaces the machine and the policy that a person chose for one chat. Its owner
    /// learns of them with the next renewal. `allowed` is always asked, and answers whether
    /// the policy is protected from now on.
    pub async fn set_place(
        &self,
        id: ChatId,
        place: &PlaceChoice,
        allowed: impl Fn(&Facts) -> Result<bool, Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change(|now| {
            let is_protected = allowed(&now.facts).map_err(LedgerError::NotAllowed)?;
            Ok(change::set_place(&now.facts, id, place, is_protected)?)
        })
        .await
    }

    /// Records that `holder` may have a copy of the chat. Call it before
    /// sending the copy, so that a deletion waits for that machine. `allowed` is
    /// also asked if `holder` was recorded before.
    pub async fn add_holder(
        &self,
        id: ChatId,
        holder: &MachineId,
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change(|now| {
            let edits = change::add_holder(&now.facts, id, holder)?;
            allowed(&now.facts).map_err(LedgerError::NotAllowed)?;
            Ok(edits)
        })
        .await
    }

    /// Moves a chat its owner has given up in `term`. See
    /// [`RightToRun::give_up`](crate::renewal::RightToRun::give_up).
    pub async fn move_chat(
        &self,
        id: ChatId,
        term: Term,
        to: &MachineId,
        allowed: impl Fn(&Facts) -> Result<NewOwner, Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change_if(allowed, |facts, with| {
            change::change_owner(facts, id, term, to, with)
        })
        .await
    }

    pub async fn delete_chat(
        &self,
        id: ChatId,
        allowed: impl Fn(&Facts) -> Result<(), Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        self.change_if(allowed, |facts, ()| change::delete_chat(facts, id))
            .await
    }

    /// Records that `holder` has deleted its copy. The deletion is forgotten
    /// after the last one.
    pub async fn confirm_deleted(&self, id: ChatId, holder: &MachineId) -> Result<(), LedgerError> {
        self.change(|now| Ok(change::confirm_deleted(&now.facts, id, holder)?))
            .await
    }

    /// Lets `machine` go on running its chats, if a quorum still answers.
    /// `machine` is the key its connection proved.
    pub async fn renew(
        &self,
        machine: &MachineId,
        request: RenewalRequest,
    ) -> Result<Renewal, LedgerError> {
        let leader = self
            .inner
            .voter
            .leading_node()
            .ok_or(LedgerError::Unavailable)?;
        let renewal = async {
            if leader == self.inner.me {
                return self.inner.renew_here(machine, request).await;
            }

            let question = Question::Renew {
                machine: machine.clone(),
                request,
            };
            let answer: Option<Result<Renewal, Refusal>> = self
                .inner
                .voter
                .post
                .peer(leader)
                .ask(&question)
                .await
                .map_err(|_| LedgerError::Unavailable)?;
            answer
                .ok_or(LedgerError::Unavailable)?
                .map_err(LedgerError::Refused)
        };
        timeout(ANSWER_WITHIN, renewal)
            .await
            .map_err(|_| LedgerError::Unavailable)?
    }

    /// Chats whose owner has been out of contact for so long that it must have
    /// stopped them. Empty on a node that does not lead.
    pub async fn stranded_chats(&self) -> Result<Vec<ChatId>, LedgerError> {
        let mut leadership = timeout(ANSWER_WITHIN, self.inner.leadership.lock())
            .await
            .map_err(|_| LedgerError::Unavailable)?;
        let Some(leadership) = self.inner.current_leadership(&mut leadership) else {
            return Ok(Vec::new());
        };
        let facts = self.facts()?;
        Ok(facts
            .chats
            .iter()
            .filter(|(_, chat)| {
                chat.when_cut_off == WhenCutOff::Stops && !leadership.may_be_running(&chat.owner)
            })
            .map(|(id, _)| *id)
            .collect())
    }

    /// Gives a stranded chat to another machine. Only the leading node can.
    pub async fn take_over(
        &self,
        id: ChatId,
        term: Term,
        to: &MachineId,
        allowed: impl Fn(&Facts) -> Result<NewOwner, Box<dyn Error + Send + Sync>> + Send + 'static,
    ) -> Result<(), LedgerError> {
        let (inner, to) = (self.inner.clone(), to.clone());
        let takeover = tokio::spawn(async move { inner.take_over(id, term, &to, allowed).await });
        timeout(ANSWER_WITHIN, takeover)
            .await
            .map_err(|_| LedgerError::Unavailable)?
            .map_err(|error| VoterError::Stopped(error.to_string()))?
    }

    /// Returns once the file can be opened again, which takes up to five
    /// seconds while another voter does not answer. Fails if the ledger had
    /// already stopped by itself.
    pub async fn close(self) -> Result<(), LedgerError> {
        Ok(voter::close(self, |ledger| &ledger.inner.voter).await?)
    }

    /// Asks `allowed` only if there is something to change, and plans with its answer.
    async fn change_if<T: Default>(
        &self,
        allowed: impl Fn(&Facts) -> Result<T, Box<dyn Error + Send + Sync>>,
        plan: impl Fn(&Facts, T) -> Result<Vec<Edit>, Refusal>,
    ) -> Result<(), LedgerError> {
        self.change(|now| {
            if plan(&now.facts, T::default())?.is_empty() {
                return Ok(Vec::new());
            }

            let answer = allowed(&now.facts).map_err(LedgerError::NotAllowed)?;
            Ok(plan(&now.facts, answer)?)
        })
        .await
    }

    async fn change(
        &self,
        plan: impl Fn(&Contents) -> Result<Vec<Edit>, LedgerError>,
    ) -> Result<(), LedgerError> {
        self.inner.in_time(self.inner.change(plan)).await
    }
}

impl Drop for Ledger {
    fn drop(&mut self) {
        self.upkeep.abort();
    }
}

/// See [`Ledger::changes`] and [`Ledger::record_changes`].
pub struct Changes {
    applied: watch::Receiver<Option<LogId>>,
    inner: Weak<Inner>,
    app: Option<AppId>,
    seen: u64,
}

impl Changes {
    /// Returns `false` once the ledger is closed.
    pub async fn next(&mut self) -> bool {
        while self.applied.changed().await.is_ok() {
            let Some(inner) = self.inner.upgrade() else {
                return false;
            };
            let newest = inner.newest_of(self.app.as_ref());
            if newest.as_ref().is_ok_and(|newest| *newest == self.seen) {
                continue;
            }

            self.seen = newest.unwrap_or_default();
            return true;
        }

        false
    }
}

impl Inner {
    /// What was applied waits in memory until the next call.
    fn read(&self) -> Result<Option<(LogId, Arc<Contents>)>, LedgerError> {
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let caught_up = match reader.take() {
            Some(reader) => reader.caught_up(&self.key)?,
            None => None,
        };
        *reader = match caught_up {
            Some(caught_up) => Some(caught_up),
            None => Reader::open(&self.voter.store, &self.key)?,
        };
        let now = reader.as_ref();
        Ok(now.map(|now| (now.at, now.contents.clone())))
    }

    /// Goes up when the facts may have changed, or the records of `app`.
    fn newest_of(&self, app: Option<&AppId>) -> Result<u64, LedgerError> {
        let Some((_, now)) = self.read()? else {
            return Ok(0);
        };
        Ok(app.map_or(now.facts_changed, |app| now.records.newest(app)))
    }

    /// Gives up soon if not enough machines are in touch, and later if they are.
    async fn in_time<T>(
        &self,
        work: impl Future<Output = Result<T, LedgerError>>,
    ) -> Result<T, LedgerError> {
        let began = Instant::now();
        let too_late = async {
            loop {
                let in_touch = self.voter.last_in_touch().max(Some(began)).unwrap_or(began);
                let (lost, late) = (in_touch + ANSWER_WITHIN, began + SAVED_WITHIN);
                if lost <= Instant::now() {
                    return LedgerError::Unavailable;
                }

                if late <= Instant::now() {
                    return LedgerError::SlowDisk;
                }

                sleep_until(lost.min(late)).await;
            }
        };
        tokio::select! {
            biased;
            done = work => done,
            error = too_late => Err(error),
        }
    }

    async fn change(
        &self,
        mut plan: impl FnMut(&Contents) -> Result<Vec<Edit>, LedgerError>,
    ) -> Result<(), LedgerError> {
        let mut applied = self.voter.store.applied();
        loop {
            applied.mark_unchanged();
            if let Some((seen, now)) = self.read()? {
                let planned = plan(&now);
                drop(now);
                let change = match &planned {
                    Ok(edits) => self.seal(edits)?,
                    Err(_) => Change { writes: Vec::new() },
                };
                if let Proposed::Done(at) = self.propose(seen, change).await? {
                    planned?;
                    let _ = applied
                        .wait_for(|now| now.is_some_and(|now| now.index >= at.index))
                        .await;
                    return Ok(());
                }
            }

            let _ = timeout(RETRY_AFTER, applied.changed()).await;
        }
    }

    fn seal(&self, edits: &[Edit]) -> Result<Change, LedgerError> {
        let writes = edits
            .iter()
            .map(|edit| edit.seal(&self.key))
            .collect::<Result<_, _>>()?;
        let change = Change { writes };
        if change.is_too_large() {
            return Err(Refusal::TooLarge(Limit::Change).into());
        }

        Ok(change)
    }

    async fn propose(&self, seen: LogId, change: Change) -> Result<Proposed, LedgerError> {
        match self.voter.leading_node() {
            Some(leader) if leader == self.me => Ok(self.voter.propose(None, seen, change).await?),
            Some(leader) => {
                let question = Question::Propose { seen, change };
                let peer = self.voter.post.peer(leader.clone());
                let waiting = self.voter.raft.wait(None);
                let is_replaced = waiting.metrics(
                    move |now| now.current_leader.as_ref() != Some(&leader),
                    "another leader",
                );
                tokio::select! {
                    answer = peer.ask(&question) => match answer {
                        Ok(Proposed::OutOfTouch) => Err(LedgerError::Unavailable),
                        answer => Ok(answer.unwrap_or(Proposed::NotLeading)),
                    },
                    _ = is_replaced => Ok(Proposed::NotLeading),
                }
            }
            None => Ok(Proposed::NotLeading),
        }
    }

    fn current_leadership<'a>(
        &self,
        known: &'a mut Option<Leadership>,
    ) -> Option<&'a mut Leadership> {
        let leading = {
            let metrics = self.voter.raft.metrics();
            let metrics = metrics.borrow_watched();
            (metrics.state == ServerState::Leader).then(|| metrics.vote.leader_id.to_committed())
        };
        let Some(id) = leading else {
            *known = None;
            return None;
        };
        if known.as_ref().is_none_or(|known| known.id != id) {
            *known = Some(Leadership {
                id,
                since: Instant::now(),
                renewed: BTreeMap::new(),
            });
        }

        known.as_mut()
    }

    async fn renew_here(
        &self,
        machine: &MachineId,
        request: RenewalRequest,
    ) -> Result<Renewal, LedgerError> {
        let mut known = self.leadership.lock().await;
        let asked_of = self
            .current_leadership(&mut known)
            .ok_or(LedgerError::NotLeading)?
            .id;
        if !self.voter.still_leads().await {
            return Err(LedgerError::NotLeading);
        }

        if let Some(seen) = request.seen {
            let obeyed = |now: &Contents| -> Result<Vec<Edit>, LedgerError> {
                Ok(change::note_obeyed(&now.facts, machine, seen)?)
            };
            let has_news = {
                let (_, now) = self.read()?.ok_or(LedgerError::NotLeading)?;
                !obeyed(&now)?.is_empty()
            };
            if has_news {
                timeout(ANSWER_WITHIN, self.change(obeyed))
                    .await
                    .map_err(|_| LedgerError::Unavailable)??;
                if !self.voter.still_leads().await {
                    return Err(LedgerError::NotLeading);
                }
            }
        }

        let leadership = self
            .current_leadership(&mut known)
            .filter(|leadership| leadership.id == asked_of)
            .ok_or(LedgerError::NotLeading)?;
        let (_, now) = self.read()?.ok_or(LedgerError::NotLeading)?;
        let facts = &now.facts;
        if facts.removed_machines.contains(machine) {
            return Err(Refusal::MachineRemoved.into());
        }

        if !facts.has_machine(machine) {
            return Err(Refusal::UnknownMachine.into());
        }

        leadership.renewed.insert(machine.clone(), Instant::now());
        let chats = (request.seen != Some(facts.at)).then(|| {
            facts
                .chats
                .iter()
                .filter(|(_, chat)| chat.owner == *machine)
                .map(|(id, chat)| OwnedChat::new(*id, chat))
                .collect()
        });
        Ok(Renewal {
            at: facts.at,
            chats,
        })
    }

    async fn take_over(
        &self,
        id: ChatId,
        term: Term,
        to: &MachineId,
        allowed: impl Fn(&Facts) -> Result<NewOwner, Box<dyn Error + Send + Sync>>,
    ) -> Result<(), LedgerError> {
        let mut known = self.leadership.lock().await;
        loop {
            if !self.voter.still_leads().await {
                return Err(LedgerError::NotLeading);
            }

            let leadership = self
                .current_leadership(&mut known)
                .ok_or(LedgerError::NotLeading)?;
            let (seen, facts) = {
                let (seen, now) = self.read()?.ok_or(LedgerError::NotLeading)?;
                (seen, now.facts.clone())
            };
            let is_done =
                change::change_owner(&facts, id, term, to, NewOwner::default())?.is_empty();
            let Some(chat) = facts.chats.get(&id).filter(|_| !is_done) else {
                return Ok(());
            };
            if chat.when_cut_off != WhenCutOff::Stops || leadership.may_be_running(&chat.owner) {
                return Err(Refusal::OwnerMayBeRunning.into());
            }

            let with = allowed(&facts).map_err(LedgerError::NotAllowed)?;
            let edits = change::change_owner(&facts, id, term, to, with)?;
            let change = self.seal(&edits)?;
            match self
                .voter
                .propose(Some(leadership.id), seen, change)
                .await?
            {
                Proposed::Done(_) => return Ok(()),
                Proposed::NotLeading | Proposed::OutOfTouch => return Err(LedgerError::NotLeading),
                Proposed::Outdated => sleep(RETRY_AFTER).await,
            }
        }
    }

    /// Brings the voters in line with the machines, one step at a time. A new
    /// machine only votes once it has caught up, so one that never appears
    /// cannot stop the others. A vote is only taken away if most of those left
    /// have caught up, so one that is off cannot stop them either.
    async fn match_voters(&self) -> Result<(), LedgerError> {
        let Some((_, now)) = self.read()? else {
            return Ok(());
        };
        let facts = now.facts.clone();
        drop(now);
        let wanted: BTreeMap<MachineId, Seat> = facts
            .machines()
            .filter_map(|(id, machine)| match machine?.role {
                Role::ControlPlane => Some((id.clone(), Seat::ControlPlane)),
                Role::Arbiter => Some((id.clone(), Seat::Arbiter)),
                Role::Worker | Role::Viewer => None,
            })
            .collect();
        let is_unreadable = |id: &MachineId| facts.has_machine(id) && facts.machine(id).is_none();
        let step = {
            let metrics = self.voter.raft.metrics();
            let metrics = metrics.borrow_watched();
            if metrics.state != ServerState::Leader || wanted.is_empty() {
                return Ok(());
            }

            let members = &metrics.membership_config;
            let voters: BTreeSet<_> = members.voter_ids().collect();
            let known: BTreeSet<_> = members.nodes().map(|(id, _)| id.clone()).collect();
            let missing: BTreeMap<_, _> = wanted
                .iter()
                .filter(|(id, _)| !known.contains(id))
                .map(|(id, seat)| (id.clone(), *seat))
                .collect();
            let has_caught_up = |id: &MachineId| {
                let matched = metrics.replication.as_ref().and_then(|all| all.get(id));
                matched.is_some_and(|matched| {
                    matched.as_ref().map(|log| log.index) == metrics.last_log_index
                })
            };
            let ready = wanted
                .keys()
                .find(|id| !voters.contains(id) && has_caught_up(id));
            let works_without = |gone: &MachineId| {
                let left = voters.iter().filter(|id| *id != gone);
                let (ready, waiting): (Vec<_>, Vec<_>) =
                    left.partition(|id| **id == self.me || has_caught_up(id));
                ready.len() > waiting.len()
            };
            let leaving = known
                .iter()
                .filter(|id| !wanted.contains_key(id) && !is_unreadable(id))
                .find(|id| !voters.contains(id) || works_without(id));
            if !missing.is_empty() {
                Some(ChangeMembers::AddNodes(missing))
            } else if let Some(id) = ready {
                Some(ChangeMembers::AddVoterIds(BTreeSet::from([id.clone()])))
            } else {
                leaving.map(|id| {
                    let id = BTreeSet::from([id.clone()]);
                    if voters.is_superset(&id) {
                        ChangeMembers::RemoveVoters(id)
                    } else {
                        ChangeMembers::RemoveNodes(id)
                    }
                })
            }
        };
        if let Some(step) = step {
            let attempt = self.voter.raft.change_membership(step, false);
            let _ = timeout(ANSWER_WITHIN, attempt).await;
        }

        Ok(())
    }
}

pub(crate) async fn write_first(
    voter: Voter,
    me: &MachineId,
    key: &LedgerKey,
    facts: Vec<Fact>,
) -> Result<Voter, LedgerError> {
    let written = async {
        let writes = facts
            .into_iter()
            .map(|fact| Edit::Put(fact).seal(key))
            .collect::<Result<_, _>>()?;
        let (_, rows) = voter.store.rows().map_err(VoterError::from)?;
        if !rows.is_empty() {
            return Err(LedgerError::AlreadyStarted);
        }

        if voter.is_empty() {
            voter
                .raft
                .initialize(BTreeMap::from([(me.clone(), Seat::ControlPlane)]))
                .await
                .map_err(voter::stopped)?;
        }

        voter
            .raft
            .wait(None)
            .state(ServerState::Leader, "the first machine leads")
            .await
            .map_err(voter::stopped)?;
        voter
            .raft
            .client_write(Change { writes })
            .await
            .map_err(|error| VoterError::from(io::Error::other(error)))?;
        Ok(())
    };
    let written = timeout(SAVED_WITHIN, written).await;
    if let Err(error) = written.unwrap_or(Err(LedgerError::SlowDisk)) {
        let _ = timeout(ANSWER_WITHIN, voter.close()).await;
        return Err(error);
    }

    Ok(voter)
}

async fn keep_up(inner: Arc<Inner>) {
    let mut metrics = inner.voter.raft.metrics();
    loop {
        let step = {
            let mut known = inner.leadership.lock().await;
            inner.current_leadership(&mut known).is_some()
        };
        if step && inner.match_voters().await.is_err() {
            sleep(CHECK_VOTERS_EVERY).await;
        }

        let _ = inner.read();

        if let Ok(Err(_)) = timeout(CHECK_VOTERS_EVERY, metrics.changed()).await {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::settings::Machine;

    use super::*;

    #[test]
    fn any_number_of_records_can_be_removed_at_once() {
        let key = LedgerKey::generate();
        let remove = Edit::Remove(crate::facts::Name::Secret("a".to_owned()));
        let writes = vec![remove.seal(&key).unwrap(); 300_000];

        assert!(!Change { writes }.is_too_large());
    }

    #[tokio::test(start_paused = true)]
    async fn a_change_that_is_too_large_is_not_taken_from_a_node_and_does_not_stop_a_start() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ledger.db");
        let (me, key) = (MachineId::new("atlas"), LedgerKey::generate());
        let machine = RawJson::of(&Machine {
            name: "atlas".to_owned(),
            role: Role::ControlPlane,
            can_change_settings: true,
            vnc: false,
        })
        .unwrap();
        let settings = BTreeMap::from([(SettingId::Machine(me.clone()), machine)]);
        let created = Ledger::create(me.clone(), settings, key.clone(), &path);
        let (ledger, _delivery) = created.await.unwrap();
        let secret = Fact::Secret("large".to_owned(), "x".repeat(13 * 1024 * 1024));
        let writes = vec![Edit::Put(secret).seal(&key).unwrap()];
        let change = Change { writes };
        let (seen, _) = ledger.inner.read().unwrap().unwrap();

        let question = Question::Propose {
            seen,
            change: change.clone(),
        };
        let question = serde_json::to_vec(&question).unwrap();
        let answer = ledger.answer(&me, &question).await.unwrap();
        let answer: Proposed = serde_json::from_slice(&answer).unwrap();
        assert_eq!(answer, Proposed::OutOfTouch);
        assert!(ledger.facts().unwrap().secrets.is_empty());

        let kept = ledger.voter().propose(None, seen, change).await.unwrap();
        assert!(matches!(kept, Proposed::Done(_)));
        ledger.close().await.unwrap();
        let (ledger, _delivery) = Ledger::open(me, key, &path).await.unwrap();
        ledger.set_secret("after", None, Some("x")).await.unwrap();
        assert_eq!(ledger.facts().unwrap().secrets.len(), 2);
    }
}

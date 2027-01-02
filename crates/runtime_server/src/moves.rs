//! Every kind of move. The old owner leaves, or is lost, and the ledger names a
//! new one. That machine sees a chat of its own in a term its log has not
//! reached, and takes it from there.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use futures_util::future::join_all;
use runtime_harness::spec::Moved;
use runtime_log::{ChatState, Held};
use runtime_protocol::{
    command::{ChatProgress, CommandError, ErrorReason, FollowFrom, ProgressAmount},
    id::{ChatId, MachineId, Mark, Position, Term},
    log::{ChatFolder, ChatMoved, Entry, Event, MoveReason},
};
use serde::{Deserialize, Serialize};
use tokio::{pin, sync::RwLockReadGuard, time::timeout};

use crate::{
    blocking::blocking,
    chat::{Change, read_entries},
    chats::{Chats, CopyOf},
    copies::{Copies, CopyError, Description},
    copying_folders::{CopySender, measured, needs_its_folder},
    meter::{LOOKED_AT_EVERY, Meter},
    news::News,
    refusal::{refusal, refused},
};

pub const LOOK_FOR_STRANDED_CHATS_EVERY: Duration = Duration::from_secs(5);

/// Orders the entries of a chat, also across owners.
pub type Moment = (Term, Position);

/// What a control plane node has of a chat.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Holding {
    pub log: Held,
    /// The entry that the copy of the folder belongs to.
    pub folder: Option<Moment>,
    /// Whether another machine could carry on from this alone.
    pub is_enough: bool,
}

/// What a chat's new owner asks a control plane node.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Fetch<T> {
    pub chat: ChatId,
    /// The term in which the asking machine owns the chat.
    pub term: Term,
    /// The state of the ledger that says so. 0 from a machine with an older version.
    #[serde(default)]
    pub seen: u64,
    pub held: T,
}

impl Chats {
    pub async fn holding(&self, chat: ChatId) -> Result<Holding, CommandError> {
        let (log, copies) = (self.log(), self.setup().copies(chat));
        blocking(move || {
            let held = log.held(chat).map_err(refused)?;
            let state = match log.state(chat) {
                Err(runtime_log::Error::ChatNotFound(_)) => return Ok(Holding::default()),
                state => state.map_err(refused)?,
            };
            let folder = newest_folder(&copies)?.map(|(at, _)| at);
            Ok(Holding {
                log: held,
                folder,
                is_enough: state.first_unreadable.is_none()
                    && (folder.is_some() || !needs_its_folder(&state)),
            })
        })
        .await
    }

    /// What another machine may go on from. Nothing if this one may have an old copy only,
    /// because the chat's group does not allow it.
    pub async fn offered(&self, chat: ChatId) -> Result<Holding, CommandError> {
        let (log, network) = (self.log(), self.network().clone());
        let is_old = blocking(move || {
            let Ok(state) = log.state(chat) else {
                return Ok(false);
            };
            if !network.is_unticked(state.group) {
                return Ok(false);
            }

            let entries = read_entries(&log, chat, FollowFrom::Start).map_err(refused)?;
            let (known, machine) = (network.term_of(chat), network.machine());
            Ok::<_, CommandError>(!is_complete(&entries, machine.as_ref(), known))
        });
        if is_old.await? {
            return Ok(Holding::default());
        }

        self.holding(chat).await
    }

    /// Takes a chat over that the ledger gave to this machine in `term`. Safe to
    /// repeat after a failure or a crash.
    pub async fn arrive(&self, chat: ChatId, term: Term) -> Result<(), CommandError> {
        let log = self.log();
        let is_known = blocking(move || log.state(chat).is_ok()).await;
        if is_known {
            let settled = self.request(chat, Change::EndAgent).await;
            self.finish(settled).await?;
        }

        let sources = self.fetch_log(chat, term).await?;
        self.changes().publish(chat);
        let log = self.log();
        let read = blocking(move || {
            let state = log.state(chat)?;
            Ok((state, read_entries(&log, chat, FollowFrom::Start)?))
        });
        let (state, entries) = read.await.map_err(refused)?;
        if state.first_unreadable.is_some() {
            return Err(refusal(
                ErrorReason::Unavailable,
                "A newer version of Mycelium Runtime wrote this chat. Update this machine",
            ));
        }

        let machine = self.network().machine().ok_or_else(no_network)?;
        let meter = Meter::default();
        let (folder, missing_files) = {
            let bringing = self.bring_folder(chat, term, &state, &entries, sources, &meter);
            pin!(bringing);
            loop {
                let brought = timeout(LOOKED_AT_EVERY, &mut bringing).await;
                self.tell_arriving(chat, term, Ok(meter.amount()));
                if let Ok(brought) = brought {
                    break brought?;
                }
            }
        };
        let moved = ChatMoved {
            machine,
            folder,
            missing_files,
        };
        let _gaining = self.gain(chat, term).await?;
        self.take_back(chat).await?;
        let after = state.newest;
        let arrival = Change::Arrive { term, after, moved };
        let arrived = self.request(chat, arrival).await;
        self.finish(arrived).await?;
        Ok(())
    }

    /// Says how far a chat is on its way to this machine, or why it does not get here.
    pub fn tell_arriving(
        &self,
        chat: ChatId,
        term: Term,
        got: Result<Option<ProgressAmount>, &CommandError>,
    ) {
        let network = self.network();
        let me = network.machine();
        let name = me.map(|me| network.name_of(&me)).unwrap_or_default();
        let progress = got.map(|amount| ChatProgress {
            text: format!("Moving to {name}"),
            amount,
            percent: None,
        });
        let waits_for = progress.as_ref().err().map(|error| {
            format!(
                "This chat has not reached {name} yet. {}. It is tried again by itself.",
                error.message.trim_end_matches('.')
            )
        });
        let progress = progress.ok();
        let news = News {
            term,
            waits_for,
            progress,
        };
        network.news().tell(chat, news);
    }

    /// Keeps this machine from leaving its network while it gets the chat.
    async fn gain(
        &self,
        chat: ChatId,
        term: Term,
    ) -> Result<RwLockReadGuard<'_, ()>, CommandError> {
        let gaining = self.network().gain_chat().await;
        if !self.network().owned().contains(&(chat, term)) {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The chat does not belong to this machine any more",
            ));
        }

        Ok(gaining)
    }

    /// Brings this machine's log up to date. Returns where the newest copies of
    /// the folder are.
    async fn fetch_log(
        &self,
        chat: ChatId,
        term: Term,
    ) -> Result<BTreeMap<Moment, MachineId>, CommandError> {
        let network = self.network();
        let nodes = network.other_control_plane_nodes();
        let asked = nodes.iter().map(|node| async move {
            let holding = network.holding(node, chat).await;
            (node, holding)
        });
        let mut folders = BTreeMap::new();
        let mut has_source = network.is_control_plane();
        for (node, holding) in join_all(asked).await {
            let Ok(holding) = holding else {
                continue;
            };
            if holding.log.newest().is_none() {
                continue;
            }

            has_source = true;
            if let Some(at) = holding.folder {
                folders.insert(at, node.clone());
            }

            let lock = self.copy_lock(chat, CopyOf::Log);
            let _growing = lock.lock().await;
            loop {
                let log = self.log();
                let held = blocking(move || log.held(chat)).await.map_err(refused)?;
                let seen = network.seen();
                let question = Fetch {
                    chat,
                    term,
                    seen,
                    held,
                };
                let Some(batch) = network.fetch_log(node, &question).await? else {
                    break;
                };
                let _gaining = self.gain(chat, term).await?;
                let log = self.log();
                let received = blocking(move || log.receive(chat, term, &batch));
                received.await.map_err(refused)?;
            }

            self.fetch_session(node, chat, term).await?;
        }

        if !has_source {
            return Err(refusal(
                ErrorReason::Unavailable,
                "No control plane node with a copy of the chat can be reached",
            ));
        }

        Ok(folders)
    }

    /// The log has to be up to date, and its lock held.
    async fn fetch_session(
        &self,
        node: &MachineId,
        chat: ChatId,
        term: Term,
    ) -> Result<(), CommandError> {
        let log = self.log();
        let held = blocking(move || log.held_session(chat));
        let mut held = held.await.map_err(refused)?;
        loop {
            let seen = self.network().seen();
            let question = Fetch {
                chat,
                term,
                seen,
                held,
            };
            let Some(batch) = self.network().fetch_session(node, &question).await? else {
                return Ok(());
            };
            let log = self.log();
            let received = blocking(move || log.receive_session(chat, term, &batch));
            held = received.await.map_err(refused)?;
            if held == question.held {
                return Ok(());
            }
        }
    }

    /// Returns the chat's folder on this machine, and what it lacks.
    async fn bring_folder(
        &self,
        chat: ChatId,
        term: Term,
        state: &ChatState,
        entries: &[Entry],
        sources: BTreeMap<Moment, MachineId>,
        meter: &Meter,
    ) -> Result<(String, Vec<String>), CommandError> {
        let machine = self.network().machine().ok_or_else(no_network)?;
        let throwaway = self.setup().throwaway_folder(chat);
        let used_last = match &state.folder {
            ChatFolder::Chosen(folder) => PathBuf::from(folder),
            ChatFolder::Throwaway => throwaway.clone(),
        };
        let was_last_here = match last_machine(entries) {
            Some(last) => last == machine,
            None => self.setup().agent_folder(chat).exists(),
        };
        let is_its_folder = match &state.folder {
            ChatFolder::Chosen(folder) => {
                let given = self.setup().given(chat).await;
                let given =
                    given.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))?;
                given.folder.as_ref() == Some(folder)
            }
            ChatFolder::Throwaway => true,
        };
        if was_last_here && is_its_folder && used_last.is_dir() {
            return Ok((path_text(&used_last)?, Vec::new()));
        }

        let lock = self.copy_lock(chat, CopyOf::Folder);
        let _growing = lock.lock().await;
        let copies = self.setup().copies(chat);
        let reading = copies.clone();
        let found = blocking(move || {
            let whole = reading.newest_whole().map_err(folder_failed)?;
            let borrows = reading.borrows().map_err(folder_failed)?;
            Ok::<_, CommandError>((newest_folder(&reading), whole, borrows))
        });
        let (newest, held, borrows) = found.await?;
        let source = sources.into_iter().next_back();
        let mut newest = match newest {
            Err(error) if source.is_none() => return Err(error),
            newest => newest.unwrap_or_default(),
        };
        let here = newest.as_ref().map(|(at, _)| *at);
        let source = source.filter(|(at, _)| here <= Some(*at));
        let mut fetched = source.clone().filter(|(at, _)| here < Some(*at));
        if borrows && fetched.is_none() {
            let made_whole = async {
                let sender = CopySender::new(self.network(), self.setup(), chat, state).await?;
                let made_whole = sender.make_whole().await;
                made_whole.map_err(|error| format!("{error:#}"))
            };
            if let Err(problem) = made_whole.await {
                fetched = source.clone();
                if fetched.is_none() {
                    return Err(refusal(
                        ErrorReason::Unavailable,
                        format!("The copy of the chat's folder could not be read: {problem}"),
                    ));
                }
            }
        }

        let fetch = async |node: &MachineId, held: Option<String>, to: &Copies| {
            let network = self.network();
            let seen = network.seen();
            let question = Fetch {
                chat,
                term,
                seen,
                held,
            };
            meter.begin();
            let fetching = network.fetch_folder(node, &question, to.clone(), meter);
            let measuring = network.folder_size(node, &question);
            measured(fetching, measuring, meter).await
        };
        if let Some((_, node)) = &fetched {
            let had_copy = held.is_some();
            if let Err(error) = fetch(node, held, &copies).await {
                let reading = copies.clone();
                let left = blocking(move || reading.newest_whole()).await;
                if !had_copy || left.map_err(folder_failed)?.is_some() {
                    return Err(error);
                }

                fetch(node, None, &copies).await?;
            }

            let reading = copies.clone();
            newest = blocking(move || newest_folder(&reading)).await?;
        }

        let is_throwaway = state.folder == ChatFolder::Throwaway;
        let Some((at, _)) = newest else {
            return if !needs_its_folder(state) {
                Ok((path_text(&throwaway)?, Vec::new()))
            } else {
                Err(refusal(
                    ErrorReason::Unavailable,
                    "No machine that can be reached has a copy of the chat's folder",
                ))
            };
        };

        let moved = self.setup().moved_folders(chat);
        let target = if is_throwaway {
            throwaway
        } else {
            moved.join(term.0.to_string())
        };
        let restore = || {
            let (copies, moved, target) = (copies.clone(), moved.clone(), target.clone());
            blocking(move || {
                if is_throwaway {
                    put_aside(&target, &moved.join(format!("before-{}", term.0)))?;
                } else {
                    remove_if_there(&target)?;
                }

                copies.restore(&target)
            })
        };
        let mut restored = restore().await;
        if restored.is_err() {
            let damaged = copies.clone();
            let is_damaged = blocking(move || damaged.is_damaged()).await;
            let previous = last_machine(entries).filter(|it| *it != machine);
            let node = match (is_damaged.map_err(folder_failed)?, source, previous) {
                (false, ..) => None,
                (true, Some((_, node)), _) => Some(node),
                (true, None, Some(node)) => {
                    let holding = self.network().holding(&node, chat).await;
                    let has_it = holding.is_ok_and(|it| it.folder >= Some(at));
                    has_it.then_some(node)
                }
                (true, None, None) => None,
            };
            if let Some(node) = node {
                let fresh = self.setup().fetched_copies(chat);
                let left_over = fresh.clone();
                let deleted = blocking(move || left_over.delete()).await;
                deleted.map_err(folder_failed)?;
                fetch(&node, None, &fresh).await?;
                let damaged = copies.clone();
                let replaced = blocking(move || damaged.replace_with(&fresh)).await;
                replaced.map_err(folder_failed)?;
                restored = restore().await;
            }
        }

        let restored = restored.map_err(folder_failed)?;
        let Description {
            ignored,
            too_large,
            unreadable,
            ..
        } = restored.description;
        let missing = [ignored, too_large, unreadable].concat();
        let folder = blocking(move || fs::canonicalize(restored.folder)).await;
        let folder = folder.map_err(|error| folder_failed(error.into()))?;
        Ok((path_text(&folder)?, missing))
    }

    /// Gives the chats of lost machines to others. Does nothing on a machine
    /// that does not lead the control plane.
    pub async fn move_stranded_chats(&self, waiting: &mut BTreeSet<ChatId>) {
        let network = self.network();
        let stranded = network.stranded_chats().await;
        waiting.retain(|chat| stranded.iter().any(|(stranded, _, _)| stranded == chat));
        for (chat, term, hosts) in stranded {
            let Some(to) = hosts.first() else {
                continue;
            };
            if !self.can_be_continued(chat).await {
                if waiting.insert(chat) {
                    eprintln!("Chat {chat} waits for its machine: there is no copy to go on from");
                }

                continue;
            }

            if let Err(error) = network.take_over(chat, term, to).await {
                eprintln!("Chat {chat} was not moved: {}", error.message);
            }
        }
    }

    async fn can_be_continued(&self, chat: ChatId) -> bool {
        if self.offered(chat).await.is_ok_and(|it| it.is_enough) {
            return true;
        }

        let network = self.network();
        let nodes = network.other_control_plane_nodes();
        let asked = nodes.iter().map(|node| network.holding(node, chat));
        let answers = join_all(asked).await;
        answers.into_iter().flatten().any(|it| it.is_enough)
    }
}

/// The reason of the last move, if no agent was started since.
pub fn reason_of_move(entries: &[Entry]) -> Option<MoveReason> {
    let events: Vec<Event> = entries
        .iter()
        .filter_map(|entry| entry.read().ok()?)
        .collect();
    let moved = events
        .iter()
        .rposition(|event| matches!(event, Event::ChatMoved(_)))?;
    let has_started = events[moved..]
        .iter()
        .any(|event| matches!(event, Event::AgentStarting(_)));
    if has_started {
        return None;
    }

    match (&events[..moved].last(), &events[moved]) {
        (Some(Event::ChatLeaving(leaving)), Event::ChatMoved(moved))
            if leaving.to == moved.machine =>
        {
            Some(leaving.reason)
        }
        _ => Some(MoveReason::MachineOffline),
    }
}

/// Whether the files of the newest session are on `machine`. A chat that was
/// started before its machine was in a network does not name the machine.
pub fn is_session_here(entries: &[Entry], machine: Option<&MachineId>) -> bool {
    let mut started_on = None;
    let mut session_on = None;
    let mut has_moved = false;
    for event in entries.iter().filter_map(|entry| entry.read().ok()?) {
        match event {
            Event::AgentStarting(starting) => started_on = Some(starting.machine),
            Event::SessionReady(_) => {
                session_on = started_on.clone();
                has_moved = false;
            }
            Event::ChatMoved(_) => has_moved = true,
            _ => {}
        }
    }

    match session_on {
        Some(Some(session_on)) => Some(&session_on) == machine,
        Some(None) => !has_moved,
        None => false,
    }
}

/// Whether the agent that made the newest session ran under a policy.
pub fn is_session_sandboxed(entries: &[Entry]) -> bool {
    let mut newest_start = false;
    let mut session = false;
    for event in entries.iter().filter_map(|entry| entry.read().ok()?) {
        match event {
            Event::AgentStarting(starting) => newest_start = starting.sandboxed,
            Event::SessionReady(_) => session = newest_start,
            _ => {}
        }
    }

    session
}

/// What an agent has to know about its new folder, until it took a prompt there.
pub fn unread_move(entries: &[Entry]) -> Option<Moved> {
    let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let mut events = events.filter_map(|event| match event {
        Event::PromptAccepted(_) => Some(None),
        Event::ChatMoved(moved) => Some(Some(Moved {
            missing_files: moved.missing_files,
        })),
        _ => None,
    });
    events.next().flatten()
}

/// Whether the newest agent was started on another machine than `machine`.
pub fn is_agent_elsewhere(entries: &[Entry], machine: Option<&MachineId>) -> bool {
    let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let mut machines = events.filter_map(|event| match event {
        Event::AgentStarting(starting) => Some(starting.machine),
        _ => None,
    });
    let started_on = machines.next().flatten();
    started_on.is_some_and(|started_on| Some(&started_on) != machine)
}

/// Whether the log on `machine`, which gets no more copies, has all that was said before the
/// chat got its newest owner, in the term `known`. It does if the chat left with its last
/// entry, or if that machine ran it until then.
fn is_complete(entries: &[Entry], machine: Option<&MachineId>, known: Option<Term>) -> bool {
    let (Some(last), Some(known)) = (entries.last(), known) else {
        return false;
    };
    let was_given_on = matches!(last.read(), Ok(Some(Event::ChatLeaving(_))));
    let ran_here = last_machine(entries).is_none_or(|last| Some(&last) == machine);
    known.0 <= last.mark().term.0 + 1 && (was_given_on || ran_here)
}

/// The machine that had the chat last. `None` if it never moved and every agent
/// was started before its machine was in a network.
fn last_machine(entries: &[Entry]) -> Option<MachineId> {
    let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let mut machines = events.filter_map(|event| match event {
        Event::ChatMoved(moved) => Some(Some(moved.machine)),
        Event::AgentStarting(starting) => Some(starting.machine),
        _ => None,
    });
    machines.next().flatten()
}

/// The newest copy of a folder, and the entry it belongs to.
pub fn newest_folder(copies: &Copies) -> Result<Option<(Moment, String)>, CommandError> {
    let newest = copies.newest_described().map_err(folder_failed)?;
    let Some((copy, description)) = newest else {
        return Ok(None);
    };
    let at = serde_json::from_str(&description.note);
    let at: Mark = at.map_err(|error| folder_failed(error.into()))?;
    Ok(Some(((at.term, at.position), copy)))
}

fn put_aside(folder: &Path, aside: &Path) -> io::Result<()> {
    if !folder.exists() {
        return Ok(());
    }

    if aside.exists() {
        return fs::remove_dir_all(folder);
    }

    if let Some(around) = aside.parent() {
        fs::create_dir_all(around)?;
    }

    fs::rename(folder, aside)
}

pub fn remove_if_there(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

pub fn path_text(path: &Path) -> Result<String, CommandError> {
    let text = path.to_str().map(ToOwned::to_owned);
    text.ok_or_else(|| {
        refusal(
            ErrorReason::Internal,
            "The path of the chat's folder is not valid text",
        )
    })
}

pub fn folder_failed(error: CopyError) -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        format!("The chat's folder could not be copied: {error}"),
    )
}

fn no_network() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "This machine is in no network. Create one or join one first",
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::{id::Timestamp, log::ChatLeaving};

    use super::*;

    fn entry(position: u64, term: u64, event: Event) -> Entry {
        Entry {
            position: Position(position),
            term: Term(term),
            at: Timestamp(0),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        }
    }

    fn moved_to(machine: &MachineId) -> Event {
        let moved = ChatMoved {
            machine: machine.clone(),
            folder: String::new(),
            missing_files: Vec::new(),
        };
        moved.into()
    }

    fn leaves_for(machine: &MachineId) -> Event {
        let leaving = ChatLeaving {
            to: machine.clone(),
            reason: MoveReason::Requested,
            uncounted_tokens: None,
        };
        leaving.into()
    }

    #[test]
    fn a_log_without_newer_copies_is_complete_only_up_to_the_move_that_it_saw() {
        let atlas = MachineId::new("atlas");
        let orion = MachineId::new("orion");
        let left = [
            entry(1, 2, moved_to(&orion)),
            entry(2, 2, leaves_for(&atlas)),
        ];
        let runs_elsewhere = &left[..1];
        let ran_here = [entry(1, 2, moved_to(&atlas))];
        let is_complete =
            |entries: &[Entry], known| is_complete(entries, Some(&atlas), Some(Term(known)));

        assert!(is_complete(&left, 3));
        assert!(!is_complete(&left, 4));
        assert!(!is_complete(runs_elsewhere, 2));
        assert!(!is_complete(runs_elsewhere, 3));
        assert!(is_complete(&ran_here, 2));
        assert!(is_complete(&ran_here, 3));
        assert!(!is_complete(&ran_here, 4));
    }
}

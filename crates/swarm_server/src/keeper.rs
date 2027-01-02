use std::{
    collections::BTreeMap,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use runtime_client::app::Runtime;
use runtime_protocol::{
    app::{Address, Change, Record},
    client::RequestError,
    command::{ChatSummary, ErrorReason},
    id::{ChatId, Timestamp},
    log::Status,
};
use swarm_protocol::{
    action::{Action, Actor, Refusal, act},
    book::Book,
};

use crate::prompt::MachineNames;

const MOST_TRIES: usize = 8;
/// What the store takes in one write, with some room left.
const MOST_CHANGES: usize = 100;
const MOST_BYTES: usize = 200 * 1024;

/// What was written.
#[derive(Debug, Default)]
pub struct Written {
    pub changed: Vec<Record>,
    pub gone: Vec<Address>,
}

impl Written {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.gone.is_empty()
    }

    fn add(&mut self, changes: Vec<Change>, version: u64) {
        for Change { address, value, .. } in changes {
            match value {
                Some(value) => self.changed.push(Record {
                    address,
                    value,
                    version,
                }),
                None => self.gone.push(address),
            }
        }
    }
}

/// The records as this machine knows them, and the way to change them.
pub struct Keeper {
    pub runtime: Runtime,
    book: Mutex<Book>,
    chats: Mutex<BTreeMap<ChatId, ChatSummary>>,
    machines: Mutex<MachineNames>,
    has_everything: AtomicBool,
}

impl Keeper {
    pub fn new(runtime: Runtime) -> Self {
        Self {
            runtime,
            book: Mutex::default(),
            chats: Mutex::default(),
            machines: Mutex::default(),
            has_everything: AtomicBool::new(false),
        }
    }

    pub fn book(&self) -> MutexGuard<'_, Book> {
        lock(&self.book)
    }

    /// The chats of agents, by what Runtime last said of them.
    pub fn chats(&self) -> MutexGuard<'_, BTreeMap<ChatId, ChatSummary>> {
        lock(&self.chats)
    }

    pub fn machines(&self) -> MutexGuard<'_, MachineNames> {
        lock(&self.machines)
    }

    /// Whether every record and every chat of an agent was read. Before that, a chat
    /// of an agent looks like any other.
    pub fn has_everything(&self) -> bool {
        self.has_everything.load(Ordering::Acquire)
    }

    pub fn has_read_everything(&self) {
        self.has_everything.store(true, Ordering::Release);
    }

    /// The network is another one, and its records are not known yet.
    pub fn forget(&self) {
        self.has_everything.store(false, Ordering::Release);
        *self.book() = Book::default();
        self.chats().clear();
        self.machines().clear();
    }

    pub fn has_changed(&self, record: &Record) {
        self.book().put(record);
    }

    pub fn is_gone(&self, address: &Address, version: u64) {
        let mut book = self.book();
        if book.version(address).is_some_and(|known| known <= version) {
            book.remove(address);
        }
    }

    /// Writes what `plan` makes of the records. If another machine was first, it
    /// reads what that one wrote and plans again. More than the store takes at once
    /// is written in parts, so `plan` has to leave out what is done.
    pub async fn write(
        &self,
        plan: impl Fn(&Book) -> Result<Vec<Change>, Refusal>,
    ) -> Result<Written, Refusal> {
        let mut written = Written::default();
        for _ in 0..MOST_TRIES {
            let changes = plan(&self.book())?;
            let is_done = self.write_parts(changes, &mut written).await?;
            if is_done {
                return Ok(written);
            }
        }

        Err(Refusal(
            "Other machines changed this at the same time. Try again.".into(),
        ))
    }

    /// Whether everything was written. Otherwise another machine was first.
    async fn write_parts(
        &self,
        changes: Vec<Change>,
        written: &mut Written,
    ) -> Result<bool, Refusal> {
        for part in parts(changes) {
            let answer = self.runtime.write(part.clone()).await;
            match answer {
                Ok(version) => {
                    self.book().apply(&part, version);
                    written.add(part, version);
                }
                Err(RequestError::Refused(error)) if error.reason == ErrorReason::Changed => {
                    self.read_again(&part).await?;
                    return Ok(false);
                }
                Err(error) => return Err(Refusal(error.to_string())),
            }
        }

        Ok(true)
    }

    pub async fn act(&self, by: Actor<'_>, action: &Action) -> Result<Written, Refusal> {
        self.write(|book| self.plan(book, by, action)).await
    }

    /// As [`act`], and refuses what only this machine knows to be wrong.
    pub fn plan(
        &self,
        book: &Book,
        by: Actor<'_>,
        action: &Action,
    ) -> Result<Vec<Change>, Refusal> {
        let changes = act(book, by, action, now())?;
        if let Action::ChangeDuty {
            agent: id,
            duty,
            group,
            ..
        } = action
            && let Some(agent) = book.agent(*id)
            && book.needs_new_chat(*id, duty, *group)
        {
            let chats = self.chats();
            let status = chats.get(&agent.chat).map(|chat| chat.status);
            let is_still = matches!(status, None | Some(Status::Idle | Status::Failed));
            if !is_still {
                return Err(Refusal(format!(
                    "{} is at work. Change its folder or group when it has ended.",
                    agent.name
                )));
            }
        }

        Ok(changes)
    }

    /// Every agent is read again, because limits count those of all machines.
    async fn read_again(&self, changes: &[Change]) -> Result<(), Refusal> {
        let agents = self.runtime.list(None, "agent/").await;
        let agents = agents.map_err(|error| Refusal(error.to_string()))?;
        for record in &agents {
            self.has_changed(record);
        }

        for change in changes {
            let read = self.runtime.read(change.address.clone()).await;
            let record = read.map_err(|error| Refusal(error.to_string()))?;
            let mut book = self.book();
            match record {
                Some(record) => book.put(&record),
                None => book.remove(&change.address),
            }
        }

        Ok(())
    }
}

fn parts(changes: Vec<Change>) -> Vec<Vec<Change>> {
    let mut parts = Vec::new();
    let mut part = Vec::new();
    let mut bytes = 0;
    for change in changes {
        let more = change
            .value
            .as_ref()
            .map_or(0, |value| value.as_str().len());
        let is_full = part.len() == MOST_CHANGES || bytes + more > MOST_BYTES;
        if is_full && !part.is_empty() {
            parts.push(std::mem::take(&mut part));
            bytes = 0;
        }

        bytes += more;
        part.push(change);
    }

    if !part.is_empty() {
        parts.push(part);
    }

    parts
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn now() -> Timestamp {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

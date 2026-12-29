//! Backs up a control plane node whenever it is time, and answers what people ask
//! about backup. Restoring is in `restore.rs`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::anyhow;
use futures_util::future::join_all;
use runtime_backup::{
    Error, KeyId, Origin, Repository, Saved, check_address,
    schedule::{is_interval, last_due, next_due},
};
use runtime_log::ChatState;
use runtime_protocol::{
    backup::{Request, Run, RunResult, SavedSettings, Settings, Status, Storage, StorageLogin},
    command::{CommandError, ErrorReason, Reply},
    id::{ChatId, MachineId, Timestamp},
    mcp::Secret,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::{File, remove_file},
    io::AsyncWriteExt,
    sync::Notify,
    time::timeout,
};
use uuid::Uuid;

use crate::{
    blocking::blocking,
    chats::Chats,
    clock::now,
    copying_folders::{CopySender, FolderCopying},
    files::{find_on_path, write_private},
    folders::make_private,
    moves::{Moment, newest_folder, remove_if_there},
    network::{BackupQuestion, CopyReply, LedgerCopy, Plan, not_allowed},
    refusal::refusal,
};

/// The names of the files in a snapshot.
pub const ABOUT: &str = "about.json";
pub const CHATS: &str = "chats.db";
pub const LEDGER: &str = "ledger.db";
/// Goes up when an older version could not restore a snapshot any more.
pub const FORMAT: u32 = 1;

/// Where restic usually is on a machine whose `PATH` does not have it.
const USUAL_RESTIC: &str = "/usr/bin/restic";
const LOOK_AGAIN: Duration = Duration::from_secs(60);
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_secs(10 * 60);
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
const FAILURES_KEPT: usize = 50;

type Answer<T> = Result<T, CommandError>;

/// What belongs to a snapshot, besides its other files.
#[derive(Serialize, Deserialize)]
pub struct About {
    pub format: u32,
    pub origin: Origin,
    pub ledger_key: [u8; 32],
    pub folders: BTreeMap<ChatId, SavedFolder>,
    pub left_chats: BTreeSet<ChatId>,
}

/// The copy of a chat's folder.
#[derive(Serialize, Deserialize)]
pub struct SavedFolder {
    /// The entry that the copy belongs to.
    pub at: Moment,
    /// Whether the machine ran the chat. Its copy also has what changed after that
    /// entry, which another machine's may lack.
    pub is_own: bool,
    pub copy: String,
}

/// This control plane node's part in backing up.
#[derive(Default)]
pub struct Backups {
    known: Mutex<Known>,
    /// Told when the plan changed or a person asks for a backup.
    pub woken: Arc<Notify>,
    is_asked: AtomicBool,
    pub(crate) saving: tokio::sync::Mutex<()>,
}

/// How often the backup that is due has failed.
#[derive(Default)]
pub struct Attempts(u32);

/// What one control plane node knows of the backups to one repository.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Known {
    repository: String,
    /// When `snapshots` was read.
    listed_at: Option<Timestamp>,
    /// Those of every machine.
    snapshots: Vec<Saved>,
    failures: Vec<Failure>,
    is_running: bool,
}

/// A failure of this node. A later attempt at the same backup replaces it.
#[derive(Clone, Serialize, Deserialize)]
struct Failure {
    due: Timestamp,
    run: Run,
}

struct Problem {
    summary: String,
    detail: String,
}

impl From<Error> for Problem {
    fn from(error: Error) -> Self {
        Self {
            summary: error.summary().to_owned(),
            detail: error.to_string(),
        }
    }
}

impl From<anyhow::Error> for Problem {
    fn from(error: anyhow::Error) -> Self {
        Self {
            summary: "Couldn't copy the data".to_owned(),
            detail: format!("The data could not be copied: {error:#}"),
        }
    }
}

pub fn find_restic(chosen: Option<PathBuf>) -> PathBuf {
    let found = chosen.or_else(|| find_on_path("restic"));
    found.unwrap_or_else(|| USUAL_RESTIC.into())
}

impl Backups {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn look_again(&self, back_up: bool) {
        self.is_asked.fetch_or(back_up, Ordering::Relaxed);
        self.woken.notify_one();
    }
}

impl Chats {
    /// Does what a person on this machine asks. Goes on without them.
    pub async fn backup(&self, request: Request) -> Answer<Reply> {
        let chats = self.clone();
        let done = tokio::spawn(async move {
            match request {
                Request::FindSnapshots(storage) => chats.find_snapshots(&storage).await,
                Request::Restore(restore) => chats.restore(restore).await,
                request if chats.network().is_control_plane() => {
                    let me = chats.network().machine();
                    chats.backup_for(me.as_ref(), request).await
                }
                request => chats.network().pass_on_backup(request).await,
            }
        });
        done.await
            .unwrap_or_else(|error| Err(refusal(ErrorReason::Internal, error.to_string())))
    }

    pub async fn answer_about_backup(
        &self,
        from: MachineId,
        question: BackupQuestion,
        reply: CopyReply,
    ) {
        let is_node = || self.network().other_control_plane_nodes().contains(&from);
        match question {
            BackupQuestion::Person(request) => {
                reply
                    .answer(self.backup_for(Some(&from), request).await)
                    .await;
            }
            BackupQuestion::Known if is_node() => {
                let known = self.backups().known().clone();
                reply.answer(Ok(known)).await;
            }
            BackupQuestion::LookAgain { back_up } if is_node() => {
                self.backups().look_again(back_up);
                reply.answer(Ok(())).await;
            }
            BackupQuestion::Known | BackupQuestion::LookAgain { .. } => {}
        }
    }

    /// Does what a person on the machine `caller` asks, on a control plane node.
    async fn backup_for(&self, caller: Option<&MachineId>, request: Request) -> Answer<Reply> {
        let network = self.network();
        let rules = network.rules()?;
        if let Some(caller) = caller
            && request != Request::Read
        {
            rules.may_change_settings(caller).map_err(not_allowed)?;
        }

        match request {
            Request::Read => return self.backup_status().await.map(Reply::Backup),
            Request::Save(settings) => {
                self.save_backup(settings).await?;
                self.tell_nodes(false).await;
            }
            Request::TurnOff => {
                let _saving = self.backups().saving.lock().await;
                let before = network.backup_plan()?;
                network.save_backup_plan(before.as_ref(), None).await?;
            }
            Request::BackUpNow => {
                if network.backup_plan()?.is_none() {
                    return Err(refusal(
                        ErrorReason::Conflict,
                        "Backup is off. Set it up first",
                    ));
                }

                self.tell_nodes(true).await;
            }
            Request::FindSnapshots(_) | Request::Restore(_) => {
                return Err(refusal(
                    ErrorReason::InvalidRequest,
                    "Restore a backup on the machine that is to have it",
                ));
            }
        }

        Ok(Reply::Done)
    }

    async fn tell_nodes(&self, back_up: bool) {
        self.backups().look_again(back_up);
        let nodes = self.network().other_control_plane_nodes();
        let question = BackupQuestion::LookAgain { back_up };
        let told = nodes.iter().map(|node| {
            let told = self
                .network()
                .ask_about_backup::<Answer<()>>(node, &question);
            timeout(ANSWERS_WITHIN, told)
        });
        join_all(told).await;
    }

    async fn backup_status(&self) -> Answer<Status> {
        let network = self.network();
        let Some(plan) = network.backup_plan()? else {
            return Ok(Status::default());
        };
        let nodes = network.other_control_plane_nodes();
        let asked = nodes.iter().map(|node| async move {
            let known = network.ask_about_backup(node, &BackupQuestion::Known);
            let known: Option<Answer<Known>> = timeout(ANSWERS_WITHIN, known).await.ok()?;
            Some((node.clone(), known?.ok()?))
        });
        let mut known: Vec<_> = join_all(asked).await.into_iter().flatten().collect();
        let own = self.backups().known().clone();
        known.extend(network.machine().map(|me| (me, own)));
        known.retain(|(_, known)| known.repository == plan.storage.repository);

        let running = known.iter().filter(|(_, known)| known.is_running);
        let running = running.map(|(node, _)| node.clone()).collect();
        let newest = known.iter().max_by_key(|(_, known)| known.listed_at);
        let snapshots = newest.map_or(&[][..], |(_, known)| &known.snapshots);
        let saved = snapshots.iter().map(|snapshot| Run {
            at: snapshot.at,
            machine: snapshot.origin.machine.clone(),
            machine_name: snapshot.origin.machine_name.clone(),
            result: RunResult::Saved {
                size: snapshot.size,
                added: snapshot.added,
            },
        });
        let failures = known.iter().flat_map(|(_, known)| &known.failures);
        let failures = failures.map(|failure| failure.run.clone());
        let mut runs: Vec<Run> = saved.chain(failures).collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.at));
        Ok(Status {
            runs,
            running,
            next: Some(next_due(plan.every_hours, now())),
            settings: Some(SavedSettings {
                repository: plan.storage.repository,
                login_name: plan.storage.login.map(|login| login.name),
                every_hours: plan.every_hours,
                keep: plan.keep,
            }),
        })
    }

    async fn save_backup(&self, wanted: Settings) -> Answer<()> {
        let saving = self.backups().saving.lock().await;
        let before = self.network().backup_plan()?;
        let mut next = plan(before.as_ref(), wanted)?;
        let repository = self.repository(&next.storage).map_err(refused)?;
        let same_place = before
            .as_ref()
            .filter(|before| before.storage.repository == next.storage.repository);
        let old_key = same_place.map(|before| &before.storage.encryption_key);
        let old_key = old_key.filter(|old| **old != next.storage.encryption_key);
        if let Some(old) = old_key {
            let old = Storage {
                encryption_key: old.clone(),
                ..next.storage.clone()
            };
            let old = self.repository(&old).map_err(refused)?;
            let replaced = add_key(&old, &repository, &next.storage.encryption_key).await;
            next.replaced_keys.extend(replaced.map_err(refused)?);
            let current = repository.current_key().await.map_err(refused)?;
            next.replaced_keys.retain(|key| *key != current);
        } else {
            repository.open_or_create().await.map_err(refused)?;
        }

        let saved = self
            .network()
            .save_backup_plan(before.as_ref(), Some(&next));
        saved.await?;
        drop(saving);
        self.remove_replaced_keys().await.map_err(|error| {
            refusal(
                error.reason,
                format!(
                    "The settings are saved, but a key that was replaced still opens the repository. The next backup tries to remove it again. {}",
                    error.message
                ),
            )
        })
    }

    async fn remove_replaced_keys(&self) -> Answer<()> {
        let _saving = self.backups().saving.lock().await;
        let plan = self.network().backup_plan()?;
        let Some(plan) = plan.filter(|plan| !plan.replaced_keys.is_empty()) else {
            return Ok(());
        };
        let repository = self.repository(&plan.storage).map_err(refused)?;
        for key in &plan.replaced_keys {
            repository.remove_key(key).await.map_err(refused)?;
        }

        let done = Plan {
            replaced_keys: Vec::new(),
            ..plan.clone()
        };
        let saved = self.network().save_backup_plan(Some(&plan), Some(&done));
        saved.await
    }

    /// Returns how long to wait before looking again.
    pub async fn back_up_if_due(&self, attempts: &mut Attempts) -> Duration {
        let backups = self.backups();
        let left_over = self.setup().backup_folder().join("new");
        let removed = blocking(move || remove_if_there(&left_over)).await;
        if let Err(error) = removed {
            eprintln!("What an earlier backup left could not be removed: {error}");
        }

        let Ok(Some(plan)) = self.network().backup_plan() else {
            *backups.known() = Known::default();
            return LOOK_AGAIN;
        };
        let begun = now();
        let due = last_due(plan.every_hours, begun);
        let until_next = next_due(plan.every_hours, begun).0 - begun.0;
        let until_next = Duration::from_millis(until_next);
        {
            let mut known = backups.known();
            if known.repository != plan.storage.repository {
                *known = Known {
                    repository: plan.storage.repository.clone(),
                    ..Known::default()
                };
            }
        }

        let is_asked = backups.is_asked.swap(false, Ordering::Relaxed);
        let result = self.back_up(&plan, due, is_asked).await;
        backups.known().is_running = false;
        let Err(problem) = result else {
            *attempts = Attempts::default();
            return LOOK_AGAIN.min(until_next);
        };
        eprintln!("The backup failed: {}", problem.detail);
        self.note_failure(due, begun, problem);
        backups.is_asked.fetch_or(is_asked, Ordering::Relaxed);
        let retry = FIRST_RETRY * 2_u32.saturating_pow(attempts.0.min(10));
        attempts.0 += 1;
        retry.min(LAST_RETRY).min(until_next)
    }

    fn note_failure(&self, due: Timestamp, at: Timestamp, problem: Problem) {
        let network = self.network();
        let Some(machine) = network.machine() else {
            return;
        };
        let run = Run {
            at,
            machine_name: network.name_of(&machine),
            machine,
            result: RunResult::Failed {
                summary: problem.summary,
                detail: problem.detail,
            },
        };
        let mut known = self.backups().known();
        known.failures.retain(|failure| failure.due != due);
        known.failures.insert(0, Failure { due, run });
        known.failures.truncate(FAILURES_KEPT);
    }

    async fn back_up(&self, plan: &Plan, due: Timestamp, is_asked: bool) -> Result<(), Problem> {
        let backups = self.backups();
        let repository = self.repository(&plan.storage)?;
        if backups.known().listed_at.is_none() {
            self.list_snapshots(&repository).await?;
        }

        let me = self.network().machine();
        let is_done = backups.known().snapshots.iter().any(|snapshot| {
            let origin = &snapshot.origin;
            Some(&origin.machine) == me.as_ref()
                && origin.series == plan.series
                && snapshot.at >= due
        });
        if is_done && !is_asked {
            return Ok(());
        }

        backups.known().is_running = true;
        let folder = self.setup().backup_folder().join("new");
        let saved = async {
            let origin = self.gather(&folder, plan.series.clone()).await?;
            repository.back_up(&folder, &origin).await?;
            Ok::<_, Problem>(origin)
        };
        let saved = saved.await;
        let removed = blocking(move || remove_if_there(&folder)).await;
        let origin = saved?;
        removed.map_err(anyhow::Error::from)?;
        backups
            .known()
            .failures
            .retain(|failure| failure.due != due);
        let tidied = repository.keep_newest(&origin.machine, plan.keep).await;
        if let Err(error) = self.list_snapshots(&repository).await {
            eprintln!("The snapshots could not be listed after a backup: {error}");
            backups.known().listed_at = None;
        }

        if let Err(error) = tidied {
            let detail = format!("Old snapshots could not be removed: {error}");
            eprintln!("{detail}");
            let summary = "Couldn't remove old snapshots".to_owned();
            self.note_failure(due, now(), Problem { summary, detail });
        }

        if let Err(error) = self.remove_replaced_keys().await {
            let detail = format!("A replaced key could not be removed: {}", error.message);
            eprintln!("{detail}");
            let summary = "Couldn't remove a replaced key".to_owned();
            self.note_failure(due, now(), Problem { summary, detail });
        }

        Ok(())
    }

    async fn list_snapshots(&self, repository: &Repository) -> Result<(), Error> {
        let listed_at = now();
        let snapshots = repository.snapshots().await?;
        let mut known = self.backups().known();
        known.listed_at = Some(listed_at);
        known.snapshots = snapshots;
        Ok(())
    }

    pub fn repository(&self, storage: &Storage) -> Result<Repository, Error> {
        let setup = self.setup();
        let cache = setup.backup_folder().join("cache");
        Repository::new(setup.restic.clone(), cache, storage)
    }

    /// Puts consistent copies of everything this machine holds in a new folder. The
    /// ledger comes last, so that it knows every chat and owner that the logs name.
    async fn gather(&self, folder: &Path, series: String) -> anyhow::Result<Origin> {
        let network = self.network();
        let owned = network.owned();
        for &(chat, term) in &owned {
            let copying = FolderCopying {
                network: network.clone(),
                log: self.log(),
                setup: self.setup().clone(),
                chat,
                group: None,
                term,
            };
            if let Err(problem) = copying.refresh().await {
                eprintln!("The folder of chat {chat} is backed up as it was before: {problem}");
            }
        }

        let (log, to) = (self.log(), folder.to_owned());
        let chats = blocking(move || {
            remove_if_there(&to)?;
            make_private(&to.join("folders"))?;
            log.copy_to(&to.join(CHATS))?;
            anyhow::Ok(log.chats(&BTreeSet::new())?)
        });
        let mut folders = BTreeMap::new();
        for (chat, state) in chats.await? {
            let is_own = owned.iter().any(|(own, _)| *own == chat);
            match self.gather_folder(folder, chat, &state, is_own).await {
                Ok(saved) => folders.extend(saved.map(|saved| (chat, saved))),
                Err(error) => eprintln!("The folder of chat {chat} is not backed up: {error:#}"),
            }
        }

        let copied = network.copy_ledger(folder.join(LEDGER)).await;
        let LedgerCopy {
            at,
            key,
            machine,
            machine_name,
        } = copied.map_err(|error| anyhow!(error.message))?;
        let origin = Origin {
            machine,
            machine_name,
            series,
            ledger_at: at,
        };
        let about = serde_json::to_vec(&About {
            format: FORMAT,
            origin: origin.clone(),
            ledger_key: key,
            folders,
            left_chats: network.left_chats(),
        })?;
        let file = folder.join(ABOUT);
        blocking(move || write_private(&file, &about)).await?;
        Ok(origin)
    }

    /// Puts the newest copy of a chat's folder in a file of its own, so that no
    /// chat's copy can name what is in another's. `None` if there is no copy.
    async fn gather_folder(
        &self,
        snapshot: &Path,
        chat: ChatId,
        state: &ChatState,
        is_own: bool,
    ) -> anyhow::Result<Option<SavedFolder>> {
        let store = self.setup().copies(chat);
        let newest = blocking(move || newest_folder(&store)).await;
        let Some((at, copy)) = newest.map_err(|error| anyhow!(error.message))? else {
            return Ok(None);
        };
        let sender = CopySender::new(self.network(), self.setup(), chat, state).await;
        let sender = sender.map_err(|problem| anyhow!(problem))?;
        let path = folder_file(snapshot, chat);
        let file = File::create(&path).await?;
        let sent = async {
            let mut file = sender.send(copy.clone(), None, file).await?;
            anyhow::Ok(file.flush().await?)
        };
        if let Err(error) = sent.await {
            remove_file(path).await?;
            return Err(error);
        }

        Ok(Some(SavedFolder { at, is_own, copy }))
    }
}

/// Where a snapshot in the folder `snapshot` has the copy of a chat's folder.
pub fn folder_file(snapshot: &Path, chat: ChatId) -> PathBuf {
    snapshot.join("folders").join(format!("{chat}.pack"))
}

/// What to save, given what a person entered and what is saved already.
fn plan(before: Option<&Plan>, wanted: Settings) -> Answer<Plan> {
    let invalid = |message: &str| refusal(ErrorReason::InvalidRequest, message);
    let repository = wanted.repository.trim().to_owned();
    let kind = check_address(&repository).map_err(refused)?;
    if !is_interval(wanted.every_hours) {
        return Err(invalid(
            "Choose a number of hours that divides a day evenly, such as 6",
        ));
    }

    if wanted.keep == 0 {
        return Err(invalid("Keep at least one snapshot for each machine"));
    }

    let name = wanted.login_name.filter(|name| !name.is_empty());
    let login = match name.filter(|_| kind.takes_login()) {
        Some(name) => {
            let saved = before.filter(|before| before.storage.repository == repository);
            let saved = saved.and_then(|before| before.storage.login.clone());
            let saved = saved.filter(|saved| saved.name == name);
            let secret = wanted.login_secret.or(saved.map(|saved| saved.secret));
            let secret =
                secret.ok_or_else(|| invalid("Enter the secret that belongs to this login"))?;
            Some(StorageLogin { name, secret })
        }
        None if kind.needs_login() => {
            return Err(invalid(
                "This storage needs a login. Enter both parts of it",
            ));
        }
        None => None,
    };
    let saved_key = before.map(|before| before.storage.encryption_key.clone());
    let encryption_key = wanted.encryption_key.or(saved_key);
    let encryption_key = encryption_key.filter(is_usable_key);
    let same_place = before.filter(|before| before.storage.repository == repository);
    let replaced_keys = same_place.map(|before| before.replaced_keys.clone());
    Ok(Plan {
        series: before.map_or_else(new_series, |before| before.series.clone()),
        storage: Storage {
            repository,
            login,
            encryption_key: encryption_key
                .ok_or_else(|| invalid("Enter an encryption key, or generate one"))?,
        },
        replaced_keys: replaced_keys.unwrap_or_default(),
        every_hours: wanted.every_hours,
        keep: wanted.keep,
    })
}

/// restic leaves out spaces around a new key.
fn is_usable_key(key: &Secret) -> bool {
    let key = key.expose();
    !key.is_empty() && key.trim() == key && !key.chars().any(char::is_control)
}

pub fn new_series() -> String {
    Uuid::now_v7().to_string()
}

/// Lets the new key open the repository too, and returns the old one if that still
/// opens it.
async fn add_key(old: &Repository, new: &Repository, key: &Secret) -> Result<Option<KeyId>, Error> {
    let old_key = match old.current_key().await {
        Err(Error::WrongKey) => {
            new.open().await?;
            return Ok(None);
        }
        old_key => old_key?,
    };
    match new.open().await {
        Err(Error::WrongKey) => old.add_key(key).await?,
        opened => opened?,
    }

    Ok(Some(old_key))
}

pub fn refused(error: Error) -> CommandError {
    let reason = match error {
        Error::BadAddress(_) | Error::LoginRefused(_) | Error::NoRepository | Error::WrongKey => {
            ErrorReason::InvalidRequest
        }
        Error::ResticMissing
        | Error::Unreachable(_)
        | Error::Busy
        | Error::Full(_)
        | Error::Failed(_)
        | Error::NotUnderstood(_)
        | Error::Io(_) => ErrorReason::Unavailable,
    };
    refusal(reason, error.to_string())
}

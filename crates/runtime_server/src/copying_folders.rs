use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::ensure;
use futures_util::future::join_all;
use runtime_access::ChatPolicy;
use runtime_log::{Change, ChatState, Log};
use runtime_protocol::{
    command::{CommandError, ErrorReason},
    id::{ChatId, GroupId, MachineId, Mark, Term},
    log::ChatFolder,
};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWrite, AsyncWriteExt, sink},
    pin, select,
    time::{Instant, sleep, timeout},
};
use tokio_util::io::SyncIoBridge;

use crate::{
    blocking::blocking,
    copies::{Copies, CopyError},
    meter::Meter,
    network::Network,
    refusal::{refusal, refused},
    setup::Setup,
};

const COPY_IDLE: Duration = Duration::from_secs(600);
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// How often a folder is looked at that an app may fill before the first agent starts.
const LOOK_FOR_FILES_EVERY: Duration = Duration::from_secs(10);
/// Copying takes at most one part in this many of the time an agent works.
const SHARE_OF_TIME: u32 = 5;

/// What the owner of a chat asks a machine that keeps a copy of its folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderCopy {
    pub chat: ChatId,
    /// The term in which the asking machine owns the chat.
    pub term: Term,
    /// The state of the ledger that says so. 0 from a machine with an older version.
    #[serde(default)]
    pub seen: u64,
    /// The copy that follows the question. `None` only asks what is held.
    pub copy: Option<String>,
}

/// What may be read of a chat's folder. If its newest agent here ran in a sandbox, the
/// folder is still read in one after the sandbox was turned off.
async fn policy_of_folder(
    network: &Network,
    setup: &Setup,
    chat: ChatId,
    state: &ChatState,
) -> Result<Option<ChatPolicy>, String> {
    let policy = network.policy(chat, state).map_err(|error| error.message)?;
    let given = setup.given(chat).await;
    let was_sandboxed = given.map_err(|error| format!("{error:#}"))?.sandboxed;
    if policy.is_some() || !was_sandboxed {
        return Ok(policy);
    }

    let isolated = network.isolated_policy(state);
    isolated.map_err(|error| error.message)
}

/// Sends the copies of one chat's folder. An agent with a policy could have its
/// repository name others that it cannot read itself, so what the copies borrow from
/// there is read as the agent reads it.
pub struct CopySender {
    setup: Arc<Setup>,
    chat: ChatId,
    /// Whether what the copies borrow may be read outside a sandbox.
    is_free: bool,
    /// The policy and the folder, if both matter.
    inside: Option<(ChatPolicy, PathBuf)>,
}

impl CopySender {
    /// Refuses only if the copies borrow from the folder's repository, and the policy
    /// is not known or a sandbox must not open the folder. The folder can be gone, and
    /// another machine can own the chat.
    pub async fn new(
        network: &Network,
        setup: &Arc<Setup>,
        chat: ChatId,
        state: &ChatState,
    ) -> Result<Self, String> {
        let copies = setup.copies(chat);
        let looked = blocking(move || Ok((copies.borrows()?, copies.taken_from()?))).await;
        let (borrows, taken_from) = looked.map_err(|error: CopyError| error.to_string())?;
        let mut sender = Self {
            setup: setup.clone(),
            chat,
            is_free: false,
            inside: None,
        };
        if !borrows {
            return Ok(sender);
        }

        let policy = policy_of_folder(network, setup, chat, state).await?;
        sender.is_free = policy.is_none();
        if let Some(policy) = policy {
            let folder = match (&state.folder, taken_from) {
                (ChatFolder::Chosen(_), Some(folder)) => {
                    ChatFolder::Chosen(folder.to_string_lossy().into_owned())
                }
                (folder, _) => folder.clone(),
            };
            let unusable = setup.unusable_folder(chat, &folder, &policy);
            if let Some(obstacle) = unusable.await {
                return Err(obstacle);
            }

            sender.inside = Some((policy, setup.folder(chat, &folder)));
        }

        Ok(sender)
    }

    pub fn copies(&self) -> Copies {
        self.setup.copies(self.chat)
    }

    /// Writes to `to` what a machine that has the copy `held` lacks of `copy`, and
    /// gives `to` back.
    pub async fn send<W>(&self, copy: String, held: Option<String>, mut to: W) -> anyhow::Result<W>
    where
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let copies = self.copies();
        if let Some((policy, folder)) = &self.inside {
            let sandbox = &self.setup.sandbox;
            let (folder, wanted) = (folder.clone(), (copy, held));
            sandbox
                .send_copy(self.chat, policy, &copies, folder, wanted, &mut to)
                .await?;
            return Ok(to);
        }

        let is_free = self.is_free;
        blocking(move || {
            ensure!(
                is_free || !copies.borrows()?,
                "the folder was copied again meanwhile"
            );

            let mut to = SyncIoBridge::new(to);
            copies.send(&copy, held.as_deref(), &mut to)?;
            Ok(to.into_inner())
        })
        .await
    }

    /// How many bytes [`CopySender::send`] writes.
    pub async fn size(&self, copy: String, held: Option<String>) -> anyhow::Result<u64> {
        let meter = Meter::default();
        self.send(copy, held, meter.count(sink())).await?;
        Ok(meter.done())
    }

    /// Has the newest copy need nothing of the folder's repository any more. If that
    /// fails, the copy stays as it is.
    pub async fn make_whole(&self) -> anyhow::Result<()> {
        let copies = self.copies();
        let begun = blocking(move || {
            let Some(copy) = copies.newest()? else {
                return Ok(None);
            };
            let path = copies.store().join("whole.pack");
            let mut options = fs::File::options();
            let options = options.read(true).write(true).create(true).truncate(true);
            let file = options.open(&path)?;
            fs::remove_file(path)?;
            anyhow::Ok(Some((copy, file)))
        });
        let Some((copy, file)) = begun.await? else {
            return Ok(());
        };
        let mut file = self.send(copy.clone(), None, File::from_std(file)).await?;
        file.flush().await?;
        file.rewind().await?;
        let mut file = file.into_std().await;
        let copies = self.copies();
        blocking(move || copies.receive(&copy, &mut file)).await?;
        Ok(())
    }
}

/// Whether an app may put files into the chat's folder, which no entry in the log tells.
/// An imported chat has no agent either, but its turns are over.
pub fn may_be_filled(state: &ChatState) -> bool {
    let waits_for_agent = state.title().is_none() || !state.queue.is_empty();
    let waits_for_clone = state.repository.is_some() && !state.is_cloned;
    state.folder == ChatFolder::Throwaway
        && state.agent.is_none()
        && waits_for_agent
        && !waits_for_clone
}

/// Whether the chat cannot go on elsewhere without a copy of its folder.
pub fn needs_its_folder(state: &ChatState) -> bool {
    state.folder != ChatFolder::Throwaway || state.agent.is_some() || state.is_cloned
}

/// Enough to see that files were added, changed or removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Files {
    count: u64,
    bytes: u64,
    changed_at: Option<SystemTime>,
}

impl Files {
    /// Follows no links.
    fn of(folder: &Path) -> io::Result<Self> {
        let mut files = Self::default();
        let mut folders = vec![folder.to_owned()];
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let about = entry.metadata()?;
                files.count += 1;
                files.bytes += about.len();
                files.changed_at = files.changed_at.max(about.modified().ok());
                if about.is_dir() {
                    folders.push(entry.path());
                }
            }
        }

        Ok(files)
    }
}

/// The folder of one chat that this machine owns in `term`.
pub struct FolderCopying {
    pub network: Network,
    pub log: Arc<Log>,
    pub setup: Arc<Setup>,
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub term: Term,
}

impl FolderCopying {
    /// Copies the folder while an agent works in it, after each turn, and when its
    /// files change before the first agent starts. Sends each copy to every control
    /// plane node that may have it. Runs until it is dropped, or the chat is deleted.
    pub async fn run(self) {
        if let Err(error) = self.keep().await {
            eprintln!(
                "The folder of chat {} is not copied any more: {}",
                self.chat, error.message
            );
        }
    }

    async fn keep(&self) -> Result<(), CommandError> {
        let (log, chat) = (self.log.clone(), self.chat);
        let mut follower = blocking(move || log.follow(chat)).await.map_err(refused)?;
        let mut newest_copy: Option<String> = None;
        let mut copied_at: Option<Mark> = None;
        let mut copied_files = None;
        let mut held = BTreeMap::new();
        let mut told = String::new();
        loop {
            let (log, chat) = (self.log.clone(), self.chat);
            let state = blocking(move || log.state(chat)).await.map_err(refused)?;
            let targets = self.targets();
            let is_working = state.turn.is_some();
            let started = Instant::now();
            let files = self.files_before_agent(&state).await;
            let is_changed = copied_at != Some(state.newest) || files != copied_files;
            if !targets.is_empty() && (is_working || is_changed) {
                match self.take(&state).await {
                    Ok(copy) => {
                        newest_copy = copy;
                        copied_at = Some(state.newest);
                        copied_files = files;
                        told.clear();
                    }
                    Err(problem) if problem != told => {
                        eprintln!("The folder of chat {chat} is not copied yet: {problem}");
                        told = problem;
                    }
                    Err(_) => {}
                }
            }

            let pause = LOOK_AGAIN.max(started.elapsed() * SHARE_OF_TIME);
            let is_everywhere = match &newest_copy {
                Some(copy) => {
                    let meter = Meter::default();
                    self.send(copy, &state, &targets, &mut held, &meter)
                        .await
                        .unwrap_or(false)
                }
                None => true,
            };
            let is_settled =
                targets.is_empty() || (copied_at == Some(state.newest) && copied_files == files);
            if is_working || !is_everywhere || !is_settled {
                sleep(pause).await;
                continue;
            }

            let changed = follower.changed(Some(state.newest));
            let changed = if may_be_filled(&state) && !targets.is_empty() {
                let look_again = pause.max(LOOK_FOR_FILES_EVERY);
                timeout(look_again, changed)
                    .await
                    .unwrap_or(Change::Entries)
            } else {
                changed.await
            };
            if changed != Change::Entries {
                return Ok(());
            }
        }
    }

    /// `None` once an agent was started, and while there is no folder.
    async fn files_before_agent(&self, state: &ChatState) -> Option<Files> {
        if !may_be_filled(state) {
            return None;
        }

        let folder = self.setup.folder(self.chat, &state.folder);
        blocking(move || Files::of(&folder)).await.ok()
    }

    /// Copies the folder as it is now, and returns once every control plane node
    /// that is online and may have it does, and at least one. For a chat that is
    /// about to leave.
    pub async fn hand_over(&self, meter: &Meter) -> Result<(), CommandError> {
        let state = self.state().await?;
        let Some(copy) = self.take_for_move(&state).await? else {
            return Ok(());
        };
        let mut held = BTreeMap::new();
        let targets = self.network.copy_targets(self.group);
        let sent = self.send(&copy, &state, &targets, &mut held, meter).await;
        let mut online = targets.iter().filter(|it| self.network.is_online(it));
        let has_copy = online.all(|machine| held.contains_key(machine));
        if held.is_empty() || !has_copy {
            self.try_to_send(&state, copy, meter).await?;
        }

        sent?;
        if !has_copy || (held.is_empty() && !self.network.is_control_plane()) {
            return Err(refusal(
                ErrorReason::Unavailable,
                "The chat cannot move, because a control plane node did not get a copy of its folder. Try again",
            ));
        }

        Ok(())
    }

    async fn state(&self) -> Result<ChatState, CommandError> {
        let (log, chat) = (self.log.clone(), self.chat);
        blocking(move || log.state(chat)).await.map_err(refused)
    }

    /// Copies the folder as it is now, on this machine only, and refuses if the
    /// chat could not go on from that elsewhere.
    pub async fn check(&self) -> Result<(), CommandError> {
        let state = self.state().await?;
        match self.take_for_move(&state).await? {
            Some(copy) => self.try_to_send(&state, copy, &Meter::default()).await,
            None => Ok(()),
        }
    }

    /// Finds out whether all of the copy can be read, before the chat depends on it.
    async fn try_to_send(
        &self,
        state: &ChatState,
        copy: String,
        meter: &Meter,
    ) -> Result<(), CommandError> {
        let sent = async {
            let sender = CopySender::new(&self.network, &self.setup, self.chat, state).await?;
            let sent = sender.send(copy, None, meter.count(sink())).await;
            sent.map_err(|error| format!("{error:#}"))
        };
        sent.await
            .map(drop)
            .map_err(|problem| cannot_move(&problem))
    }

    /// `None` if the chat has no folder yet.
    async fn take_for_move(&self, state: &ChatState) -> Result<Option<String>, CommandError> {
        let taken = self.take(state).await;
        let problem = match taken {
            Ok(None) if needs_its_folder(state) => "it is not there any more".to_owned(),
            Ok(taken) => return Ok(taken),
            Err(problem) => problem,
        };
        Err(cannot_move(&problem))
    }

    /// Copies the folder on this machine only. Does nothing once another machine
    /// has gone on with the chat, because the folder here is old then.
    pub async fn refresh(&self) -> Result<(), String> {
        let (log, chat) = (self.log.clone(), self.chat);
        let state = blocking(move || log.state(chat)).await;
        let state = state.map_err(|error| error.to_string())?;
        if state.newest.term > self.term {
            return Ok(());
        }

        self.take(&state).await.map(drop)
    }

    fn targets(&self) -> BTreeSet<MachineId> {
        if self.network.moves_when_offline(self.group) {
            self.network.copy_targets(self.group)
        } else {
            BTreeSet::new()
        }
    }

    /// `None` if the folder is not there. An agent with a policy could plant links
    /// to files that it cannot read itself, so its folder is read as it reads it.
    async fn take(&self, state: &ChatState) -> Result<Option<String>, String> {
        let policy = policy_of_folder(&self.network, &self.setup, self.chat, state).await?;
        let folder = self.setup.folder(self.chat, &state.folder);
        let looked_at = folder.clone();
        if !blocking(move || looked_at.exists()).await {
            return Ok(None);
        }

        let copies = self.setup.copies(self.chat);
        let note = serde_json::to_string(&state.newest).map_err(|error| error.to_string())?;
        let Some(policy) = policy else {
            let copy = blocking(move || copies.take(&folder, &note)).await;
            return copy.map(Some).map_err(|error| error.to_string());
        };
        let unusable = self
            .setup
            .unusable_folder(self.chat, &state.folder, &policy);
        if let Some(obstacle) = unusable.await {
            return Err(obstacle);
        }

        let sandbox = &self.setup.sandbox;
        let copy = sandbox.take_copy(self.chat, &policy, &copies, folder, note);
        copy.await.map(Some).map_err(|error| format!("{error:#}"))
    }

    /// Whether every machine has the copy now. Fails if one that stays online did not
    /// get it.
    async fn send(
        &self,
        copy: &str,
        state: &ChatState,
        targets: &BTreeSet<MachineId>,
        held: &mut BTreeMap<MachineId, String>,
        meter: &Meter,
    ) -> Result<bool, CommandError> {
        held.retain(|machine, _| targets.contains(machine));
        let lacking = targets.iter().filter(|machine| {
            self.network.is_online(machine) && held.get(*machine).is_none_or(|held| held != copy)
        });
        let sent = lacking.map(|machine| async move {
            let sent = self.send_to(machine, copy, state, meter).await;
            (machine.clone(), sent)
        });
        let mut failures = Vec::new();
        for (machine, sent) in join_all(sent).await {
            match sent {
                Ok(()) => drop(held.insert(machine, copy.to_owned())),
                Err(error) => {
                    eprintln!(
                        "The folder of chat {} did not reach a machine: {}",
                        self.chat, error.message
                    );
                    failures.push((machine, error));
                }
            }
        }

        for (machine, error) in failures {
            if self.network.stays_online(&machine).await {
                let name = self.network.name_of(&machine);
                return Err(refusal(
                    error.reason,
                    format!(
                        "The folder could not be copied to {name}. {}",
                        error.message
                    ),
                ));
            }
        }

        Ok(targets.iter().all(|machine| held.contains_key(machine))
            && held.values().all(|held| held == copy))
    }

    /// Leaves out what the machine says it has. If that turns out not to be so, it gets
    /// everything.
    async fn send_to(
        &self,
        machine: &MachineId,
        copy: &str,
        state: &ChatState,
        meter: &Meter,
    ) -> Result<(), CommandError> {
        let mut question = FolderCopy {
            chat: self.chat,
            term: self.term,
            seen: self.network.seen(),
            copy: None,
        };
        let sender = CopySender::new(&self.network, &self.setup, self.chat, state).await;
        let sender = sender.map_err(|problem| refusal(ErrorReason::Unavailable, problem))?;
        let network = &self.network;
        let mut failed = None;
        loop {
            question.copy = None;
            let asking = network.send_folder(machine, &question, &sender, None, meter);
            let held = timeout(COPY_IDLE, asking).await.map_err(|_| stalled())??;
            if held.as_deref() == Some(copy) {
                return Ok(());
            }

            if let Some(error) = failed.take_if(|_| held.is_some()) {
                return Err(error);
            }

            let leaves_out = held.is_some();
            question.copy = Some(copy.to_owned());
            meter.begin();
            let sending = network.send_folder(machine, &question, &sender, held.clone(), meter);
            let measuring = sender.size(copy.to_owned(), held);
            let sent = measured(sending, async { measuring.await.ok() }, meter).await;
            match sent {
                Err(error) if leaves_out => failed = Some(error),
                sent => return sent.map(drop),
            }
        }
    }
}

/// Lets the meter know how long a transfer is as soon as that is measured. The transfer does
/// not wait for it.
pub async fn measured<T>(
    transfer: impl Future<Output = Result<T, CommandError>>,
    measuring: impl Future<Output = Option<u64>>,
    meter: &Meter,
) -> Result<T, CommandError> {
    pin!(transfer, measuring);
    let mut sizing = true;
    let mut done = meter.done();
    let mut moved = Instant::now();
    let mut check = tokio::time::interval(LOOK_AGAIN);

    loop {
        select! {
            biased;
            result = &mut transfer => return result,
            size = &mut measuring, if sizing => {
                sizing = false;
                if let Some(size) = size {
                    meter.expect(size);
                }
            }
            _ = check.tick() => {
                let current = meter.done();
                if current != done {
                    done = current;
                    moved = Instant::now();
                } else if moved.elapsed() >= COPY_IDLE {
                    return Err(stalled());
                }
            }
        }
    }
}

fn stalled() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "The folder copy made no progress".to_owned(),
    )
}

fn cannot_move(problem: &str) -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        format!("The chat cannot move, because its folder cannot be copied: {problem}"),
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_slow_copy_keeps_going_but_a_silent_receiver_releases_the_chat() {
        let bytes = vec![0u8; 94_000];
        for stalls in [false, true] {
            let meter = Meter::default();
            meter.begin();
            let started = Instant::now();
            let transfer = async {
                let mut writer = meter.count(sink());
                sleep(Duration::from_secs(300)).await;

                for file in 0..1900 {
                    if stalls && file == 950 {
                        std::future::pending::<()>().await;
                    }

                    writer.write_all(&bytes).await.unwrap();
                    sleep(Duration::from_secs(1)).await;
                }

                sleep(Duration::from_secs(300)).await;
                Ok::<_, CommandError>(())
            };
            let copy = measured(transfer, async { Some(1900 * 94_000) }, &meter);
            let result = timeout(Duration::from_secs(2600), copy).await.unwrap();

            assert_eq!(result.is_err(), stalls);
            if stalls {
                assert!(started.elapsed() <= Duration::from_secs(1250) + COPY_IDLE + LOOK_AGAIN);
            }

            let amount = meter.amount().unwrap();
            assert_eq!(amount.total, 1900 * 94_000);
            assert_eq!(amount.done, meter.done());
            assert_eq!(
                meter.done(),
                if stalls { 950 * 94_000 } else { 1900 * 94_000 }
            );
        }
    }

    #[test]
    #[ignore = "writes and packs 170 MiB"]
    fn a_large_folder_sends_only_the_difference_after_the_agent_stops() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("atlas");
        let data = root.path().join("data");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&data).unwrap();
        let copies = Copies::new(data.join("copies"), &data);
        let mut bytes = vec![0u8; 94_000];
        let mut seed = 17u64;

        for file in 0..1900 {
            for part in bytes.as_chunks_mut::<8>().0 {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                part.copy_from_slice(&seed.to_le_bytes());
            }

            fs::write(source.join(file.to_string()), &bytes).unwrap();
        }

        let mut held = None;

        for note in ["running", "stopped"] {
            let start = Instant::now();
            let copy = copies.take(&source, note).unwrap();
            let taken = start.elapsed();
            let mut packed = Vec::new();
            copies.send(&copy, held.as_deref(), &mut packed).unwrap();
            eprintln!(
                "{note}: snapshot {taken:?}, total {:?}, {} bytes",
                start.elapsed(),
                packed.len()
            );

            if held.is_none() {
                assert!(packed.len() >= bytes.len() * 1900);
                fs::write(source.join("last"), "finished").unwrap();
            } else {
                assert!(packed.len() < bytes.len());
            }

            held = Some(copy);
        }
    }
}

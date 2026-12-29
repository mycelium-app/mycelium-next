//! Starts a new network from the newest snapshot of each control plane node.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use runtime_log::Log;
use runtime_protocol::{
    backup::{Restore, Snapshot, Storage},
    command::{CommandError, ErrorReason, Reply},
    id::{ChatId, Term},
};

use crate::{
    backup::{ABOUT, About, CHATS, FORMAT, LEDGER, folder_file, new_series, refused},
    blocking::blocking,
    chats::Chats,
    copies::CopyError,
    folders::make_private,
    moves::{newest_folder, remove_if_there},
    network::{StartOver, internal},
    refusal::refusal,
    setup::Setup,
};

type Answer<T> = Result<T, CommandError>;

/// One machine's snapshot, on this machine's disk.
struct Source {
    folder: PathBuf,
    about: About,
}

impl Chats {
    pub async fn find_snapshots(&self, storage: &Storage) -> Answer<Reply> {
        let repository = self.repository(storage).map_err(refused)?;
        let found = repository.snapshots().await.map_err(refused)?;
        let snapshots = found.into_iter().map(|snapshot| Snapshot {
            at: snapshot.at,
            network: snapshot.origin.series,
            machine: snapshot.origin.machine,
            machine_name: snapshot.origin.machine_name,
        });
        Ok(Reply::Snapshots(snapshots.collect()))
    }

    /// One at a time, because they share a folder.
    pub async fn restore(&self, wanted: Restore) -> Answer<Reply> {
        let _restoring = self.backups().saving.lock().await;
        if self.network().machine().is_some() {
            return Err(refusal(
                ErrorReason::Conflict,
                "This machine is already in a network. Restore on one that is in none",
            ));
        }

        if wanted.name.trim().is_empty() {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "Enter a name for this computer",
            ));
        }

        let folder = self.setup().backup_folder().join("restored");
        let restored = self.restore_through(&folder, wanted).await;
        let removed = blocking(move || remove_if_there(&folder)).await;
        if let Err(error) = removed {
            eprintln!("What was downloaded for the restore is still there: {error}");
        }

        restored.map(|()| Reply::Done)
    }

    async fn restore_through(&self, folder: &Path, wanted: Restore) -> Answer<()> {
        let sources = self.download(folder, &wanted).await?;
        let Some(first) = sources.first() else {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "There is no snapshot up to that time. Choose a later one",
            ));
        };
        let from = StartOver {
            name: wanted.name.trim().to_owned(),
            ledger: first.folder.join(LEDGER),
            key: first.about.ledger_key,
            nodes: sources
                .iter()
                .map(|source| source.about.origin.machine.clone())
                .collect(),
            storage: wanted.storage,
            series: new_series(),
        };
        let bring = async |chats| self.bring(sources, chats).await;
        self.network().start_over(from, bring).await
    }

    /// The one with the newest ledger comes first.
    async fn download(&self, folder: &Path, wanted: &Restore) -> Answer<Vec<Source>> {
        let repository = self.repository(&wanted.storage).map_err(refused)?;
        let snapshots = repository.snapshots().await.map_err(refused)?;
        let snapshots = runtime_backup::newest_of_each(&snapshots, &wanted.network, wanted.until);
        let to = folder.to_owned();
        let made = blocking(move || {
            remove_if_there(&to)?;
            make_private(&to)
        });
        made.await.map_err(unusable)?;
        let mut sources = Vec::new();
        for (number, snapshot) in snapshots.iter().enumerate() {
            let folder = folder.join(number.to_string());
            let restored = repository.restore(snapshot, &folder).await;
            restored.map_err(refused)?;
            let source = blocking(move || Source::read(folder)).await;
            sources.push(source.map_err(unusable)?);
        }

        Ok(sources)
    }

    /// Brings what the sources have of these chats here, and of chats that no network
    /// has. Returns those that can go on.
    async fn bring(
        &self,
        sources: Vec<Source>,
        chats: BTreeSet<ChatId>,
    ) -> Answer<BTreeSet<ChatId>> {
        let left = sources.iter().flat_map(|source| &source.about.left_chats);
        let wanted: BTreeSet<ChatId> = left.chain(&chats).copied().collect();
        self.network().set_aside(wanted.clone()).await?;
        let (log, setup) = (self.log(), self.setup().clone());
        let brought = blocking(move || {
            bring_logs(&log, &sources, &wanted)?;
            bring_folders(&setup, &sources, &wanted)?;
            anyhow::Ok(wanted)
        });
        for chat in brought.await.map_err(unusable)? {
            self.changes().publish(chat);
        }

        let mut going_on = BTreeSet::new();
        for chat in chats {
            if self.holding(chat).await.is_ok_and(|it| it.is_enough) {
                going_on.insert(chat);
            }
        }

        Ok(going_on)
    }
}

impl Source {
    fn read(folder: PathBuf) -> anyhow::Result<Self> {
        let about = fs::read(folder.join(ABOUT)).context("it does not say what it is of")?;
        let format = serde_json::from_slice::<serde_json::Value>(&about)?;
        ensure!(
            format["format"] == FORMAT,
            "a newer version of Mycelium Runtime made it. Update this machine first"
        );
        let about = serde_json::from_slice(&about)?;
        Ok(Self { folder, about })
    }
}

fn bring_logs(log: &Log, sources: &[Source], wanted: &BTreeSet<ChatId>) -> anyhow::Result<()> {
    for source in sources {
        let theirs = Log::open(source.folder.join(CHATS))?;
        for (chat, _) in theirs.chats(&BTreeSet::new())? {
            if wanted.contains(&chat)
                && let Err(error) = bring_log(log, &theirs, chat)
            {
                let machine = &source.about.origin.machine_name;
                eprintln!("Chat {chat} was not restored from {machine}: {error}");
            }
        }
    }

    Ok(())
}

fn bring_log(ours: &Log, theirs: &Log, chat: ChatId) -> runtime_log::Result<()> {
    let newest = |log: &Log| {
        log.state(chat)
            .map_or(Term::FIRST, |state| state.newest.term)
    };
    let term = newest(ours).max(newest(theirs));
    let mut held = ours.held(chat)?;
    while let Some(batch) = theirs.missing(chat, term, &held)? {
        let before = held;
        held = ours.receive(chat, term, &batch)?;
        if held == before {
            break;
        }
    }

    let mut held = ours.held_session(chat)?;
    while let Some(batch) = theirs.missing_session(chat, term, &held)? {
        let before = held;
        held = ours.receive_session(chat, term, &batch)?;
        if held == before {
            break;
        }
    }

    Ok(())
}

fn bring_folders(
    setup: &Setup,
    sources: &[Source],
    wanted: &BTreeSet<ChatId>,
) -> anyhow::Result<()> {
    let mut newest = BTreeMap::new();
    for source in sources {
        for (chat, saved) in &source.about.folders {
            let known = newest.entry(*chat).or_insert((saved, source));
            if (known.0.at, known.0.is_own) < (saved.at, saved.is_own) {
                *known = (saved, source);
            }
        }
    }

    newest.retain(|chat, _| wanted.contains(chat));
    for (chat, (saved, source)) in newest {
        let ours = setup.copies(chat);
        if matches!(newest_folder(&ours), Ok(Some((held, _))) if held >= saved.at) {
            continue;
        }

        let file = File::open(folder_file(&source.folder, chat));
        let brought = file.map_err(CopyError::from);
        if let Err(error) = brought.and_then(|mut file| ours.receive(&saved.copy, &mut file)) {
            eprintln!("The folder of chat {chat} was not restored: {error}");
        }
    }

    Ok(())
}

fn unusable(error: anyhow::Error) -> CommandError {
    internal(format!("The backup could not be restored: {error:#}"))
}

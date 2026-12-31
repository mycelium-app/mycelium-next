//! Replaces a Runtime that was installed without Nix by a newer version, and
//! goes back if that one does not answer.

mod download;
mod finish;
mod place;
mod tools;

use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use runtime_protocol::updates::{Installed, UpdateState};
use tokio::{fs, process::Command, time::timeout};

pub use finish::finish;
use place::{Last, Place};

/// Where the versions of Runtime are published.
pub const RELEASES: &str = "https://github.com/mycelium-app/mycelium-next/releases";

/// The hidden action with which a program calls [`finish`].
pub const FINISH_UPDATE: &str = "finish_update";

/// The hidden action with which a program calls [`Installation::fetch_tools`].
pub const FETCH_TOOLS: &str = "fetch_tools";

const ARBITER: &str = "runtime_arbiter";
const SAYS_ITS_VERSION_WITHIN: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Mycelium Runtime was installed through Nix here, so only Nix can update it")]
    Nix,
    #[error("another update is running on this machine")]
    Busy,
    #[error("{0} is not newer than the version on this machine")]
    NotNewer(String),
    /// Says nothing about the version. Another try may work.
    #[error("{address} could not be downloaded: {reason}")]
    Download { address: String, reason: String },
    #[error("the download of {0} does not match its checksum")]
    Checksum(String),
    #[error("{address} does not name a version")]
    NoVersion { address: String },
    #[error("{name} could not be unpacked: {reason}")]
    Unpack { name: String, reason: String },
    #[error("the new version's list of tools cannot be read: {0}")]
    Tools(#[from] serde_json::Error),
    #[error("{version} does not run on this machine: {reason}")]
    DoesNotRun { version: String, reason: String },
    #[error("{version} did not start within {seconds} seconds")]
    DidNotStart { version: String, seconds: u64 },
    #[error("the service could not be restarted: {0}")]
    Restart(io::Error),
    #[error("the folder of Mycelium Runtime cannot be changed: {0}")]
    Folder(#[from] io::Error),
    #[error("the arguments of {FINISH_UPDATE} are wrong")]
    Arguments,
}

pub type Result<T> = std::result::Result<T, Error>;

/// The Runtime that a program belongs to.
#[derive(Clone, Debug)]
pub struct Installation {
    releases: String,
    place: Option<Place>,
}

/// A version that is complete, and runs on this machine. No other update starts
/// while it exists.
#[derive(Debug)]
pub struct Prepared {
    version: String,
    lock: File,
}

impl Installation {
    /// `program` is the file that runs now.
    pub fn of(program: &Path, releases: &str) -> Self {
        Self {
            releases: releases.trim_end_matches('/').to_owned(),
            place: Place::of(program),
        }
    }

    pub fn installed(&self) -> Installed {
        if self.place.is_some() {
            Installed::Download
        } else {
            Installed::Nix
        }
    }

    /// The newest published version, which may be the one that runs.
    pub async fn newest(&self) -> Result<String> {
        let address = format!("{}/latest/download/latest", self.releases);
        let newest = download::text(&address).await?;
        let newest = newest.trim();
        if numbers(newest).is_none() {
            return Err(Error::NoVersion { address });
        }

        Ok(newest.to_owned())
    }

    /// What the last update here did, or does now. It is the same for every
    /// program of this installation, and after a restart.
    pub fn state(&self) -> UpdateState {
        self.place.as_ref().map_or(UpdateState::Idle, Place::state)
    }

    /// Downloads `version` and tries whether it runs here, also if it failed
    /// before. Changes nothing that is in use. [`Self::state`] is `Updating` as
    /// soon as this returns, before the first `await`. A failure is kept there,
    /// except [`Error::Download`].
    pub fn prepare(&self, version: &str) -> impl Future<Output = Result<Prepared>> + Send + use<> {
        let begun = self.begin(version);
        let releases = self.releases.clone();
        let version = version.to_owned();
        async move {
            let (place, lock, last) = begun?;
            let added = add(&place, &releases, &version).await;
            if let Err(error) = added {
                if matches!(error, Error::Download { .. }) {
                    place.restore_last(last)?;
                } else {
                    place.save_failure(&version, &error)?;
                }

                return Err(error);
            }

            Ok(Prepared { version, lock })
        }
    }

    fn begin(&self, version: &str) -> Result<(Place, File, Option<Last>)> {
        let place = self.place.clone().ok_or(Error::Nix)?;
        if !is_newer(version, &place.version) {
            return Err(Error::NotNewer(version.to_owned()));
        }

        let lock = place.lock()?;
        let last = place.last();
        place.save_running(version)?;
        Ok((place, lock, last))
    }

    /// Starts the helper that restarts this program's service with the new
    /// version, and goes back if that one does not call [`Self::started`].
    /// Returns before the restart. Needs a tokio runtime.
    pub fn switch(&self, prepared: Prepared) -> Result<()> {
        let place = self.place.as_ref().ok_or(Error::Nix)?;
        let Prepared { version, lock } = prepared;
        let mut helper = Command::new(place.program_of(&place.version));
        helper
            .arg(FINISH_UPDATE)
            .arg(&place.root)
            .args([&place.program, &place.version, &version])
            .stdin(Stdio::from(lock))
            .current_dir("/")
            .process_group(0);
        let spawned = helper.spawn();
        if let Err(error) = spawned {
            let error = Error::from(error);
            place.save_failure(&version, &error)?;
            return Err(error);
        }

        Ok(())
    }

    /// Says that this program works. Call it at every start, once the program
    /// serves: an update that does not hear it is undone.
    pub fn started(&self) -> Result<()> {
        if let Some(place) = &self.place {
            place.save_started()?;
        }

        Ok(())
    }

    /// Fetches the agents and helpers of this version that are missing or damaged.
    /// For the installer. An update does it by itself. An arbiter needs none.
    pub async fn fetch_tools(&self) -> Result<()> {
        let place = self.place.as_ref().ok_or(Error::Nix)?;
        fetch_tools(place, &place.folder_of(&place.version)).await
    }
}

/// Whether `version` comes after `than`. False if one of them is not a version.
pub fn is_newer(version: &str, than: &str) -> bool {
    match (numbers(version), numbers(than)) {
        (Some(version), Some(than)) => version > than,
        _ => false,
    }
}

fn numbers(version: &str) -> Option<[u64; 3]> {
    let is_plain = version.bytes().all(|it| it.is_ascii_digit() || it == b'.');
    let parts = version.split('.').map(|part| part.parse().ok());
    let parts: Vec<u64> = parts.collect::<Option<_>>()?;
    parts.try_into().ok().filter(|_| is_plain)
}

/// Puts `version` beside the others, complete and tried out. One that is there
/// and in use stays as it is, because its agents still need their files.
async fn add(place: &Place, releases: &str, version: &str) -> Result<()> {
    let there = place.folder_of(version);
    if place.current().as_deref() == Some(version) || place::is_in_use(&there)? {
        fetch_tools(place, &there).await?;
        return try_out(&place.program_of(version), version).await;
    }

    let unfinished = place.root.join("unfinished");
    remove(&unfinished).await?;
    let added = add_from(&unfinished, place, releases, version).await;
    let removed = remove(&unfinished).await;
    added.and(removed)
}

async fn add_from(unfinished: &Path, place: &Place, releases: &str, version: &str) -> Result<()> {
    let folder = unfinished.join("version");
    fs::create_dir_all(&folder).await?;
    let name = format!("mycelium-runtime-{version}-portable-x86_64-linux.tar.xz");
    let address = format!("{releases}/download/v{version}/{name}");
    let expected = download::text(&format!("{address}.sha256")).await?;
    let expected = expected.split_whitespace().next().unwrap_or_default();
    let archive = unfinished.join("archive");
    download::file(&address, expected, &archive).await?;
    tools::unpack_tar(&name, &archive, &folder, 1).await?;
    fs::remove_file(&archive).await?;
    fetch_tools(place, &folder).await?;
    try_out(&folder.join("bin").join(&place.program), version).await?;

    let finished = place.folder_of(version);
    remove(&finished).await?;
    fs::rename(&folder, &finished).await?;
    Ok(())
}

/// An arbiter runs no agents.
async fn fetch_tools(place: &Place, folder: &Path) -> Result<()> {
    if place.program == ARBITER {
        return Ok(());
    }

    tools::fetch(folder, &place.versions()).await
}

async fn try_out(program: &Path, version: &str) -> Result<()> {
    let does_not_run = |reason: String| Error::DoesNotRun {
        version: version.to_owned(),
        reason,
    };
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(SAYS_ITS_VERSION_WITHIN, output).await;
    let output = output.map_err(|_| does_not_run("it does not answer".to_owned()))?;
    let output = output.map_err(|error| does_not_run(error.to_string()))?;
    let said = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() {
        let errors = String::from_utf8_lossy(&output.stderr);
        let reason = errors.lines().next().unwrap_or("it stopped at once");
        return Err(does_not_run(reason.to_owned()));
    }

    if said.split_whitespace().last() != Some(version) {
        return Err(does_not_run(format!("it says it is {}", said.trim())));
    }

    Ok(())
}

async fn remove(folder: &Path) -> Result<()> {
    match fs::remove_dir_all(folder).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    path.with_added_extension(ending)
}

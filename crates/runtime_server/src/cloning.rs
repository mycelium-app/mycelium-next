//! Clones a chat's repository into its folder, before the first turn of the chat.

use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
};

use runtime_harness::stored_sessions::remove_folder;
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::{
    io::AsyncReadExt,
    process::{ChildStderr, Command},
    select,
    sync::{oneshot, watch},
    task::JoinSet,
};

use crate::{blocking::blocking, copies::git_program, git_requests::ClonePass};

/// Of a clone that a person stopped.
pub const STOPPED: &str = "You stopped it.";
/// Of what Git says, the end is kept. It has the reason.
const LONGEST_COMPLAINT: usize = 16 * 1024;
const SILENT_AT_MOST_SECONDS: u32 = 120;

/// A repository and where it goes.
pub struct Wanted {
    /// Such as `sam/harvest`.
    pub name: String,
    pub address: String,
    /// What Git needs to reach the server.
    pub environment: BTreeMap<String, String>,
    /// Counts until Git ends.
    pub pass: ClonePass,
    pub folder: PathBuf,
    /// Holds the clone until all of it is there. Nothing else may be in it.
    pub workshop: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// With how much of the repository has arrived, in percent, once Git knows it.
    Receiving(Option<u8>),
    Unpacking,
}

/// A clone that is being made. It ends once this is dropped, but only [`Cloning::stop`]
/// removes what is there of it.
pub struct Cloning {
    name: String,
    stage: watch::Receiver<Stage>,
    folders: [PathBuf; 2],
    stop: oneshot::Sender<()>,
    running: JoinSet<Result<(), String>>,
}

impl Cloning {
    /// Replaces what an earlier attempt left.
    pub fn begin(wanted: Wanted) -> Self {
        let (stop, stopped) = oneshot::channel();
        let name = wanted.name.clone();
        let folders = [wanted.workshop.clone(), wanted.folder.clone()];
        let (told, stage) = watch::channel(Stage::Receiving(None));
        let mut running = JoinSet::new();
        running.spawn(clone(wanted, told, stopped));
        Self {
            name,
            stage,
            folders,
            stop,
            running,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn stage(&self) -> Stage {
        *self.stage.borrow()
    }

    /// Fails with the reason, for a person to read.
    pub async fn ended(&mut self) -> Result<(), String> {
        match self.running.join_next().await {
            Some(Ok(result)) => result,
            Some(Err(error)) => Err(format!("The clone ended unexpectedly: {error}")),
            None => Err(STOPPED.to_owned()),
        }
    }

    /// Returns once nothing of the clone is there, also if it had just been completed.
    pub async fn stop(mut self) -> io::Result<()> {
        let _ = self.stop.send(());
        self.running.join_next().await;
        remove(self.folders).await
    }
}

/// Ends Git with all that it started.
struct ProcessGroup(Option<Pid>);

impl ProcessGroup {
    fn end(&self) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.end();
    }
}

async fn clone(
    wanted: Wanted,
    stage: watch::Sender<Stage>,
    stopped: oneshot::Receiver<()>,
) -> Result<(), String> {
    let Wanted {
        name,
        address,
        environment,
        pass,
        folder,
        workshop,
    } = wanted;
    let failed = |reason: String| {
        let reason = reason.trim_end_matches('.');
        format!("Git could not clone {name}. {reason}.")
    };
    let cleared = remove([workshop.clone(), folder.clone()]).await;
    cleared.map_err(|error| failed(format!("Its folder could not be emptied: {error}")))?;
    let made = workshop.clone();
    let made = blocking(move || fs::create_dir_all(made)).await;
    made.map_err(|error| failed(format!("Its folder could not be made: {error}")))?;

    let clone = workshop.join("clone");
    let started = git_clone(&address, &clone).envs(environment).spawn();
    let mut git = started.map_err(|error| failed(format!("Git did not start: {error}")))?;
    let group = ProcessGroup(git.id().and_then(|id| Pid::from_raw(id.cast_signed())));
    let said = git.stderr.take();
    let ended = async {
        let complaint = match said {
            Some(said) => end_of(said, &stage).await,
            None => String::new(),
        };
        let status = git.wait().await;
        (status, complaint)
    };
    tokio::pin!(ended);
    let (status, complaint) = select! {
        ended = &mut ended => ended,
        _ = stopped => {
            group.end();
            let _ = ended.await;
            return Err(STOPPED.to_owned());
        }
    };
    drop(pass);
    if !status.as_ref().is_ok_and(ExitStatus::success) {
        let _ = remove([workshop]).await;
        return Err(failed(reason_in(&complaint)));
    }

    let placed = blocking(move || {
        if let Some(parent) = folder.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::rename(clone, folder)?;
        remove_folder(&workshop)
    });
    let placed = placed.await;
    placed.map_err(|error| failed(format!("It could not be put into its folder: {error}")))
}

/// Git without anyone's settings, so that it runs no hook, filter or helper, asks for nothing
/// and saves nothing but the address. What it reports about its progress ends it if this
/// process is gone.
fn git_clone(address: &str, to: &Path) -> Command {
    let mut command = Command::new(git_program(None));
    for (name, _) in std::env::vars_os() {
        if name.as_bytes().starts_with(b"GIT_") {
            command.env_remove(name);
        }
    }

    command
        .env_remove("no_proxy")
        .env_remove("NO_PROXY")
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "https")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(["-c", "http.lowSpeedLimit=1"])
        .arg("-c")
        .arg(format!("http.lowSpeedTime={SILENT_AT_MOST_SECONDS}"))
        .args(["clone", "--progress", "--"])
        .arg(address)
        .arg(to)
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

async fn end_of(mut said: ChildStderr, stage: &watch::Sender<Stage>) -> String {
    let mut end = Vec::new();
    let mut read = [0; 4096];
    while let Ok(count @ 1..) = said.read(&mut read).await {
        end.extend_from_slice(&read[..count]);
        end.drain(..end.len().saturating_sub(LONGEST_COMPLAINT));
        if let Some(reached) = stage_in(&String::from_utf8_lossy(&end)) {
            stage.send_replace(reached);
        }
    }

    String::from_utf8_lossy(&end).into_owned()
}

/// What Git said last about its progress.
fn stage_in(said: &str) -> Option<Stage> {
    if said.contains("Resolving deltas:") || said.contains("Updating files:") {
        return Some(Stage::Unpacking);
    }

    let (_, newest) = said.rsplit_once("Receiving objects:")?;
    let (percent, _) = newest.split_once('%')?;
    let percent = percent.trim().parse().ok()?;
    Some(Stage::Receiving(Some(percent)))
}

/// What Git and the server say about a failure, without their progress. If the server gave a
/// reason, Git's own words for the refusal are left out.
fn reason_in(complaint: &str) -> String {
    let lines = complaint.split(['\n', '\r']).map(str::trim);
    let from_server = |line: &str| {
        let is_progress = line.contains("objects") || line.starts_with("remote: Total ");
        line.starts_with("remote: ") && !is_progress
    };
    let has_reason = lines.clone().any(from_server);
    let reasons = lines.filter_map(|line| {
        if from_server(line) {
            return line.strip_prefix("remote: ");
        }

        let from_git = line.strip_prefix("fatal: ");
        let from_git = from_git.or(line.strip_prefix("error: "));
        from_git.filter(|it| !has_reason || !is_refusal(it))
    });
    let mut reasons: Vec<_> = reasons
        .map(|it| it.trim().trim_end_matches('.'))
        .filter(|it| !it.is_empty())
        .collect();
    reasons.dedup();
    if reasons.is_empty() {
        return "Git does not say why".to_owned();
    }

    reasons.join(", ")
}

/// Whether Git says no more than that the server refused.
fn is_refusal(said: &str) -> bool {
    said.starts_with("unable to access '") || said.starts_with("repository '")
}

async fn remove(folders: impl IntoIterator<Item = PathBuf> + Send + 'static) -> io::Result<()> {
    blocking(move || {
        let mut folders = folders.into_iter();
        folders.try_for_each(|folder| remove_folder(&folder))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_told_without_the_progress_before_it() {
        let refused = "Cloning into '/tmp/atlas'...\nremote: The project was not found.\n\
             fatal: repository 'https://git.example.com/sam/harvest/' not found\n";
        let cut_off = "remote: Enumerating objects: 90, done.\nremote: Counting objects: 50%\r\
             remote: Total 90 (delta 1), reused 0\nReceiving objects:  10% (9/90)\r\
             error: RPC failed\nfatal: early EOF\n";
        assert_eq!(reason_in(refused), "The project was not found");
        let unreachable = "fatal: unable to access 'https://git.example.com/sam/harvest/': \
             Could not resolve host: git.example.com\n";
        assert_eq!(
            reason_in(unreachable),
            "unable to access 'https://git.example.com/sam/harvest/': \
             Could not resolve host: git.example.com"
        );
        assert_eq!(reason_in(cut_off), "RPC failed, early EOF");
        assert_eq!(reason_in(""), "Git does not say why");
    }

    #[test]
    fn the_progress_is_what_has_arrived_until_git_unpacks_it() {
        let said = "remote: Compressing objects: 100% (9/9), done.\n\
             Receiving objects:   7% (7/90)\rReceiving objects:  10% (9/90)\r";
        let ten = Some(Stage::Receiving(Some(10)));
        assert_eq!(stage_in(said), ten);
        assert_eq!(stage_in(&format!("{said}Receiving obj")), ten);
        assert_eq!(stage_in("remote: Counting objects:  50% (9/18)\r"), None);
        assert_eq!(stage_in("Receiving objects:   "), None);
        let unpacking = format!("{said}Receiving objects: 100% (90/90), done.\nResolving deltas: ");
        assert_eq!(stage_in(&unpacking), Some(Stage::Unpacking));
    }
}

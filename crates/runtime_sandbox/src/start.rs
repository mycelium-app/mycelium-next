//! One started command. This process stays with it, so that everything the
//! command started ends with it, also what left its process group.

use std::{
    ffi::OsString, fs, os::unix::process::CommandExt, path::PathBuf, pin::pin, process::exit,
    time::Duration,
};

use anyhow::bail;
use rustix::{
    io::Errno,
    process::{
        Pid, Signal, WaitOptions, getpid, getppid, kill_process, kill_process_group,
        set_child_subreaper, set_parent_process_death_signal, wait,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::timeout,
};

use crate::{attend::end_of, commands::code, nono::Nono, sockets::supervisor::Supervisor};

const TIME_TO_END: Duration = Duration::from_secs(2);
/// In its arguments, where those of the guard end: after this program, `guard` and the
/// file with its rules.
pub const BEFORE_THE_COMMAND: usize = 3;

/// Told to `runtime_sandbox command`.
#[derive(Serialize, Deserialize)]
pub struct Start {
    pub nono: Nono,
    pub profile: PathBuf,
    pub arguments: Vec<OsString>,
    /// Where to wait for the guard, if somebody has to look after the command's sockets.
    pub supervisors: Option<PathBuf>,
    pub parent: u32,
}

impl Start {
    /// Exits as the command does. It ends the command when the filter asks for
    /// that or has ended itself.
    pub fn run(self) -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let ended = runtime.block_on(self.command());
        end_the_rest()?;

        exit(ended?)
    }

    async fn command(mut self) -> anyhow::Result<i32> {
        let mut asked_to_end = signal(SignalKind::terminate())?;
        let has_parent = end_with(self.parent, Signal::TERM)?;
        set_child_subreaper(Some(getpid()))?;
        if !has_parent {
            bail!("the chat ended before its command started");
        }

        if let Some(folder) = &self.supervisors {
            let place = folder.join(format!("sockets-{}", std::process::id()));
            Supervisor::new(&place)?.start()?;
            let options = [OsString::from("--supervisor"), place.into()];
            self.arguments
                .splice(BEFORE_THE_COMMAND..BEFORE_THE_COMMAND, options);
        }

        let mut nono = self.nono.command(&self.profile);
        let child = nono.args(self.arguments).process_group(0).spawn()?;
        let child = Pid::from_child(&child);
        let mut end = pin!(end_of(child));
        tokio::select! {
            status = &mut end => return Ok(code(status?)),
            _ = asked_to_end.recv() => {}
        }

        let _ = kill_process_group(child, Signal::TERM);
        let status = timeout(TIME_TO_END, end).await;

        Ok(status.map_or(1, |status| status.map_or(1, code)))
    }
}

/// What a process leaves behind becomes our own child, so this ends only once
/// nothing is left.
fn end_the_rest() -> anyhow::Result<()> {
    loop {
        // Only our direct children, because a look at every process is too slow to
        // catch one that keeps starting its successor and ending.
        let children = fs::read_to_string("/proc/thread-self/children")?;
        let children = children.split_whitespace().filter_map(|id| id.parse().ok());
        for child in children.filter_map(Pid::from_raw) {
            let _ = kill_process(child, Signal::KILL);
        }

        loop {
            match wait(WaitOptions::NOHANG) {
                Ok(Some(_)) | Err(Errno::INTR) => {}
                Ok(None) => break,
                Err(Errno::CHILD) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// Sends this process `signal` once its parent ends. Says whether `parent` still is
/// its parent.
pub fn end_with(parent: u32, signal: Signal) -> rustix::io::Result<bool> {
    set_parent_process_death_signal(Some(signal))?;
    let now = getppid().map(|parent| parent.as_raw_nonzero().get().cast_unsigned());

    Ok(now == Some(parent))
}

pub fn parent_of(process: Pid) -> Option<Pid> {
    let status = fs::read(format!("/proc/{}/stat", process.as_raw_nonzero())).ok()?;
    let status = String::from_utf8_lossy(&status);
    // The name before it can hold anything, also brackets and spaces.
    let (_, after_name) = status.rsplit_once(") ")?;
    let parent = after_name.split(' ').nth(1)?.parse().ok()?;

    Pid::from_raw(parent)
}

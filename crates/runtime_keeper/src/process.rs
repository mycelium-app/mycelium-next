use std::{
    collections::VecDeque,
    ffi::OsStr,
    io::{self, BufRead},
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command, Stdio},
};

use rustix::process::{Pid, WaitOptions};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe,
    sync::{mpsc, watch},
    task::spawn_blocking,
};

use crate::{
    frame::MAX_LINE_BYTES,
    journal::{Journal, StoredBody},
    launch::ProcessToStart,
    protocol::{EntryKind, Exit},
};

/// Set for the process and inherited by what it starts, so that a later keeper
/// of the folder can find what is left of it.
pub(crate) const FOLDER_VARIABLE: &str = "RUNTIME_KEEPER_FOLDER";
const READ_BYTES: usize = 64 * 1024;
const KEPT_ERROR_BYTES: usize = 64 * 1024;

pub(crate) struct Process {
    pub pid: Pid,
    exit: Option<Exit>,
}

pub(crate) struct Pipes {
    pub input: pipe::Sender,
    pub output: pipe::Receiver,
    pub errors: pipe::Receiver,
}

impl Process {
    /// Must run on the program's first thread: on Linux the process is killed
    /// when the thread that started it goes.
    pub fn start(wanted: &ProcessToStart, folder: &OsStr) -> io::Result<(Self, Pipes)> {
        let mut command = Command::new(&wanted.program);
        command
            .args(&wanted.arguments)
            .current_dir(&wanted.working_folder)
            .env_clear()
            .envs(wanted.environment.iter().map(|(name, value)| (name, value)))
            .env(FOLDER_VARIABLE, folder)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        die_with_this_thread(&mut command);
        let mut child = command.spawn()?;
        let process = Self {
            pid: Pid::from_child(&child),
            exit: None,
        };

        Ok((process, Pipes::take(&mut child)?))
    }

    /// Collects every child that has ended, and says how the process ended once
    /// it has.
    pub fn reap(&mut self) -> Option<Exit> {
        while let Ok(Some((pid, status))) = rustix::process::wait(WaitOptions::NOHANG) {
            if pid != self.pid {
                continue;
            }

            let code = status.exit_status().map(Exit::Code);
            self.exit = code.or_else(|| status.terminating_signal().map(Exit::Signal));
        }

        self.exit
    }
}

impl Pipes {
    fn take(child: &mut Child) -> io::Result<Self> {
        let missing = || io::Error::other("the process has no pipes");
        let input = child.stdin.take().ok_or_else(missing)?;
        let output = child.stdout.take().ok_or_else(missing)?;
        let errors = child.stderr.take().ok_or_else(missing)?;

        Ok(Self {
            input: pipe::Sender::from_owned_fd(OwnedFd::from(input))?,
            output: pipe::Receiver::from_owned_fd(OwnedFd::from(output))?,
            errors: pipe::Receiver::from_owned_fd(OwnedFd::from(errors))?,
        })
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn die_with_this_thread(command: &mut Command) {
    use rustix::process::{Signal, getpid, getppid, set_parent_process_death_signal};

    let keeper = getpid();

    // SAFETY: the closure makes three system calls and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            set_parent_process_death_signal(Some(Signal::KILL))?;
            if getppid() != Some(keeper) {
                return Err(io::ErrorKind::BrokenPipe.into());
            }

            Ok(())
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn die_with_this_thread(_command: &mut Command) {}

/// Writes recorded lines to the process until it stops reading.
pub(crate) async fn write_input(
    mut input: pipe::Sender,
    mut lines: mpsc::UnboundedReceiver<StoredBody>,
) -> io::Result<()> {
    while let Some(line) = lines.recv().await {
        let mut line = spawn_blocking(move || line.read()).await??;
        line.push(b'\n');
        input.write_all(&line).await?;
    }

    Ok(())
}

pub(crate) struct LineTooLong;

/// Records what the process writes, until it closes its output, `gone` says
/// that nobody is left to write more, or the journal fails.
pub(crate) async fn record_output(
    mut output: pipe::Receiver,
    journal: Journal,
    gone: watch::Receiver<bool>,
) -> Result<(), LineTooLong> {
    let mut lines = LineSplitter::default();
    let mut chunk = vec![0; READ_BYTES];
    while let Some(read) = read_until_gone(&mut output, &mut chunk, gone.clone()).await {
        let complete = lines.split(&chunk[..read]);
        let complete_lengths = complete.iter().map(|(_, line)| line.len());
        let longest = complete_lengths.max().unwrap_or(0);
        if longest.max(lines.unfinished.len()) > MAX_LINE_BYTES {
            return Err(LineTooLong);
        }

        if !complete.is_empty() && journal.append(complete).await.is_err() {
            return Ok(());
        }
    }

    if !lines.unfinished.is_empty() {
        let kind = EntryKind::Output { complete: false };
        let _ = journal.append(vec![(kind, lines.unfinished)]).await;
    }

    Ok(())
}

#[derive(Default)]
struct LineSplitter {
    unfinished: Vec<u8>,
}

impl LineSplitter {
    fn split(&mut self, mut chunk: &[u8]) -> Vec<(EntryKind, Vec<u8>)> {
        let mut complete = Vec::new();
        while let Ok(1..) = chunk.read_until(b'\n', &mut self.unfinished) {
            if self.unfinished.last() != Some(&b'\n') {
                break;
            }

            self.unfinished.pop();
            let line = std::mem::take(&mut self.unfinished);
            complete.push((EntryKind::Output { complete: true }, line));
        }

        complete
    }
}

/// Keeps the end of standard error.
pub(crate) async fn keep_errors(
    mut errors: pipe::Receiver,
    kept: watch::Sender<VecDeque<u8>>,
    gone: watch::Receiver<bool>,
) {
    let mut chunk = vec![0; READ_BYTES];
    while let Some(read) = read_until_gone(&mut errors, &mut chunk, gone.clone()).await {
        kept.send_modify(|kept| {
            kept.extend(&chunk[..read]);
            kept.drain(..kept.len().saturating_sub(KEPT_ERROR_BYTES));
        });
    }
}

async fn read_until_gone(
    pipe: &mut pipe::Receiver,
    chunk: &mut [u8],
    mut gone: watch::Receiver<bool>,
) -> Option<usize> {
    let read = tokio::select! {
        biased;
        read = pipe.read(chunk) => read.ok(),
        _ = gone.wait_for(|gone| *gone) => rustix::io::read(&*pipe, chunk).ok(),
    };

    read.filter(|read| *read > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_across_reads_keep_every_byte() {
        let mut splitter = LineSplitter::default();
        let mut lines = splitter.split(b"one\r\n\n\xfft");
        lines.extend(splitter.split(b"wo\nrest"));

        let bodies: Vec<&[u8]> = lines.iter().map(|(_, body)| body.as_slice()).collect();
        assert_eq!(bodies, [b"one\r".as_slice(), b"", b"\xfftwo"]);
        assert_eq!(splitter.unfinished, b"rest");
    }
}

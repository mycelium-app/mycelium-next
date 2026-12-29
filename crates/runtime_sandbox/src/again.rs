//! A chat that sees more than its folder names much of the machine to `nono`, which
//! does not start if any of that is gone before it is opened. Then the chat is
//! started again from the beginning.

use std::{
    fs,
    io::{self, IsTerminal, Write},
    path::PathBuf,
    process::{Command as StdCommand, ExitStatus, Stdio},
};

use anyhow::Context;
use rustix::process::{Pid, Signal, kill_process};
use tokio::{
    io::AsyncReadExt,
    process::{ChildStderr, Command},
    signal::unix::{SignalKind, signal},
};

use crate::{namespace::NOT_IN_PLACE, profile::PrivateFolders};

const MOST_STARTS: usize = 10;

/// Returns how the first start ended whose agent ran, or that failed for another
/// reason. The errors of the starts before it are left out, except in a terminal.
pub fn run(private: &PrivateFolders, start: StdCommand) -> anyhow::Result<ExitStatus> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(start_until_it_runs(private, start.into()))
}

async fn start_until_it_runs(
    private: &PrivateFolders,
    mut start: Command,
) -> anyhow::Result<ExitStatus> {
    // `nono` gives the agent a terminal only if its own errors go to one.
    if !io::stderr().is_terminal() {
        start.stderr(Stdio::piped());
    }

    let mut asked_to_end = signal(SignalKind::terminate())?;
    // A terminal sends these to `nono` as well, which passes them on.
    let _not_for_us = [
        signal(SignalKind::interrupt())?,
        signal(SignalKind::hangup())?,
        signal(SignalKind::quit())?,
    ];
    let mut was_asked = false;
    let mut starts = 0;
    loop {
        starts += 1;
        for left in [&private.started, &private.found] {
            match fs::remove_file(left) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                _ => {}
            }
        }

        let mut child = start.spawn().context("cannot start the sandbox")?;
        let process = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        let mut errors = Errors {
            source: child.stderr.take(),
            held: Vec::new(),
        };
        let status = loop {
            tokio::select! {
                status = child.wait() => break status?,
                () = errors.read(), if errors.source.is_some() => {
                    if has_started(private) {
                        errors.show();
                    }
                }
                _ = asked_to_end.recv() => {
                    was_asked = true;
                    if let Some(process) = process {
                        let _ = kill_process(process, Signal::TERM);
                    }
                }
            }
        };

        let took_too_long = status.code() == Some(NOT_IN_PLACE);
        let is_last = was_asked || took_too_long || has_started(private) || starts == MOST_STARTS;
        if is_last || !is_something_gone(private)? {
            errors.read_what_is_left();
            errors.show();
            return Ok(status);
        }
    }
}

/// What a start prints as errors, held back until it is known that it counts.
struct Errors {
    source: Option<ChildStderr>,
    held: Vec<u8>,
}

impl Errors {
    async fn read(&mut self) {
        let Some(source) = &mut self.source else {
            return;
        };
        if !matches!(source.read_buf(&mut self.held).await, Ok(1..)) {
            self.source = None;
        }
    }

    /// Takes what a pipe can hold, and does not wait for programs that the agent left
    /// running.
    fn read_what_is_left(&mut self) {
        let Some(source) = &self.source else {
            return;
        };
        let mut left = vec![0; 65536];
        let length = rustix::io::read(source, left.as_mut_slice()).unwrap_or(0);
        self.held.extend_from_slice(&left[..length]);
    }

    /// If nobody reads them any more, the agent finds that out too.
    fn show(&mut self) {
        if io::stderr().write_all(&self.held).is_err() {
            self.source = None;
        }

        self.held.clear();
    }
}

fn has_started(private: &PrivateFolders) -> bool {
    fs::metadata(&private.started).is_ok_and(|file| file.len() > 0)
}

fn is_something_gone(private: &PrivateFolders) -> anyhow::Result<bool> {
    let found = match fs::read(&private.found) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        found => found?,
    };
    let found: Vec<PathBuf> = serde_json::from_slice(&found)?;
    let is_gone = |path: &PathBuf| {
        path.symlink_metadata()
            .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
    };

    Ok(found.iter().any(is_gone))
}

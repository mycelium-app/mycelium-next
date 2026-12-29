//! Whether a login can be read on this machine now. Nothing here shows a token,
//! or what a program wrote.

use std::{
    env,
    fs::File,
    io::{self, Read, Seek},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use rustix::{
    fs::{MemfdFlags, memfd_create},
    process::{Pid, Signal, kill_process_group},
};
use thiserror::Error;
use tokio::{process::Command, time::timeout};

use crate::{
    given,
    settings::{Login, LoginSource},
};

const SECONDS: u64 = 10;

/// Each says what the person can do.
#[derive(Debug, Error)]
pub enum Unreadable {
    #[error("No SSH key agent is running for Runtime. Start one and set SSH_AUTH_SOCK for Runtime")]
    KeyAgent,
    #[error("The file {0} is empty or cannot be opened. Sign in with the command first")]
    File(String),
    #[error("The variable {0} is empty or not set for Runtime. Set it and start Runtime again")]
    Variable(String),
    #[error(
        "The program did not print a token within {SECONDS} seconds. Run it yourself to see why"
    )]
    TimedOut,
    #[error("The program that prints the token failed. Run it yourself to see why")]
    Failed,
    #[error("The program ran but printed no token. Sign in with the command first")]
    Nothing,
}

pub fn check(login: &Login) -> Result<(), Unreadable> {
    let Login::Token(login) = login else {
        return key_agent().map(|_| ()).ok_or(Unreadable::KeyAgent);
    };

    match &login.source {
        LoginSource::File(path) => {
            let found = File::open(path).and_then(|file| file.metadata());
            if !found.is_ok_and(|found| found.is_file() && found.len() > 0) {
                return Err(Unreadable::File(path.display().to_string()));
            }
        }
        LoginSource::Variable(name) => {
            if env::var_os(name).is_none_or(|value| value.is_empty()) {
                return Err(Unreadable::Variable(name.clone()));
            }
        }
        LoginSource::Command(line) => {
            // In memory, and not a pipe that a program left behind could hold open.
            let written = memfd_create("login", MemfdFlags::CLOEXEC);
            let mut written = File::from(written.map_err(|_| Unreadable::Failed)?);
            let output = written.try_clone().map_err(|_| Unreadable::Failed)?;
            let status = run(line, output).map_err(|_| Unreadable::Failed)?;
            let Some(status) = status else {
                return Err(Unreadable::TimedOut);
            };

            if !status.success() {
                return Err(Unreadable::Failed);
            }

            let mut token = Vec::new();
            let read = written
                .rewind()
                .and_then(|()| written.read_to_end(&mut token));
            if read.is_err() || token.trim_ascii().is_empty() {
                return Err(Unreadable::Nothing);
            }
        }
    }

    Ok(())
}

/// Returns `None` if the program took too long. It is then ended with all that it
/// started, except what left its process group.
fn run(line: &[String], output: File) -> io::Result<Option<ExitStatus>> {
    let (program, arguments) = line.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let mut command = Command::new(program);
        given::keep_from(command.as_std_mut());
        let mut child = command
            .args(arguments)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(output)
            .stderr(Stdio::null())
            .spawn()?;
        let group = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        if let Ok(status) = timeout(Duration::from_secs(SECONDS), child.wait()).await {
            return status.map(Some);
        }

        if let Some(group) = group {
            let _ = kill_process_group(group, Signal::KILL);
        }

        child.wait().await?;

        Ok(None)
    })
}

pub fn key_agent() -> Option<String> {
    env::var("SSH_AUTH_SOCK").ok()
}

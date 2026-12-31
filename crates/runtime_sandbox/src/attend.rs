//! Stays with a program that it started, and takes in what that leaves behind.

use std::{
    os::unix::process::{CommandExt, ExitStatusExt},
    pin::pin,
    process::{Command, ExitStatus},
};

use anyhow::Context;
use rustix::{
    io::Errno,
    process::{
        Pid, Signal, WaitOptions, getpid, kill_process, set_child_subreaper,
        set_parent_process_death_signal, wait,
    },
};
use tokio::signal::unix::{SignalKind, signal};

/// Passes a request to end on to `program`, which ends with this process. What its
/// programs leave running stays below this process, which could not look into it
/// otherwise.
#[allow(unsafe_code)]
pub fn attend(mut program: Command) -> anyhow::Result<ExitStatus> {
    set_child_subreaper(Some(getpid()))?;
    // SAFETY: this makes only one system call, which is allowed between a fork and a
    // program.
    unsafe {
        program.pre_exec(|| Ok(set_parent_process_death_signal(Some(Signal::KILL))?));
    }

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let mut asked_to_end = signal(SignalKind::terminate())?;
        // A terminal sends these to the program as well.
        let _not_for_us = [
            signal(SignalKind::interrupt())?,
            signal(SignalKind::hangup())?,
            signal(SignalKind::quit())?,
        ];
        let program = program.spawn()?;
        let program = Pid::from_child(&program);
        let mut end = pin!(end_of(program));
        loop {
            tokio::select! {
                status = &mut end => return status,
                _ = asked_to_end.recv() => {
                    let _ = kill_process(program, Signal::TERM);
                }
            }
        }
    })
}

/// How `program`, a child of this process, ended. It takes in every other child that ends
/// before, so nothing else may wait for one.
pub async fn end_of(program: Pid) -> anyhow::Result<ExitStatus> {
    let mut one_ended = signal(SignalKind::child())?;
    loop {
        loop {
            match wait(WaitOptions::NOHANG) {
                Ok(Some((ended, status))) if ended == program => {
                    return Ok(ExitStatus::from_raw(status.as_raw()));
                }
                Ok(Some(_)) | Err(Errno::INTR) => {}
                Ok(None) => break,
                Err(error) => return Err(error).context("the program is not there any more"),
            }
        }

        one_ended.recv().await;
    }
}

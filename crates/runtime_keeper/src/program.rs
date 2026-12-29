//! The `runtime_keeper` program.

use std::{ffi::OsString, process::ExitCode};

use crate::{guard, hold};

pub(crate) const HOLD: &str = "hold";
pub(crate) const START: &str = "start";

/// Runs the program with its arguments, without the program name.
///
/// The only command for callers is `start`, which reads what to do from
/// standard input, so one fixed command line covers every use.
pub fn run(arguments: impl IntoIterator<Item = OsString>) -> ExitCode {
    let arguments: Vec<OsString> = arguments.into_iter().collect();
    match arguments.as_slice() {
        [command] if command == START => guard::run(),
        [command] if command == HOLD => hold::run(),
        _ => {
            eprintln!("runtime_keeper is started by Mycelium Runtime. Usage: runtime_keeper start");
            ExitCode::from(2)
        }
    }
}

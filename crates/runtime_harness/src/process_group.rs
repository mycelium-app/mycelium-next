//! Ends a program with everything it started.

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::Child;

/// The group of a program that was started as the first of its own. When this is
/// dropped, all that is left of the group is killed. Drop it as soon as the first program
/// has ended, because its number can go to another program later.
pub(crate) struct ProcessGroup(Option<Pid>);

impl ProcessGroup {
    pub(crate) fn of(process: &Child) -> Self {
        let id = process.id();
        Self(id.and_then(|id| Pid::from_raw(id.cast_signed())))
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = kill_process_group(group, Signal::KILL);
        }
    }
}

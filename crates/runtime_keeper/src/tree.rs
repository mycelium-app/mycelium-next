#[cfg(not(target_os = "linux"))]
use rustix::process::kill_process_group;
#[cfg(target_os = "linux")]
use rustix::process::pidfd_send_signal;
use rustix::process::{Pid, Signal};

#[cfg(target_os = "linux")]
type Paused = linux::Member;
#[cfg(not(target_os = "linux"))]
type Paused = Pid;

/// Everything a process started, however deep, as far as the system lets us
/// see it. On Linux that includes processes that left the group. Elsewhere it
/// is the process group.
pub(crate) struct Tree {
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    group: Option<Pid>,
    paused: Vec<Paused>,
}

impl Tree {
    pub fn new(group: Option<Pid>) -> Self {
        Self {
            group,
            paused: Vec::new(),
        }
    }
}

#[cfg(target_os = "linux")]
impl Tree {
    /// Signals everything, and says whether anything was there. Processes of
    /// another user do not count, because nothing here can end them.
    pub fn signal(&self, signal: Signal) -> bool {
        let ours = rustix::process::getpid().as_raw_nonzero().get();
        let mut found = false;
        for member in linux::descendants(ours) {
            let reached = member
                .handle()
                .is_some_and(|process| pidfd_send_signal(process, signal).is_ok());
            let waits_for_another_parent = member.state == 'Z' && member.parent != ours;
            found |= reached && !waits_for_another_parent;
        }

        found
    }

    /// Pauses what still runs, and says whether anything did.
    pub fn pause_running(&mut self) -> bool {
        let ours = rustix::process::getpid().as_raw_nonzero().get();
        let mut found = false;
        for member in linux::descendants(ours) {
            if matches!(member.state, 'T' | 't' | 'Z' | 'X') {
                continue;
            }

            let reached = member
                .handle()
                .is_some_and(|process| pidfd_send_signal(process, Signal::STOP).is_ok());
            found |= reached;
            if reached && !self.paused.iter().any(|paused| paused.is_same_as(&member)) {
                self.paused.push(member);
            }
        }

        found
    }

    /// Resumes only what [`Tree::pause_running`] paused.
    pub fn resume(&mut self) {
        for process in self.paused.drain(..).filter_map(|member| member.handle()) {
            let _ = pidfd_send_signal(process, Signal::CONT);
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Tree {
    pub fn signal(&self, signal: Signal) -> bool {
        self.group
            .is_some_and(|group| kill_process_group(group, signal).is_ok())
    }

    pub fn pause_running(&mut self) -> bool {
        if self.paused.is_empty() && self.signal(Signal::STOP) {
            self.paused.extend(self.group);
        }

        false
    }

    pub fn resume(&mut self) {
        self.paused.clear();
        self.signal(Signal::CONT);
    }
}

/// Kills what an earlier process of the same folder left running. Only Linux
/// can tell which those are.
#[cfg(target_os = "linux")]
pub(crate) fn kill_marked(name: &str, value: &std::ffi::OsStr) -> bool {
    linux::kill_marked(name, value)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn kill_marked(_name: &str, _value: &std::ffi::OsStr) -> bool {
    false
}

#[cfg(target_os = "linux")]
pub(crate) fn kill_group(_group: Option<Pid>) {}

#[cfg(not(target_os = "linux"))]
pub(crate) fn kill_group(group: Option<Pid>) {
    if let Some(group) = group {
        let _ = kill_process_group(group, Signal::KILL);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        fs,
        os::{fd::OwnedFd, unix::ffi::OsStrExt},
    };

    use rustix::process::{
        Pid, PidfdFlags, Signal, getpid, getppid, pidfd_open, pidfd_send_signal,
    };

    /// The parent is field 4 of `/proc/<pid>/stat` and the start time field 22.
    const FIELDS_FROM_PARENT_TO_START: usize = 17;

    pub struct Member {
        pub pid: Pid,
        pub parent: i32,
        pub state: char,
        started: u64,
    }

    impl Member {
        /// A handle on this very process, or nothing when it is gone and its ID
        /// may belong to another one.
        pub fn handle(&self) -> Option<OwnedFd> {
            let process = pidfd_open(self.pid, PidfdFlags::empty()).ok()?;
            let now = read_member(self.pid)?;

            self.is_same_as(&now).then_some(process)
        }

        pub fn is_same_as(&self, other: &Self) -> bool {
            self.pid == other.pid && self.started == other.started
        }
    }

    pub fn descendants(root: i32) -> Vec<Member> {
        let mut children: BTreeMap<i32, Vec<Member>> = BTreeMap::new();
        for pid in all() {
            if let Some(member) = read_member(pid) {
                children.entry(member.parent).or_default().push(member);
            }
        }

        let mut found = Vec::new();
        let mut parents = vec![root];
        while let Some(parent) = parents.pop() {
            for member in children.remove(&parent).unwrap_or_default() {
                parents.push(member.pid.as_raw_nonzero().get());
                found.push(member);
            }
        }

        found
    }

    pub fn kill_marked(name: &str, value: &OsStr) -> bool {
        let marker = [name.as_bytes(), b"=", value.as_bytes()].concat();
        let mut found = false;
        for pid in all() {
            if pid == getpid() || Some(pid) == getppid() {
                continue;
            }

            let Ok(process) = pidfd_open(pid, PidfdFlags::empty()) else {
                continue;
            };
            let environment = fs::read(format!("/proc/{}/environ", pid.as_raw_nonzero()));
            let marked = environment
                .unwrap_or_default()
                .split(|byte| *byte == 0)
                .any(|variable| variable == marker);
            found |= marked && pidfd_send_signal(process, Signal::KILL).is_ok();
        }

        found
    }

    fn all() -> impl Iterator<Item = Pid> {
        fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| Pid::from_raw(entry.file_name().to_str()?.parse().ok()?))
    }

    fn read_member(pid: Pid) -> Option<Member> {
        let stat = fs::read(format!("/proc/{}/stat", pid.as_raw_nonzero())).ok()?;
        let stat = String::from_utf8_lossy(&stat);
        let (_, after_name) = stat.rsplit_once(')')?;
        let mut fields = after_name.split_whitespace();
        let state = fields.next()?.chars().next()?;
        let parent = fields.next()?.parse().ok()?;
        let started = fields.nth(FIELDS_FROM_PARENT_TO_START)?.parse().ok()?;

        Some(Member {
            pid,
            parent,
            state,
            started,
        })
    }
}

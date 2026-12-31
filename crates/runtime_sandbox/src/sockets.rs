//! What a sandboxed program may do with sockets, beyond what `nono` can enforce.
//!
//! The kernel reads an address after anybody else could check it, and the program can
//! swap the address, its path or the socket itself in between. So no program connects,
//! binds or listens itself. The [`supervisor`] outside takes a copy of each such call,
//! and the [`helper`] inside carries it out under the same rules as the program.

mod filter;
pub mod helper;
mod identity;
mod message;
pub mod supervisor;

use std::{
    fs,
    io::{self, Read},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
};

use anyhow::{Context, bail};
use rustix::{
    fs::{CWD, Mode, OFlags, openat},
    net::{AddressFamily, SocketFlags, SocketType, socketpair},
};
use serde::{Deserialize, Serialize};

/// Linux 6.7, the first that limits TCP to some ports.
const LANDLOCK_WITH_PORTS: libc::c_long = 4;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rules {
    pub unix: Unix,
    pub tcp: Tcp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Unix {
    Refused,
    /// The program reaches the sockets that it or a program beside it in this sandbox
    /// made, and those at or below `reachable`.
    Own {
        reachable: Vec<PathBuf>,
    },
    /// `nono` looks at the paths.
    ByNono,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Tcp {
    /// Everything is open, or `nono` looks at the addresses.
    NotHere,
    /// No network socket at all.
    Refused,
    /// Only this machine, and no other kind of network socket. Landlock limits the ports.
    ThisMachine {
        /// Where the program may wait for connections. `None` is anywhere.
        listens: Option<Vec<u16>>,
    },
}

impl Rules {
    fn need_a_supervisor(&self) -> bool {
        matches!(self.unix, Unix::Own { .. }) || matches!(self.tcp, Tcp::ThisMachine { .. })
    }

    /// Holds from here on for this process and all that it starts. `supervisor` is where
    /// the supervisor of this sandbox waits.
    pub fn enforce(&self, supervisor: Option<&Path>) -> anyhow::Result<()> {
        if !self.need_a_supervisor() {
            return filter::refuse(self);
        }

        let supervisor = supervisor.context("nobody looks after the sockets of this sandbox")?;
        let (_folder, place) = beside(supervisor)?;
        let mut supervisor = UnixStream::connect(place)?;
        let channel = self.start_helper()?;
        let calls = filter::catch_calls()?;
        filter::refuse(self)?;
        message::send(&supervisor, &(), &[calls.as_fd(), channel.as_fd()])?;
        drop((calls, channel));
        let mut is_ready = [0];
        supervisor
            .read_exact(&mut is_ready)
            .context("the supervisor of the sockets did not start")
    }

    fn start_helper(&self) -> anyhow::Result<OwnedFd> {
        let (channel, of_the_helper) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        // It returns once the helper is no child of the program that starts here.
        let started = Command::new("/proc/self/exe")
            .arg("socket-helper")
            .arg(serde_json::to_string(self)?)
            .env_clear()
            .stdin(of_the_helper)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if !started.success() {
            bail!("the helper for sockets did not start");
        }

        Ok(channel)
    }
}

/// Another path to `place` that is short enough for the address of a socket. It works in
/// this process, while the folder is held.
fn beside(place: &Path) -> io::Result<(OwnedFd, PathBuf)> {
    let (Some(folder), Some(name)) = (place.parent(), place.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let folder = openat(CWD, folder, flags, Mode::empty())?;
    let short = Path::new("/proc/self/fd").join(folder.as_raw_fd().to_string());

    Ok((folder, short.join(name)))
}

/// Whether this machine lets a supervisor take over calls. Where it does not, `nono`
/// looks at the addresses.
pub fn can_be_supervised() -> bool {
    may_look_into_children() && landlock_version() >= LANDLOCK_WITH_PORTS && {
        // A filter stays with the thread that sets it, and ends with it.
        let tried = thread::Builder::new().spawn(filter::try_to_catch_calls);
        tried.is_ok_and(|tried| tried.join().is_ok_and(|tried| tried.is_ok()))
    }
}

fn may_look_into_children() -> bool {
    match fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope") {
        Ok(scope) => matches!(scope.trim(), "0" | "1"),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

#[allow(unsafe_code)]
fn landlock_version() -> libc::c_long {
    const ASK_FOR_THE_VERSION: libc::c_uint = 1;

    // SAFETY: with this flag the call takes no pointer and only returns a number.
    unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0_usize,
            ASK_FOR_THE_VERSION,
        )
    }
}

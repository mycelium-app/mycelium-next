//! The last step before the agent. It runs inside the finished sandbox, where
//! nobody outside can trick it any more, and then becomes the agent.

use std::{
    env,
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, bail};
use landlock::{
    ABI, Access, AccessFs, PathBeneath, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
};
use rustix::{
    fs::{CWD, FileType, Mode, OFlags, ResolveFlags, fstat, openat2},
    io::{FdFlags, fcntl_setfd},
    process::{
        Resource, Rlimit, Signal, fchdir, getrlimit, set_parent_process_death_signal, setrlimit,
        umask,
    },
};
use serde::{Deserialize, Serialize};

use crate::{files::SYSTEM_ROOTS, given, namespace::on_request_to_end, sockets, stand_in::Call};

/// More of the system that `nono` opens in part.
const OTHER_ROOTS: [&str; 14] = [
    "/dev/console",
    "/dev/full",
    "/dev/null",
    "/dev/ptmx",
    "/dev/pts",
    "/dev/random",
    "/dev/tty",
    "/dev/urandom",
    "/dev/zero",
    "/proc",
    "/run/current-system",
    "/run/systemd",
    "/var/cache",
    "/var/lib/ca-certificates",
];

const GIT_AUTHORITIES: &str = "GIT_SSL_CAINFO";

#[derive(Serialize, Deserialize)]
pub struct Guard {
    /// Where the program starts. Without one, its caller says where.
    pub folder: Option<PathBuf>,
    /// What the program is told that it is called. Some act by their name.
    pub name: Option<PathBuf>,
    /// Comes first on the path. `nono` does not let a profile set that.
    pub stand_ins: Option<PathBuf>,
    /// All that may be open, apart from the system. None of these is a link.
    pub read: Vec<PathBuf>,
    pub change: Vec<PathBuf>,
    pub sockets: sockets::Rules,
    /// How many files the program may open until it asks for more. `None` is no limit.
    pub open_files: Option<u64>,
    /// Gets a byte once `nono` has done its part. Closed to the program.
    pub started: Option<PathBuf>,
    /// The chat's desktop. The program gets a connection, because it cannot make one.
    pub display: Option<PathBuf>,
    pub git_certificates: Option<GitCertificates>,
}

/// Git looks only at `GIT_SSL_CAINFO` where that is set, whatever its settings say.
#[derive(Serialize, Deserialize)]
pub struct GitCertificates {
    pub more: String,
    /// Gets those that `GIT_SSL_CAINFO` names, and `more`.
    pub all: PathBuf,
}

impl Guard {
    /// `call` is a file with more arguments, a folder and variables. `supervisor` is where
    /// somebody waits to look after the program's sockets.
    pub fn run(
        self,
        call: Option<&Path>,
        supervisor: Option<&Path>,
        command: &[OsString],
    ) -> anyhow::Result<()> {
        // `nono` does this only where it looks at the addresses itself.
        set_parent_process_death_signal(Some(Signal::KILL))?;
        // `bubblewrap` ignores them, and what it starts would do the same.
        on_request_to_end(libc::SIG_DFL)?;
        if let Some(started) = &self.started {
            let mut started = OpenOptions::new().append(true).open(started)?;
            started.write_all(b"1")?;
        }

        if let Some(folder) = &self.folder {
            let opened = open_itself(folder, OFlags::empty())
                .with_context(|| format!("{} was replaced during the start", folder.display()))?;
            fchdir(opened)?;
        }

        let screen = self.display.as_ref().map(UnixStream::connect);
        // The desktop can have ended by now, and the program then starts without one.
        let screen = screen.and_then(Result::ok);
        self.close_the_rest().context("cannot close the machine")?;
        keep_descriptors_from_the_program().context("cannot close what is open")?;
        self.sockets
            .enforce(supervisor)
            .context("cannot close the machine's sockets")?;
        let open_files = Rlimit {
            current: self.open_files,
            ..getrlimit(Resource::Nofile)
        };
        setrlimit(Resource::Nofile, open_files).context("cannot limit the open files")?;

        let (program, arguments) = command.split_first().context("there is no command")?;
        let mut command = Command::new(program);
        command.args(arguments);
        if let Some(name) = &self.name {
            command.arg0(name);
        }

        let given = given::variables();
        given::keep_from(&mut command);
        command.envs(&given);
        if let Some(certificates) = &self.git_certificates
            && let Some(told) = env::var_os(GIT_AUTHORITIES)
        {
            let told = fs::read_to_string(&told)
                .with_context(|| format!("cannot read {}", Path::new(&told).display()))?;
            fs::write(&certificates.all, format!("{told}\n{}", certificates.more))?;
            command.env(GIT_AUTHORITIES, &certificates.all);
        }

        if let (Some(display), Some(screen)) = (&self.display, &screen) {
            fcntl_setfd(screen, FdFlags::empty())?;
            command
                .env("WAYLAND_DISPLAY", display)
                .env("WAYLAND_SOCKET", screen.as_raw_fd().to_string());
        }

        if let Some(call) = call {
            let call: Call = serde_json::from_slice(&fs::read(call)?)?;
            command.args(call.arguments).envs(call.environment);
            umask(Mode::from_bits_truncate(call.umask));
            env::set_current_dir(&call.folder)
                .with_context(|| format!("its rule does not open {}", call.folder.display()))?;
        }

        let path = given.get("PATH").cloned().or_else(|| env::var_os("PATH"));
        let error = command.env("PATH", self.open_path(path)?).exec();

        Err(error).with_context(|| format!("cannot start {}", program.display()))
    }

    /// A shell stops at a program that it finds and may not start, even if the
    /// system has another one of that name.
    fn open_path(&self, path: Option<OsString>) -> anyhow::Result<OsString> {
        let path = path.unwrap_or_default();
        let folders = self
            .stand_ins
            .iter()
            .cloned()
            .chain(env::split_paths(&path));
        let open = folders.filter(|folder| File::open(folder).is_ok());

        Ok(env::join_paths(open)?)
    }

    /// `nono` follows a path again after we checked it, so an agent could swap a
    /// folder for a link in between. These rules hold for what is open here, and
    /// the agent gets only what both allow.
    fn close_the_rest(&self) -> anyhow::Result<()> {
        let abi = ABI::V3;
        let all = AccessFs::from_all(abi);
        let of_a_file = AccessFs::from_file(abi);
        let system = SYSTEM_ROOTS.iter().chain(&OTHER_ROOTS);
        let changed = self.change.iter().map(PathBuf::as_path);
        let changed = system.map(Path::new).chain(changed);
        let read = self.read.iter().map(PathBuf::as_path);
        let paths = changed
            .map(|path| (path, all))
            .chain(read.map(|path| (path, AccessFs::from_read(abi))));
        let mut rules = Ruleset::default().handle_access(all)?.create()?;
        for (path, access) in paths {
            // Something that is gone, or a link by now, stays closed.
            let Ok(opened) = open_itself(path, OFlags::empty()) else {
                continue;
            };
            let access = if FileType::from_raw_mode(fstat(&opened)?.st_mode).is_dir() {
                access
            } else {
                access & of_a_file
            };
            rules = rules.add_rule(PathBeneath::new(opened, access))?;
        }

        if rules.restrict_self()?.ruleset == RulesetStatus::NotEnforced {
            bail!("this machine has no Landlock");
        }

        Ok(())
    }
}

/// `nono` leaves a socket open on which a program can ask for any file.
#[allow(unsafe_code)]
fn keep_descriptors_from_the_program() -> io::Result<()> {
    let first = libc::STDERR_FILENO + 1;

    // SAFETY: the call takes no pointer, and closes nothing before the program starts.
    let result = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            first,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

/// Fails if any part of `path` is a link.
pub fn open_itself(path: &Path, also: OFlags) -> rustix::io::Result<OwnedFd> {
    let flags = OFlags::PATH | OFlags::CLOEXEC | also;

    openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)
}

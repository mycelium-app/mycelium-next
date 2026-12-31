//! Around the agent's `nono`, with `bubblewrap`: the agent sees no process but its own,
//! and the times and permissions of what it may not change stay as they are.
//!
//! `bubblewrap` follows paths, and another chat could swap a folder on one for a link
//! while it does. So it waits after its last mount, and starts nothing until each folder
//! is known, from outside, to be where it belongs.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, PipeReader, PipeWriter, Write},
    iter::successors,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command as StdCommand, ExitStatus},
    time::Duration,
};

use anyhow::{Context, bail};
use rustix::{
    fs::{AtFlags, Mode, OFlags, ResolveFlags, Statx, StatxAttributes, StatxFlags, openat2, statx},
    io::{Errno, FdFlags, fcntl_setfd},
    process::{Pid, Signal, kill_process},
};
use tokio::{
    process::Command,
    signal::unix::{SignalKind, signal},
    time::{Instant, MissedTickBehavior, interval},
};

use crate::{
    control_group::ControlGroup,
    files::{Mount, mounts},
    guard::open_itself,
    profile::{Open, PrivateFolders, RUNTIME_FOLDER_VARIABLE},
    settings::{Files, Settings},
};

const OWN_MOUNTS: &str = "/proc/self/mountinfo";
const TIME_TO_MOUNT: Duration = Duration::from_secs(60);
/// The exit code if that was not enough. It says nothing about the machine: it may be
/// busy, or another chat moved a folder.
pub const NOT_IN_PLACE: i32 = 75;
/// How long a request to end waits for an agent that ignores it, once `nono` runs it.
const TIME_TO_LISTEN: Duration = Duration::from_secs(2);
const TIME_BETWEEN_LOOKS: Duration = Duration::from_millis(5);
/// Where `nono` leaves a link to the socket of an agent's terminal. It stays open to
/// changes in the namespace, and is short enough for the address of a socket.
const FOLDER_FOR_TERMINALS: &str = "/dev/shm";

pub struct Around {
    command: StdCommand,
    /// What gets a mount of its own, opened before anything follows its path.
    places: Vec<(PathBuf, OwnedFd)>,
    /// `bubblewrap` starts nothing before it reads from here. It holds both ends, so
    /// that it waits for ever if this process ends.
    hold: (PipeReader, PipeWriter),
    limits: Option<ControlGroup>,
}

pub fn around(
    bubblewrap: &Path,
    settings: &Settings,
    private: &PrivateFolders,
    open: &Open,
    this_program: &Path,
    nono: &StdCommand,
) -> anyhow::Result<Around> {
    let policy = &settings.policy;
    let all_changes = policy.files == Files::WholeMachine && policy.change_files;
    let own = [private.nono.clone(), private.started.clone()];
    let mut changed: BTreeSet<PathBuf> = open.change.iter().cloned().chain(own).collect();
    let mut closed = BTreeSet::new();
    if all_changes {
        let programs = settings.programs.iter().chain([&settings.nono]);
        let programs = programs.map(PathBuf::as_path);
        let runtimes =
            programs.chain([bubblewrap, this_program, settings.private_folder.as_path()]);
        let runtimes = runtimes.filter_map(|path| path.canonicalize().ok());
        closed.extend(settings.hidden_folders.iter().cloned().chain(runtimes));
        changed.retain(|path| closed.iter().any(|closed| path.starts_with(closed)));
    }

    let mut places = Vec::new();
    for paths in [&mut closed, &mut changed] {
        // Something that is gone, or a link by now, stays closed.
        paths.retain(|path| match open_mounted(path) {
            Ok(opened) => {
                places.push((path.clone(), opened));
                true
            }
            Err(_) => false,
        });
    }

    let mut open = changed.iter();
    let is_open = open.any(|path| settings.folder.starts_with(path));
    if policy.change_files && !all_changes && !is_open {
        bail!(
            "{} was replaced during the start",
            settings.folder.display()
        );
    }

    let hold = io::pipe()?;
    fcntl_setfd(&hold.0, FdFlags::empty())?;
    fcntl_setfd(&hold.1, FdFlags::empty())?;
    let mut around = StdCommand::new(bubblewrap);
    let machine = if all_changes { "--bind" } else { "--ro-bind" };
    around
        .args([machine, "/", "/", "--dev-bind", "/dev", "/dev"])
        .args(mount_each("--ro-bind-try", &closed))
        .args(mount_each("--bind-try", &changed));
    let has_limits = policy.memory_megabytes.is_some() || policy.processes.is_some();
    let limits = if has_limits {
        ControlGroup::new().context("cannot make a control group for the chat")?
    } else {
        None
    };
    if let Some(ControlGroup { folder, place }) = &limits {
        places.push((place.clone(), open_mounted(folder)?));
        around.arg("--bind").args([folder, place]);
    }

    around
        .args(["--unshare-pid", "--proc", "/proc", "--die-with-parent"])
        .args(["--block-fd", &hold.0.as_raw_fd().to_string()])
        .arg("--")
        .arg(nono.get_program())
        .args(nono.get_args());
    if let Some(folder) = nono.get_current_dir() {
        around.current_dir(folder);
    }

    for (name, value) in nono.get_envs() {
        match value {
            Some(value) => around.env(name, value),
            None => around.env_remove(name),
        };
    }

    around.env(RUNTIME_FOLDER_VARIABLE, FOLDER_FOR_TERMINALS);
    Ok(Around {
        command: around,
        places,
        hold,
        limits,
    })
}

/// Opens it as a folder first: the machine then mounts one that it mounts when used.
fn open_mounted(path: &Path) -> rustix::io::Result<OwnedFd> {
    match open_itself(path, OFlags::DIRECTORY) {
        Err(Errno::NOTDIR) => open_itself(path, OFlags::empty()),
        opened => opened,
    }
}

fn mount_each<'a>(how: &'a str, paths: &'a BTreeSet<PathBuf>) -> impl Iterator<Item = &'a OsStr> {
    paths
        .iter()
        .flat_map(move |path| [OsStr::new(how), path.as_os_str(), path.as_os_str()])
}

/// Passes a request to end on to `nono`, which `bubblewrap` does not. The keeper of a
/// chat asks each of its programs, and `bubblewrap` would end the agent at once.
#[allow(unsafe_code)]
pub fn run(around: Around) -> anyhow::Result<ExitStatus> {
    let Around {
        mut command,
        places,
        hold: (waits, go),
        limits,
    } = around;
    // SAFETY: this only calls `signal`, which is allowed between a fork and a program.
    unsafe {
        command.pre_exec(|| on_request_to_end(libc::SIG_IGN));
    }

    let mut go = Some(go);
    let before = fs::read_to_string(OWN_MOUNTS)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;

    runtime.block_on(async {
        let mut asked_to_end = signal(SignalKind::terminate())?;
        let mut bubblewrap = Command::from(command).spawn()?;
        drop(waits);
        let process = bubblewrap
            .id()
            .and_then(|id| Pid::from_raw(id.cast_signed()));
        let process = process.context("it has no process")?;
        let last_look = Instant::now() + TIME_TO_MOUNT;
        let mut looks = interval(TIME_BETWEEN_LOOKS);
        looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut was_asked = false;
        let mut runs_since = None;
        loop {
            tokio::select! {
                status = bubblewrap.wait() => return Ok(status?),
                _ = asked_to_end.recv() => was_asked = true,
                now = looks.tick(), if go.is_some() || was_asked => {
                    if was_asked {
                        was_asked = !ask_to_end(process, go.is_some(), &mut runs_since);
                        continue;
                    }

                    let inside = first_child(process);
                    // Before all mounts are made, some of this cannot be read.
                    // The machine can have mounted or removed something since the start.
                    let outside = fs::read_to_string(OWN_MOUNTS)? + &before;
                    let is_ready = inside.is_some_and(|inside| {
                        are_in_place(inside, &places, &outside).unwrap_or(false)
                    });
                    if is_ready && let Some(mut go) = go.take() {
                        go.write_all(b"1")?;
                    } else if now > last_look {
                        ask_to_end(process, true, &mut runs_since);
                        bubblewrap.kill().await?;
                        eprintln!("Error: the folders of the chat are not where they belong");
                        drop(limits);
                        std::process::exit(NOT_IN_PLACE);
                    }
                }
            }
        }
    })
}

/// Whether `process` has a mount of its own for each of `places` that shows what was
/// opened there, and otherwise only mounts that are in `outside` too.
///
/// Folders can move at any time, so each place is opened once, and everything about it
/// is asked of what was opened. The mounts are read after that: by then all are made,
/// and a mount keeps its number wherever its folder goes.
fn are_in_place(process: Pid, places: &[(PathBuf, OwnedFd)], outside: &str) -> io::Result<bool> {
    let id = process.as_raw_nonzero();
    let root = File::open(format!("/proc/{id}/root"))?;
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    let resolve = ResolveFlags::NO_SYMLINKS | ResolveFlags::IN_ROOT;
    let outside = mounts(outside);
    let mut own = BTreeMap::new();
    for (place, opened) in places {
        let found = openat2(&root, place, flags, Mode::empty(), resolve)?;
        let (found, opened) = (facts(&found)?, facts(opened)?);
        let is_mount = found.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
        let was_mount = opened.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
        let below = was_mount.then(|| height(opened.stx_mnt_id, &outside));
        if !is_mount || !is_same(&found, &opened) || below == Some(0) {
            return Ok(false);
        }

        let known = own.insert(found.stx_mnt_id, below.unwrap_or(0));
        if known.is_some() {
            return Ok(false);
        }
    }

    let inside = fs::read_to_string(format!("/proc/{id}/mountinfo"))?;
    let inside = mounts(&inside);
    // `bubblewrap` copies the mounts of the machine that are below a folder. Such a copy
    // is not the mount that it was asked for, which would be on top.
    let are_on_top = own.iter().all(|(id, below)| height(*id, &inside) > *below);
    let is_known = |mount: &Mount<'_>| {
        outside.iter().any(|known| {
            (known.device, &known.root, &known.place) == (mount.device, &mount.root, &mount.place)
        })
    };

    // Its own `/proc` is mounted last, over whatever was there.
    let is_expected = |mount: &Mount<'_>| {
        own.contains_key(&mount.id) || mount.place.starts_with("/proc") || is_known(mount)
    };

    Ok(are_on_top && inside.iter().all(is_expected))
}

fn facts(opened: &OwnedFd) -> rustix::io::Result<Statx> {
    let wanted = StatxFlags::BASIC_STATS | StatxFlags::MNT_ID;

    statx(opened, "", AtFlags::EMPTY_PATH, wanted)
}

fn is_same(one: &Statx, other: &Statx) -> bool {
    let identity = |of: &Statx| (of.stx_dev_major, of.stx_dev_minor, of.stx_ino);

    identity(one) == identity(other)
}

/// How many mounts are on top of each other in one place, up to the one called `id`.
fn height(id: u64, all: &[Mount<'_>]) -> usize {
    let called = |id: u64| all.iter().find(|mount| mount.id == id);

    successors(called(id), |mount| {
        called(mount.parent).filter(|below| below.id != mount.id && below.place == mount.place)
    })
    .count()
}

/// `bubblewrap` starts the first process of the namespace, which starts `nono`. While it
/// waits, that first process is ended, because it would wait without its parent too.
/// Returns whether anybody could be asked: `nono` passes this on only shortly after it
/// has started the agent, which ignores it until the guard has run. An agent that still
/// ignores it some time after `runs_since`, which this sets, does so by its own choice.
fn ask_to_end(bubblewrap: Pid, waits: bool, runs_since: &mut Option<Instant>) -> bool {
    let first = first_child(bubblewrap);
    if waits {
        return first.is_some_and(|first| kill_process(first, Signal::KILL).is_ok());
    }

    let Some(nono) = first.and_then(first_child) else {
        return false;
    };
    let children = children(nono);
    if children.is_empty() || !has_request_to_end_in("SigCgt:", nono) {
        return false;
    }

    let runs_since = runs_since.get_or_insert_with(Instant::now);
    // `nono` can have started a helper as well, so all of them count.
    let ignores = |child: &Pid| has_request_to_end_in("SigIgn:", *child);
    if children.iter().any(ignores) && runs_since.elapsed() < TIME_TO_LISTEN {
        return false;
    }

    kill_process(nono, Signal::TERM).is_ok()
}

/// Whether a request to end is among the signals that `process` handles or ignores.
fn has_request_to_end_in(signals: &str, process: Pid) -> bool {
    let id = process.as_raw_nonzero();
    let status = fs::read_to_string(format!("/proc/{id}/status")).unwrap_or_default();
    let listed = status
        .lines()
        .find_map(|line| line.strip_prefix(signals))
        .and_then(|signals| u64::from_str_radix(signals.trim(), 16).ok());

    listed.unwrap_or(0) & (1 << (libc::SIGTERM - 1)) != 0
}

/// What this process, and each program that it becomes, does when asked to end.
#[allow(unsafe_code)]
pub fn on_request_to_end(action: libc::sighandler_t) -> io::Result<()> {
    // SAFETY: both actions that are used, the usual one and none, run no code.
    let before = unsafe { libc::signal(libc::SIGTERM, action) };
    if before == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

fn first_child(process: Pid) -> Option<Pid> {
    children(process).first().copied()
}

fn children(process: Pid) -> Vec<Pid> {
    let id = process.as_raw_nonzero();
    let children = fs::read_to_string(format!("/proc/{id}/task/{id}/children"));
    let children = children.unwrap_or_default();

    children
        .split_whitespace()
        .filter_map(|child| Pid::from_raw(child.parse().ok()?))
        .collect()
}

/// Every process that calls itself `number`, in this process's namespace or in one
/// inside it.
pub fn called(number: i32) -> io::Result<Vec<Pid>> {
    let mut found: Vec<Pid> = Pid::from_raw(number).into_iter().collect();
    for process in fs::read_dir("/proc")? {
        let name: OsString = process?.file_name();
        let Some(id) = name.to_str().and_then(|name| name.parse::<i32>().ok()) else {
            continue;
        };
        // It can have ended by now.
        let Ok(status) = fs::read_to_string(format!("/proc/{id}/status")) else {
            continue;
        };
        let names = status.lines().find_map(|line| line.strip_prefix("NSpid:"));
        let names: Vec<&str> = names.unwrap_or_default().split_whitespace().collect();
        if let [_, .., innermost] = names[..]
            && innermost.parse() == Ok(number)
        {
            found.extend(Pid::from_raw(id));
        }
    }

    Ok(found)
}

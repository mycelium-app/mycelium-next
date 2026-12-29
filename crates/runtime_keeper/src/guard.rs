use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::DirBuilderExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    thread,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, WaitOptions};

use crate::{
    launch::{Job, Report, StartFailure},
    program::HOLD,
    tree::{Tree, kill_group},
};

const POLL: Duration = Duration::from_millis(10);

/// Starts the keeper proper and stays its parent for one purpose: when the
/// keeper is killed, everything it had started becomes this process's child,
/// and is killed before the folder's lock is released.
pub(crate) fn run() -> ExitCode {
    let mut job = Vec::new();
    let read = io::stdin().read_to_end(&mut job);
    let started = read
        .and_then(|_| serde_json::from_slice::<Job>(&job).map_err(io::Error::from))
        .map_err(|error| folder_failure(&error))
        .and_then(start);
    let (keeper, control, report) = match started {
        Ok(started) => started,
        Err(failure) => {
            tell_caller(&Report::Failed(failure));
            return ExitCode::FAILURE;
        }
    };

    tell_caller(&report);
    leave_caller();
    let group = match report {
        Report::Ready { group } => group.and_then(Pid::from_raw),
        Report::Failed(_) => None,
    };
    outlast(keeper, group);
    drop(control);

    ExitCode::SUCCESS
}

fn start(job: Job) -> Result<(Pid, UnixStream, Report), StartFailure> {
    let folder = usable_folder(Path::new(&job.folder)).map_err(|error| folder_failure(&error))?;
    let lock = hold_folder(&folder, job.wait_for_previous)?;
    let job = Job {
        folder: folder.clone().into_os_string(),
        ..job
    };

    start_keeper(&folder, lock, &job).map_err(|error| folder_failure(&error))
}

fn start_keeper(folder: &Path, lock: File, job: &Job) -> io::Result<(Pid, UnixStream, Report)> {
    let _ = rustix::process::setsid();
    #[cfg(target_os = "linux")]
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))?;

    let (mut control, keeper_end) = UnixStream::pair()?;
    let keeper = Command::new(std::env::current_exe()?)
        .arg(HOLD)
        .stdin(Stdio::from(OwnedFd::from(keeper_end)))
        .stdout(Stdio::from(lock.try_clone()?))
        .stderr(Stdio::from(File::create(folder.join("keeper.log"))?))
        .spawn()?;
    std::mem::forget(lock);
    let _ = serde_json::to_writer(&control, job);
    let _ = control.write_all(b"\n");

    let mut line = String::new();
    let _ = BufReader::new(&control).read_line(&mut line);
    let report = serde_json::from_str(&line).unwrap_or(Report::Failed(StartFailure::Keeper));
    let keeper = Pid::from_child(&keeper);

    Ok((keeper, control, report))
}

fn usable_folder(folder: &Path) -> io::Result<PathBuf> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;

    fs::canonicalize(folder)
}

fn hold_folder(folder: &Path, patience: Duration) -> Result<File, StartFailure> {
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join("lock"))
        .map_err(|error| folder_failure(&error))?;
    let asked = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(lock),
            Err(fs::TryLockError::Error(error)) => return Err(folder_failure(&error)),
            Err(fs::TryLockError::WouldBlock) if asked.elapsed() >= patience => {
                return Err(StartFailure::AlreadyRunning);
            }
            Err(fs::TryLockError::WouldBlock) => thread::sleep(POLL),
        }
    }
}

fn tell_caller(report: &Report) {
    let mut line = serde_json::to_vec(report).unwrap_or_default();
    line.push(b'\n');
    let mut caller = io::stdout();
    let _ = caller.write_all(&line);
    let _ = caller.flush();
}

fn leave_caller() {
    if let Ok(nothing) = OpenOptions::new().read(true).write(true).open("/dev/null") {
        let _ = rustix::stdio::dup2_stdin(&nothing);
        let _ = rustix::stdio::dup2_stdout(&nothing);
        let _ = rustix::stdio::dup2_stderr(&nothing);
    }
}

fn outlast(keeper: Pid, group: Option<Pid>) {
    let clean = loop {
        match rustix::process::waitpid(Some(keeper), WaitOptions::empty()) {
            Ok(Some((_, status))) => break status.exit_status() == Some(0),
            Ok(None) | Err(rustix::io::Errno::INTR) => {}
            Err(_) => break false,
        }
    };
    if clean {
        return;
    }

    kill_group(group);
    let tree = Tree::new(None);
    loop {
        while let Ok(Some(_)) = rustix::process::wait(WaitOptions::NOHANG) {}

        if !tree.signal(Signal::KILL) {
            return;
        }

        thread::sleep(POLL);
    }
}

fn folder_failure(error: &io::Error) -> StartFailure {
    StartFailure::Folder {
        error: error.to_string(),
    }
}

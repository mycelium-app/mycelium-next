//! Outside the sandbox. It copies each call that a program makes, so that nothing that
//! the program changes afterwards counts, and has the helper carry the copy out.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::{fs::FileExt, net::UnixListener},
    },
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{CWD, Mode, OFlags, Stat, fstat, openat},
    io::Errno,
    net::{Shutdown, shutdown},
    process::{Pid, PidfdFlags, PidfdGetfdFlags, pidfd_getfd, pidfd_open},
};

use super::{
    beside,
    helper::{address_of, path_in},
    identity::is_bound_to,
    message::{Action, FromHelper, ToHelper, receive, send},
};

/// The longest address that the kernel takes.
const LONGEST_ADDRESS: usize = 128;
/// How long a call may take before anybody looks whether it was interrupted.
const TIME_BETWEEN_LOOKS: Duration = Duration::from_millis(50);
const MOST_SOCKETS: usize = 4096;

/// Waits for the guard of one sandbox.
pub struct Supervisor {
    guard: UnixListener,
    place: PathBuf,
}

impl Supervisor {
    pub fn new(place: &Path) -> io::Result<Self> {
        match fs::remove_file(place) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }

        let (_folder, short) = beside(place)?;

        Ok(Self {
            guard: UnixListener::bind(short)?,
            place: place.to_owned(),
        })
    }

    /// Whether it could tell the sockets that the sandbox makes from all others.
    pub fn knows_sockets(&self) -> bool {
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let own = openat(CWD, &self.place, flags, Mode::empty());

        own.is_ok_and(|own| {
            is_bound_to(self.guard.as_fd(), own.as_fd(), "/proc/self/mountinfo").unwrap_or(false)
        })
    }

    /// Returns at once. It then works until the sandbox or this process ends.
    pub fn start(self) -> io::Result<()> {
        thread::Builder::new().spawn(move || {
            if let Err(error) = self.supervise() {
                eprintln!("runtime_sandbox: nobody looks after sockets any more: {error}");
            }
        })?;

        Ok(())
    }

    fn supervise(self) -> io::Result<()> {
        let (mut guard, _) = self.guard.accept()?;
        fs::remove_file(&self.place)?;
        let unexpected = || io::Error::other("the guard sent something else");
        let ((), received) = receive(&guard)?.ok_or_else(unexpected)?;
        let [caught, helper] = <[OwnedFd; 2]>::try_from(received).map_err(|_| unexpected())?;
        let ready = receive(&helper)?;
        if !matches!(ready, Some((FromHelper::Ready, _))) {
            return Err(unexpected());
        }

        let calls = Arc::new(Calls {
            caught,
            helper,
            waiting: Mutex::default(),
            one_waits: Condvar::new(),
            made: Mutex::default(),
        });
        let answering = Arc::clone(&calls);
        thread::Builder::new().spawn(move || answering.pass_answers_back())?;
        let looking = Arc::clone(&calls);
        thread::Builder::new().spawn(move || looking.stop_what_is_interrupted())?;
        guard.write_all(b"1")?;
        drop(guard);
        calls.pass_calls_on()
    }
}

struct Calls {
    caught: OwnedFd,
    helper: OwnedFd,
    waiting: Mutex<HashMap<u64, Waiting>>,
    one_waits: Condvar,
    made: Mutex<Vec<Made>>,
}

struct Waiting {
    thread: u32,
    since: Instant,
    /// Our copy of its socket is closed.
    is_let_go: bool,
    /// What the helper said before that.
    error: Option<i32>,
}

/// The file of a socket that the sandbox made. Holding it keeps its number from going to
/// another file.
struct Made {
    file: OwnedFd,
    found: Stat,
}

impl Calls {
    /// Returns once no program of the sandbox is left.
    fn pass_calls_on(&self) -> io::Result<()> {
        loop {
            let mut watched = [PollFd::new(&self.caught, PollFlags::IN)];
            match poll(&mut watched, None) {
                Err(Errno::INTR) => continue,
                polled => polled?,
            };
            let seen = watched[0].revents();
            if !seen.contains(PollFlags::IN) {
                return Ok(shutdown(&self.helper, Shutdown::Both)?);
            }

            // Whoever made the call can have ended by now.
            let Ok(call) = next_call(self.caught.as_fd()) else {
                continue;
            };
            if let Err(error) = self.pass_on(&call) {
                locked(&self.waiting).remove(&call.id);
                self.answer(call.id, error.raw_os_error().unwrap_or(libc::EACCES));
            }
        }
    }

    fn pass_on(&self, call: &libc::seccomp_notif) -> io::Result<()> {
        let caller = Status::of(call.pid)?;
        let process = Pid::from_raw(caller.process).ok_or(Errno::SRCH)?;
        let process = pidfd_open(process, PidfdFlags::empty())?;
        let [socket, second, third, ..] = call.data.args;
        let socket = pidfd_getfd(&process, as_number(socket), PidfdGetfdFlags::empty());
        let socket = socket.map_err(|error| match error {
            Errno::BADF => error,
            _ => Errno::ACCESS,
        })?;
        let number = libc::c_long::from(call.data.nr);
        let action = match number {
            libc::SYS_connect => Action::Connect,
            libc::SYS_bind => Action::Bind,
            _ => Action::Listen {
                waiting: as_number(second),
            },
        };
        let mut address = Vec::new();
        if !matches!(action, Action::Listen { .. }) {
            let length = usize::try_from(as_number(third)).map_err(|_| Errno::INVAL)?;
            if length > LONGEST_ADDRESS {
                return Err(Errno::INVAL.into());
            }

            address.resize(length, 0);
            let memory = File::open(format!("/proc/{}/mem", call.pid))?;
            memory
                .read_exact_at(&mut address, second)
                .map_err(|_| Errno::FAULT)?;
        }

        let mut folder = openat(
            CWD,
            format!("/proc/{}/cwd", call.pid),
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        if let Some((descriptor, rest)) = path_in(&address).ok().and_then(own_place) {
            let rest = address_of(rest);
            if let Some(descriptor) = descriptor {
                folder = pidfd_getfd(&process, descriptor, PidfdGetfdFlags::empty())
                    .map_err(|_| Errno::NOENT)?;
            }

            address = rest;
        }

        // Until here, the number of the process could belong to a new one.
        if !still_waits(self.caught.as_fd(), call.id) {
            return Err(Errno::SRCH.into());
        }

        let waiting = Waiting {
            thread: call.pid,
            since: Instant::now(),
            is_let_go: false,
            error: None,
        };
        let told = ToHelper::Call {
            id: call.id,
            action,
            address,
            umask: caller.umask,
        };

        locked(&self.waiting).insert(call.id, waiting);
        self.one_waits.notify_one();
        let sent = send(&self.helper, &told, &[socket.as_fd(), folder.as_fd()]);
        drop((socket, folder));
        sent.map_err(|_| Errno::ACCESS)?;

        self.finish(call.id, |it| it.is_let_go = true);

        Ok(())
    }

    /// The program can close its socket after the answer and expect that nobody has it.
    /// So the answer waits until both we and the helper are done, whoever is later.
    fn finish(&self, id: u64, change: impl FnOnce(&mut Waiting)) {
        let mut all = locked(&self.waiting);
        let Some(waiting) = all.get_mut(&id) else {
            return;
        };
        change(waiting);
        if let (true, Some(error)) = (waiting.is_let_go, waiting.error) {
            all.remove(&id);
            self.answer(id, error);
        }
    }

    /// If the helper ends, every call is refused.
    fn pass_answers_back(&self) {
        while let Ok(Some((answer, mut received))) = receive(&self.helper) {
            let file = received.pop();
            let (id, may) = match answer {
                FromHelper::Ready => continue,
                FromHelper::Done { id, error } => {
                    self.finish(id, |it| it.error = Some(error));
                    continue;
                }
                FromHelper::Made { id } => {
                    let made = received.pop().zip(file);
                    (
                        id,
                        made.is_some_and(|(socket, file)| self.remember(id, &socket, file)),
                    )
                }
                FromHelper::Asks { id } => (id, file.is_some_and(|file| self.is_own(&file))),
            };
            let _ = send(&self.helper, &ToHelper::May { id, may }, &[]);
        }

        for id in locked(&self.waiting).drain().map(|(id, _)| id) {
            self.answer(id, libc::EACCES);
        }
    }

    fn remember(&self, id: u64, socket: &OwnedFd, file: OwnedFd) -> bool {
        let thread = locked(&self.waiting).get(&id).map(|it| it.thread);
        let Some(thread) = thread else {
            return false;
        };
        let mounts = format!("/proc/{thread}/mountinfo");
        let is_right = is_bound_to(socket.as_fd(), file.as_fd(), &mounts).unwrap_or(false);
        let Ok(found) = fstat(&file) else {
            return false;
        };
        let mut made = locked(&self.made);
        made.retain(|made| fstat(&made.file).is_ok_and(|found| found.st_nlink > 0));
        let has_room = made.len() < MOST_SOCKETS;
        if is_right && has_room {
            made.push(Made { file, found });
        }

        is_right && has_room
    }

    fn is_own(&self, file: &OwnedFd) -> bool {
        let Ok(asked) = fstat(file) else {
            return false;
        };
        let made = locked(&self.made);
        let mut made = made.iter();

        made.any(|Made { found, .. }| (found.st_dev, found.st_ino) == (asked.st_dev, asked.st_ino))
    }

    /// The kernel lets no signal interrupt a call that was passed on. So this looks for
    /// signals that would have, and for programs that were ended.
    fn stop_what_is_interrupted(&self) {
        loop {
            let waiting = self
                .one_waits
                .wait_while(locked(&self.waiting), |waiting| waiting.is_empty());
            drop(waiting);
            thread::sleep(TIME_BETWEEN_LOOKS);
            let mut long: Vec<(u64, u32)> = locked(&self.waiting)
                .iter()
                .filter(|(_, it)| it.since.elapsed() >= TIME_BETWEEN_LOOKS)
                .map(|(id, it)| (*id, it.thread))
                .collect();
            // The kernel gives a signal for the whole process to one thread, and to the
            // first one if that can take it.
            long.sort_by_key(|(_, thread)| *thread);
            let mut has_taken_one = HashSet::new();
            for (id, thread) in long {
                let status = Status::of(thread).unwrap_or_default();
                let interrupted = status.has_a_signal
                    || (status.may_take_a_signal && has_taken_one.insert(status.process));
                if interrupted || !still_waits(self.caught.as_fd(), id) {
                    let _ = send(&self.helper, &ToHelper::Stop { id }, &[]);
                }
            }
        }
    }

    #[allow(unsafe_code)]
    fn answer(&self, id: u64, error: i32) {
        let answer = libc::seccomp_notif_resp {
            id,
            val: 0,
            error: -error,
            flags: 0,
        };
        // SAFETY: the call only reads `answer`, which outlives it. It fails if the program
        // has ended, and then nobody waits for this.
        unsafe {
            libc::ioctl(
                self.caught.as_raw_fd(),
                libc::SECCOMP_IOCTL_NOTIF_SEND,
                &raw const answer,
            );
        }
    }
}

#[allow(unsafe_code)]
fn next_call(caught: BorrowedFd<'_>) -> io::Result<libc::seccomp_notif> {
    // SAFETY: the type holds only numbers, for which zero is a value. The call writes one
    // such value, and the kernel wants it to be zero before.
    unsafe {
        let mut call: libc::seccomp_notif = std::mem::zeroed();
        let result = libc::ioctl(
            caught.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_RECV,
            &raw mut call,
        );
        if result == -1 {
            return Err(io::Error::last_os_error());
        }

        Ok(call)
    }
}

#[allow(unsafe_code)]
fn still_waits(caught: BorrowedFd<'_>, id: u64) -> bool {
    // SAFETY: the call only reads `id`, which outlives it.
    let result = unsafe {
        libc::ioctl(
            caught.as_raw_fd(),
            libc::SECCOMP_IOCTL_NOTIF_ID_VALID,
            &raw const id,
        )
    };

    result == 0
}

/// A path that means something else in every process, as a descriptor of the program, or
/// `None` for the folder that it is in, and the path from there.
fn own_place(path: &Path) -> Option<(Option<i32>, &Path)> {
    let mut own = ["/proc/self", "/proc/thread-self"].iter();
    let own = own.find_map(|own| path.strip_prefix(own).ok());
    let own = own.or_else(|| path.strip_prefix("/dev").ok())?;
    let (descriptor, rest) = match own.strip_prefix("cwd") {
        Ok(rest) => (None, rest),
        Err(_) => {
            let below = own.strip_prefix("fd").ok()?;
            let descriptor = below.iter().next()?;
            let rest = below.strip_prefix(descriptor).ok()?;

            (Some(descriptor.to_str()?.parse().ok()?), rest)
        }
    };

    (rest != Path::new("")).then_some((descriptor, rest))
}

/// An argument that the kernel reads as an `int`.
#[allow(clippy::cast_possible_truncation)]
fn as_number(argument: u64) -> i32 {
    argument as i32
}

/// What the kernel says about a thread.
#[derive(Debug, Default, PartialEq)]
struct Status {
    process: i32,
    umask: u32,
    has_a_signal: bool,
    /// One was sent to its process, and any thread of that may handle it.
    may_take_a_signal: bool,
}

impl Status {
    fn of(thread: u32) -> io::Result<Self> {
        Ok(Self::read(&fs::read_to_string(format!(
            "/proc/{thread}/status"
        ))?))
    }

    fn read(text: &str) -> Self {
        let line = |name: &str| {
            let mut lines = text.lines();
            lines
                .find_map(|line| line.strip_prefix(name))
                .map(str::trim)
        };
        let signals = |name| {
            let signals = line(name).and_then(|it| u64::from_str_radix(it, 16).ok());
            signals.unwrap_or(0)
        };
        let handled = signals("SigCgt:") & !signals("SigBlk:");
        let umask = line("Umask:").and_then(|it| u32::from_str_radix(it, 8).ok());

        Self {
            process: line("Tgid:").and_then(|it| it.parse().ok()).unwrap_or(0),
            umask: umask.unwrap_or(0o077),
            has_a_signal: signals("SigPnd:") & handled != 0,
            may_take_a_signal: signals("ShdPnd:") & handled != 0,
        }
    }
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Status, own_place};

    #[test]
    fn a_path_through_the_program_itself_begins_at_what_it_has_open() {
        let place = |path| own_place(Path::new(path));

        assert_eq!(
            place("/proc/self/fd/50/a/b"),
            Some((Some(50), Path::new("a/b")))
        );
        assert_eq!(
            place("/proc/thread-self/fd/3/a"),
            Some((Some(3), Path::new("a")))
        );
        assert_eq!(place("/dev/fd/3/a"), Some((Some(3), Path::new("a"))));
        assert_eq!(place("/proc/self/cwd/a"), Some((None, Path::new("a"))));
        for other in [
            "/proc/self/fd/3",
            "/proc/self/fd/x/a",
            "/dev/cwdx/a",
            "/proc/7/fd/3/a",
            "a",
        ] {
            assert_eq!(place(other), None, "{other}");
        }
    }

    #[test]
    fn only_a_signal_that_is_handled_and_not_held_back_interrupts() {
        let (alarm, none) = ("0000000000002000", "0000000000000000");
        let status = |own: &str, shared: &str, held: &str, handled: &str| {
            Status::read(&format!(
                "Name:\ta\nUmask:\t0027\nTgid:\t7\nSigPnd:\t{own}\nShdPnd:\t{shared}\n\
                 SigBlk:\t{held}\nSigIgn:\t{none}\nSigCgt:\t{handled}\n"
            ))
        };
        let expected = |has_a_signal, may_take_a_signal| Status {
            process: 7,
            umask: 0o027,
            has_a_signal,
            may_take_a_signal,
        };

        assert_eq!(status(alarm, none, none, alarm), expected(true, false));
        assert_eq!(status(none, alarm, none, alarm), expected(false, true));
        assert_eq!(status(alarm, alarm, alarm, alarm), expected(false, false));
        assert_eq!(status(alarm, alarm, none, none), expected(false, false));
        assert_eq!(status(none, none, none, alarm), expected(false, false));
    }
}

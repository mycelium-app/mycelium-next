//! Outside the sandbox. It copies each call that a program makes, so that nothing that
//! the program changes afterwards counts, and has the helper carry the copy out.

use std::{
    collections::HashMap,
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
const MOST_TOLD: usize = 1024;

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
        let (can_be_interrupted, received) = receive(&guard)?.ok_or_else(unexpected)?;
        let [caught, helper] = <[OwnedFd; 2]>::try_from(received).map_err(|_| unexpected())?;
        let ready = receive(&helper)?;
        if !matches!(ready, Some((FromHelper::Ready, _))) {
            return Err(unexpected());
        }

        let calls = Arc::new(Calls {
            caught,
            can_be_interrupted,
            helper,
            asked: Mutex::default(),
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
    /// Whether a signal can end a call that waits for us, as before Linux 5.19.
    can_be_interrupted: bool,
    helper: OwnedFd,
    asked: Mutex<Asked>,
    one_waits: Condvar,
    made: Mutex<Vec<Made>>,
}

#[derive(Default)]
struct Asked {
    waiting: HashMap<u64, Waiting>,
    /// What each thread was told last, where a signal can keep it from hearing that.
    told: HashMap<u32, (Call, i32)>,
}

impl Asked {
    /// A thread that did not hear the answer asks for the same again, which then fails
    /// because it is done. It gets the first answer.
    fn answer_to(&mut self, thread: u32, call: Call, error: i32) -> i32 {
        let before = self.told.remove(&thread);
        let before = before.filter(|(told, _)| *told == call);
        let error = match (call.action, before, error) {
            // The kernel looks at the path of a Unix socket first, and it is taken now.
            (Action::Bind, Some((_, 0)), libc::EINVAL | libc::EADDRINUSE)
            | (Action::Connect, Some((_, 0)), libc::EISCONN) => 0,
            (Action::Connect, Some((_, libc::EINPROGRESS)), libc::EALREADY) => libc::EINPROGRESS,
            _ => error,
        };
        if self.told.len() >= MOST_TOLD {
            self.told.clear();
        }

        self.told.insert(thread, (call, error));
        error
    }
}

/// What a thread asks for. The same again right after is the same call.
#[derive(PartialEq)]
struct Call {
    action: Action,
    socket: u64,
    address: Vec<u8>,
    /// Where a path in the address begins.
    folder: (u64, u64),
}

struct Waiting {
    thread: u32,
    call: Call,
    /// Which question the kernel wants an answer to.
    question: u64,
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
                locked(&self.asked).waiting.remove(&call.id);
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

        let found = fstat(&folder)?;
        let asked = Call {
            action,
            socket: fstat(&socket)?.st_ino,
            address: address.clone(),
            folder: (found.st_dev, found.st_ino),
        };
        let mut all = locked(&self.asked);
        let mut waiting = all.waiting.values_mut();
        let same = waiting.find(|it| it.thread == call.pid && it.call == asked);
        if let Some(same) = same {
            drop((socket, folder));
            same.question = call.id;
            same.since = Instant::now();
            return Ok(());
        }

        let waiting = Waiting {
            thread: call.pid,
            call: asked,
            question: call.id,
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

        all.waiting.insert(call.id, waiting);
        drop(all);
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
        let mut all = locked(&self.asked);
        let Some(waiting) = all.waiting.get_mut(&id) else {
            return;
        };
        change(waiting);
        let (true, Some(error)) = (waiting.is_let_go, waiting.error) else {
            return;
        };
        let Some(done) = all.waiting.remove(&id) else {
            return;
        };
        let error = if self.can_be_interrupted {
            all.answer_to(done.thread, done.call, error)
        } else {
            error
        };
        self.answer(done.question, error);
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

        for (_, left) in locked(&self.asked).waiting.drain() {
            self.answer(left.question, libc::EACCES);
        }
    }

    fn remember(&self, id: u64, socket: &OwnedFd, file: OwnedFd) -> bool {
        let thread = locked(&self.asked).waiting.get(&id).map(|it| it.thread);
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

    /// From Linux 5.19 on, no signal interrupts a call that was passed on. So this looks
    /// for signals that would have, and for programs that no longer wait.
    fn stop_what_is_interrupted(&self) {
        loop {
            let asked = self
                .one_waits
                .wait_while(locked(&self.asked), |asked| asked.waiting.is_empty());
            drop(asked);
            thread::sleep(TIME_BETWEEN_LOOKS);
            let waiting: Vec<(u64, u64, u32, bool)> = locked(&self.asked)
                .waiting
                .iter()
                .map(|(id, it)| {
                    let is_long = it.since.elapsed() >= TIME_BETWEEN_LOOKS;
                    (*id, it.question, it.thread, is_long)
                })
                .collect();
            for (id, question, thread, is_long) in waiting {
                let status = Status::of(thread).unwrap_or_default();
                if is_long && (status.is_interrupted || !still_waits(self.caught.as_fd(), question))
                {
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
    /// Whether a signal would end its call. One for the whole process is for the thread that
    /// the kernel woke. That goes on waiting for the answer, but only the end of its process
    /// can wake it again, which the kernel shows as another state.
    is_interrupted: bool,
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
        let was_woken = line("State:").is_some_and(|it| it.starts_with('D'));
        let interrupts = |name| signals(name) & handled != 0;
        let umask = line("Umask:").and_then(|it| u32::from_str_radix(it, 8).ok());

        Self {
            process: line("Tgid:").and_then(|it| it.parse().ok()).unwrap_or(0),
            umask: umask.unwrap_or(0o077),
            is_interrupted: interrupts("SigPnd:") || (was_woken && interrupts("ShdPnd:")),
        }
    }
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Action, Asked, Call, Status, own_place};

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
    fn only_a_repeated_call_gets_the_first_answer_again() {
        let call = |action, socket, folder| Call {
            action,
            socket,
            address: b"a".to_vec(),
            folder: (1, folder),
        };
        let second = |first: (Call, i32), then: (Call, i32)| {
            let mut asked = Asked::default();
            asked.answer_to(7, first.0, first.1);
            asked.answer_to(7, then.0, then.1)
        };
        let (bind, connect) = (Action::Bind, Action::Connect);
        for (action, first, then, expected) in [
            (bind, 0, libc::EADDRINUSE, 0),
            (bind, 0, libc::EINVAL, 0),
            (bind, 0, libc::EACCES, libc::EACCES),
            (bind, libc::EADDRINUSE, libc::EADDRINUSE, libc::EADDRINUSE),
            (connect, 0, libc::EISCONN, 0),
            (
                connect,
                libc::EINPROGRESS,
                libc::EALREADY,
                libc::EINPROGRESS,
            ),
            (connect, libc::EINPROGRESS, 0, 0),
        ] {
            let told = second((call(action, 1, 1), first), (call(action, 1, 1), then));
            assert_eq!(told, expected, "{action:?} {first} {then}");
        }

        for other in [call(bind, 2, 1), call(bind, 1, 2), call(connect, 1, 1)] {
            let told = second((call(bind, 1, 1), 0), (other, libc::EADDRINUSE));
            assert_eq!(told, libc::EADDRINUSE);
        }
    }

    #[test]
    fn only_a_signal_that_the_thread_was_chosen_for_and_handles_interrupts() {
        let (alarm, none) = ("0000000000002000", "0000000000000000");
        let status = |state: &str, own: &str, shared: &str, held: &str, handled: &str| {
            Status::read(&format!(
                "Name:\ta\nUmask:\t0027\nState:\t{state}\nTgid:\t7\nSigPnd:\t{own}\nShdPnd:\t{shared}\n\
                 SigBlk:\t{held}\nSigIgn:\t{none}\nSigCgt:\t{handled}\n"
            ))
        };
        let expected = |is_interrupted| Status {
            process: 7,
            umask: 0o027,
            is_interrupted,
        };

        let (sleeps, was_woken) = ("S (sleeping)", "D (disk sleep)");
        for state in [sleeps, was_woken] {
            let status = |own, shared, held, handled| status(state, own, shared, held, handled);
            assert_eq!(status(alarm, none, none, alarm), expected(true));
            assert_eq!(
                status(none, alarm, none, alarm),
                expected(state == was_woken)
            );
            assert_eq!(status(alarm, alarm, alarm, alarm), expected(false));
            assert_eq!(status(alarm, alarm, none, none), expected(false));
            assert_eq!(status(none, none, none, alarm), expected(false));
        }
    }
}

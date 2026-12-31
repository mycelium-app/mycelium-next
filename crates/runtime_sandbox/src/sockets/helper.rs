//! Inside the sandbox, but started before its programs are watched. It carries out what
//! they asked for, on copies that they cannot change. Landlock and `nono` limit it like
//! them. They can end it, and are then refused every call, but cannot look into it.

use std::{
    collections::HashMap,
    fs, io,
    mem::zeroed,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    process::exit,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{CWD, Mode, OFlags, openat},
    io::Errno,
    net::{AddressFamily, getsockname, listen, sockopt::socket_domain},
    process::{
        DumpableBehavior, Pid, Signal, fchdir, getpid, getppid, set_dumpable_behavior,
        set_parent_process_death_signal, setsid, umask,
    },
    thread::{UnshareFlags, gettid, unshare_unsafe},
};

use super::{
    Ports, Rules, Tcp, Unix,
    message::{Action, FromHelper, ToHelper, receive, send, send_at_once},
};

/// Ends what a thread waits for. Nobody else sends it.
const STOP: i32 = libc::SIGUSR1;
const STACK: usize = 128 * 1024;
/// Where the path begins in the address of a Unix socket.
const PATH: usize = 2;

/// The supervisor holds the other end of stdin. This ends when that does.
pub fn run(rules: Rules) -> anyhow::Result<()> {
    leave_the_program()?;
    // Without this, a program could take the helper over, which nothing watches.
    set_dumpable_behavior(DumpableBehavior::NotDumpable)?;
    let_stop_interrupt()?;
    let helper = Arc::new(Helper {
        supervisor: io::stdin().as_fd().try_clone_to_owned()?,
        rules,
        working: Mutex::default(),
    });
    send(&helper.supervisor, &FromHelper::Ready, &[])?;
    // This never waits for the supervisor to read, which may be waiting for this.
    let mut refused: Vec<FromHelper> = Vec::new();
    loop {
        refused.retain(|it| {
            let sent = send_at_once(&helper.supervisor, it);
            sent.is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
        });
        let wanted = if refused.is_empty() {
            PollFlags::IN
        } else {
            PollFlags::IN | PollFlags::OUT
        };
        let mut watched = [PollFd::new(&helper.supervisor, wanted)];
        match poll(&mut watched, None) {
            Err(Errno::INTR) => continue,
            polled => polled?,
        };
        if watched[0].revents() == PollFlags::OUT {
            continue;
        }

        let Some((asked, received)) = receive(&helper.supervisor)? else {
            exit(0);
        };
        match asked {
            ToHelper::Call {
                id,
                action,
                address,
                umask,
            } => {
                let Ok([socket, folder]) = <[OwnedFd; 2]>::try_from(received) else {
                    refused.push(FromHelper::Done {
                        id,
                        error: libc::EMFILE,
                    });
                    continue;
                };
                let call = Call {
                    id,
                    action,
                    address,
                    umask,
                    socket,
                    folder,
                };
                if helper.start(call).is_err() {
                    refused.push(FromHelper::Done {
                        id,
                        error: libc::EAGAIN,
                    });
                }
            }
            ToHelper::May { id, may } => {
                if let Some(worker) = locked(&helper.working).get(&id) {
                    let _ = worker.may.send(may);
                }
            }
            ToHelper::Stop { id } => helper.stop(id),
        }
    }
}

/// A program can wait for all of its children, and this must not be one.
#[allow(unsafe_code)]
fn leave_the_program() -> io::Result<()> {
    let before = Some(getpid());
    // SAFETY: this process has only one thread, so the new one can go on like it.
    match unsafe { libc::fork() } {
        -1 => return Err(io::Error::last_os_error()),
        0 => {}
        _ => exit(0),
    }

    setsid()?;
    while getppid() == before {
        thread::yield_now();
    }

    // Whoever attends to the sandbox is the parent now. This also ends a helper that a
    // program has stopped.
    set_parent_process_death_signal(Some(Signal::KILL))?;

    std::env::set_current_dir("/")
}

#[allow(unsafe_code)]
fn let_stop_interrupt() -> io::Result<()> {
    extern "C" fn nothing(_: libc::c_int) {}

    // SAFETY: the type holds only numbers, for which zero is a value. The function that
    // runs does nothing, which is allowed at any time.
    let result = unsafe {
        let mut handled: libc::sigaction = zeroed();
        handled.sa_sigaction = nothing as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigaction(STOP, &raw const handled, std::ptr::null_mut())
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

struct Helper {
    supervisor: OwnedFd,
    rules: Rules,
    working: Mutex<HashMap<u64, Worker>>,
}

struct Worker {
    may: Sender<bool>,
    /// `None` until it runs.
    thread: Option<Pid>,
}

struct Call {
    id: u64,
    action: Action,
    address: Vec<u8>,
    umask: u32,
    socket: OwnedFd,
    folder: OwnedFd,
}

impl Helper {
    /// Each call has a thread of its own, because a slow one must not hold up the next.
    fn start(self: &Arc<Self>, call: Call) -> io::Result<()> {
        let id = call.id;
        let (may, answers) = channel();
        locked(&self.working).insert(id, Worker { may, thread: None });
        let helper = Arc::clone(self);
        let started = thread::Builder::new().stack_size(STACK).spawn(move || {
            if let Some(worker) = locked(&helper.working).get_mut(&id) {
                worker.thread = Some(gettid());
            }

            let done = helper.carry_out(&call, &answers);
            // The program may use the socket at once, and expects nobody else to have it.
            drop(call);
            locked(&helper.working).remove(&id);
            let error = done.err().and_then(|error| error.raw_os_error());
            let error = error.unwrap_or(0);
            let _ = send(&helper.supervisor, &FromHelper::Done { id, error }, &[]);
        });
        if started.is_err() {
            locked(&self.working).remove(&id);
        }

        started.map(drop)
    }

    /// The supervisor asks again until the call is done, so it does not matter if the
    /// thread is not waiting yet.
    #[allow(unsafe_code)]
    fn stop(&self, id: u64) {
        let working = locked(&self.working);
        let thread = working.get(&id).and_then(|worker| worker.thread);
        if let Some(thread) = thread {
            // SAFETY: the call takes only numbers. The thread cannot have ended, because it
            // first takes itself off the list, which is locked.
            unsafe {
                libc::syscall(
                    libc::SYS_tgkill,
                    getpid().as_raw_nonzero().get(),
                    thread.as_raw_nonzero().get(),
                    STOP,
                );
            }
        }
    }

    #[allow(unsafe_code)]
    fn carry_out(&self, call: &Call, answers: &Receiver<bool>) -> io::Result<()> {
        // SAFETY: this only gives the thread a folder and a mask of its own.
        unsafe { unshare_unsafe(UnshareFlags::FS)? };
        fchdir(&call.folder)?;
        umask(Mode::from_bits_truncate(call.umask));
        let is_unix = socket_domain(&call.socket)? == AddressFamily::UNIX;
        match call.action {
            Action::Connect if is_unix => self.connect_unix(call, answers),
            Action::Bind if is_unix => self.bind_unix(call, answers),
            Action::Connect => {
                if !may_connect(&self.rules.tcp, &call.address) {
                    return Err(Errno::ACCESS.into());
                }

                connect(&call.socket, &call.address)
            }
            Action::Bind => {
                if !may_bind(&self.rules.tcp, &call.address) {
                    return Err(Errno::ACCESS.into());
                }

                bind(&call.socket, &call.address)
            }
            Action::Listen { waiting } => {
                if !is_unix && !self.may_listen(&call.socket)? {
                    return Err(Errno::ACCESS.into());
                }

                Ok(listen(&call.socket, waiting)?)
            }
        }
    }

    /// The kernel gives a socket without a port any that is free.
    fn may_listen(&self, socket: &OwnedFd) -> io::Result<bool> {
        let Tcp::ThisMachine { listens, .. } = &self.rules.tcp else {
            return Ok(true);
        };
        let own = SocketAddr::try_from(getsockname(socket)?)?;

        Ok(includes(listens, own.port()) || includes(listens, 0))
    }

    fn connect_unix(&self, call: &Call, answers: &Receiver<bool>) -> io::Result<()> {
        let path = path_in(&call.address)?;
        let flags = OFlags::PATH | OFlags::CLOEXEC;
        let found = openat(CWD, path, flags, Mode::empty())?;
        let place = Path::new("/proc/self/fd").join(found.as_raw_fd().to_string());
        if !self.is_reachable(&fs::read_link(&place)?) {
            let asks = FromHelper::Asks { id: call.id };
            send(&self.supervisor, &asks, &[found.as_fd()])?;
            if answers.recv() != Ok(true) {
                return Err(Errno::ACCESS.into());
            }
        }

        // What was found, wherever its path leads by now.
        connect(&call.socket, &address_of(&place))
    }

    fn is_reachable(&self, place: &Path) -> bool {
        let Unix::Own { reachable } = &self.rules.unix else {
            return false;
        };

        reachable.iter().any(|open| place.starts_with(open))
    }

    /// The kernel keeps the path as it is given here, and programs ask for it. Landlock
    /// decides whether the socket may be made there.
    fn bind_unix(&self, call: &Call, answers: &Receiver<bool>) -> io::Result<()> {
        let path = path_in(&call.address)?;
        let folder = path.parent().filter(|it| *it != Path::new(""));
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
        let folder = openat(CWD, folder.unwrap_or(Path::new(".")), flags, Mode::empty());
        bind(&call.socket, &call.address)?;
        // A program that swaps the folder in between only loses its socket. It must not
        // get one that others made, which can have the same number elsewhere on the disk.
        let (Ok(folder), Some(name)) = (folder, path.file_name()) else {
            return Ok(());
        };
        if !may_change(&folder) {
            return Ok(());
        }

        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let Ok(made) = openat(&folder, name, flags, Mode::empty()) else {
            return Ok(());
        };
        let descriptors = [call.socket.as_fd(), made.as_fd()];
        send(
            &self.supervisor,
            &FromHelper::Made { id: call.id },
            &descriptors,
        )?;
        let _ = answers.recv();

        Ok(())
    }
}

/// Landlock limits this process like the programs. The file never gets a name.
fn may_change(folder: &OwnedFd) -> bool {
    let flags = OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC;

    openat(folder, ".", flags, Mode::RUSR | Mode::WUSR).is_ok()
}

/// Sockets without a file are refused: everybody on the machine shares their names.
pub fn path_in(address: &[u8]) -> io::Result<&Path> {
    if family(address) != Some(libc::AF_UNIX) {
        return Err(Errno::INVAL.into());
    }

    let path = address.get(PATH..).unwrap_or_default();
    let path = path.split(|byte| *byte == 0).next().unwrap_or_default();
    if path.is_empty() {
        return Err(Errno::ACCESS.into());
    }

    Ok(Path::new(std::ffi::OsStr::from_bytes(path)))
}

pub fn address_of(path: &Path) -> Vec<u8> {
    let family = AddressFamily::UNIX.as_raw().to_ne_bytes();

    [&family, path.as_os_str().as_bytes(), &[0]].concat()
}

fn family(address: &[u8]) -> Option<i32> {
    let family = address.get(..2)?.try_into().ok()?;

    Some(i32::from(u16::from_ne_bytes(family)))
}

/// Without a family, the call only ends the connection that the socket has.
fn may_connect(rules: &Tcp, address: &[u8]) -> bool {
    let Tcp::ThisMachine { connects, .. } = rules else {
        return true;
    };

    family(address) == Some(libc::AF_UNSPEC)
        || is_this_machine(address) && port_of(address).is_some_and(|port| includes(connects, port))
}

fn may_bind(rules: &Tcp, address: &[u8]) -> bool {
    let Tcp::ThisMachine { listens, .. } = rules else {
        return true;
    };

    !chooses_a_device(address) && port_of(address).is_some_and(|port| includes(listens, port))
}

fn includes(ports: &[Ports], port: u16) -> bool {
    ports
        .iter()
        .any(|(first, last)| (*first..=*last).contains(&port))
}

/// At the same place for both kinds of address.
fn port_of(address: &[u8]) -> Option<u16> {
    let port = address.get(2..4)?.try_into().ok()?;

    Some(u16::from_be_bytes(port))
}

/// Whether a connection to `address` stays on this machine.
fn is_this_machine(address: &[u8]) -> bool {
    let at = |place: std::ops::Range<usize>| address.get(place);
    let number: Option<IpAddr> = match family(address) {
        Some(libc::AF_INET) => at(4..8)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .map(|bytes| Ipv4Addr::from(bytes).into()),
        Some(libc::AF_INET6) => at(8..24)
            .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
            .map(|bytes| Ipv6Addr::from(bytes).to_canonical()),
        _ => None,
    };

    number.is_some_and(|number| number.is_loopback())
}

/// Such an address is the same on every network, so it names one, and what the socket
/// sends then goes there.
fn chooses_a_device(address: &[u8]) -> bool {
    let number = address.get(8..24).unwrap_or_default();
    let number = <[u8; 16]>::try_from(number).map(Ipv6Addr::from);

    family(address) == Some(libc::AF_INET6)
        && number.is_ok_and(|it| it.is_unicast_link_local() || it.is_multicast())
}

#[allow(unsafe_code)]
fn connect(socket: &OwnedFd, address: &[u8]) -> io::Result<()> {
    // SAFETY: the call reads at most as many bytes of `address` as it has.
    let result = unsafe {
        libc::connect(
            socket.as_raw_fd(),
            address.as_ptr().cast(),
            length_of(address)?,
        )
    };

    checked(result)
}

#[allow(unsafe_code)]
fn bind(socket: &OwnedFd, address: &[u8]) -> io::Result<()> {
    // SAFETY: the call reads at most as many bytes of `address` as it has.
    let result = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            address.as_ptr().cast(),
            length_of(address)?,
        )
    };

    checked(result)
}

fn length_of(address: &[u8]) -> io::Result<libc::socklen_t> {
    libc::socklen_t::try_from(address.len()).map_err(|_| Errno::INVAL.into())
}

fn checked(result: libc::c_int) -> io::Result<()> {
    if result == -1 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

fn locked<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::net::{SocketAddr, SocketAddrV4, SocketAddrV6};

    use super::{Tcp, chooses_a_device, is_this_machine, may_bind, may_connect};

    fn address(text: &str) -> Vec<u8> {
        let number = |family: i32| u16::try_from(family).unwrap().to_ne_bytes();
        match text.parse().unwrap() {
            SocketAddr::V4(it) => v4(number(libc::AF_INET), it),
            SocketAddr::V6(it) => v6(number(libc::AF_INET6), it),
        }
    }

    fn v4(family: [u8; 2], it: SocketAddrV4) -> Vec<u8> {
        [
            &family[..],
            &it.port().to_be_bytes(),
            &it.ip().octets(),
            &[0; 8],
        ]
        .concat()
    }

    fn v6(family: [u8; 2], it: SocketAddrV6) -> Vec<u8> {
        let port = it.port().to_be_bytes();

        [&family[..], &port, &[0; 4], &it.ip().octets(), &[0; 4]].concat()
    }

    #[test]
    fn only_addresses_of_this_machine_itself_stay_on_it() {
        for here in [
            "127.0.0.1:80",
            "127.9.9.9:80",
            "[::1]:80",
            "[::ffff:127.0.0.1]:80",
        ] {
            assert!(is_this_machine(&address(here)), "{here}");
        }

        for elsewhere in [
            "192.0.2.1:80",
            "0.0.0.0:80",
            "[::]:80",
            "[::ffff:192.0.2.1]:80",
            "[::ffff:0.0.0.0]:80",
            "[::127.0.0.1]:80",
            "[2001:db8::1]:80",
        ] {
            assert!(!is_this_machine(&address(elsewhere)), "{elsewhere}");
        }
    }

    #[test]
    fn only_the_ports_of_the_rules_are_open() {
        let rules = Tcp::ThisMachine {
            connects: vec![(80, 80), (1024, 2000)],
            listens: vec![(0, 0), (1024, 2000)],
        };
        let ports = |may: fn(&Tcp, &[u8]) -> bool| {
            let ports = [0, 80, 81, 1023, 1024, 2000, 2001].into_iter();
            let open = ports.filter(|port| {
                let [v4, v6] = [format!("127.0.0.1:{port}"), format!("[::1]:{port}")]
                    .map(|text| may(&rules, &address(&text)));
                assert_eq!(v4, v6, "{port}");

                v4
            });

            open.collect::<Vec<i32>>()
        };

        assert_eq!(ports(may_connect), [80, 1024, 2000]);
        assert_eq!(ports(may_bind), [0, 1024, 2000]);
        assert!(!may_connect(&rules, &address("192.0.2.1:80")));
        assert!(may_connect(&rules, &[0; 16]));
    }

    #[test]
    fn only_addresses_that_every_network_has_choose_a_device() {
        for chosen in ["[fe80::1%2]:80", "[febf::1]:80", "[ff02::1%2]:80"] {
            assert!(chooses_a_device(&address(chosen)), "{chosen}");
        }

        for other in ["[::1]:80", "[::]:80", "[2001:db8::1]:80", "127.0.0.1:80"] {
            assert!(!chooses_a_device(&address(other)), "{other}");
        }
    }

    #[test]
    fn an_address_that_is_cut_off_or_of_another_kind_is_not_this_machine() {
        assert!(!is_this_machine(&[]));
        assert!(!is_this_machine(&address("127.0.0.1:80")[..7]));
        assert!(!is_this_machine(&address("[::1]:80")[..23]));
        assert!(!is_this_machine(&[1, 0, b'/', b'a', 0]));
    }
}

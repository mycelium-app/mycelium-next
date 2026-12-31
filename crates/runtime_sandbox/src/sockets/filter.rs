//! The filters on system calls. They see only numbers, so they name what may be made and
//! hand the rest to the supervisor.

use std::{
    collections::BTreeMap,
    env::consts::ARCH,
    io,
    mem::offset_of,
    os::fd::{FromRawFd, OwnedFd},
};

use rustix::thread::set_no_new_privs;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen::Dword, SeccompCmpOp, SeccompCondition,
    SeccompFilter, SeccompRule, apply_filter,
};

use super::{Rules, Tcp, Unix};

#[cfg(target_arch = "x86_64")]
const THIS_ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const THIS_ARCH: u32 = 0xc000_00b7;

/// Calls of the x32 kind have this bit, and are otherwise the same calls.
const OTHER_NUMBERS: u32 = 0x4000_0000;

const KIND: u64 = 0xf;
const REFUSE: u32 = libc::SECCOMP_RET_ERRNO | libc::EACCES.cast_unsigned();
/// Whoever holds a listener can let a call go on, also one that we would have refused.
/// The kernel allows one at a time, so a program could have its own once ours is gone.
#[allow(clippy::cast_possible_truncation)]
const NEW_LISTENER: u32 = libc::SECCOMP_FILTER_FLAG_NEW_LISTENER as u32;

/// Each sends a connection to an address of this machine somewhere else: by a route, or
/// through a chosen device.
const REROUTES: [(i32, i32); 5] = [
    (libc::SOL_SOCKET, libc::SO_BINDTODEVICE),
    (libc::SOL_SOCKET, libc::SO_BINDTOIFINDEX),
    (libc::IPPROTO_IP, libc::IP_OPTIONS),
    (libc::IPPROTO_IPV6, libc::IPV6_RTHDR),
    (libc::IPPROTO_IPV6, libc::IPV6_2292PKTOPTIONS),
];

/// Refuses every socket that is not named here, also through `io_uring`. From then on,
/// nobody can take over calls, so what we catch has to be caught before.
pub fn refuse(rules: &Rules) -> anyhow::Result<()> {
    let mut refused = BTreeMap::from([
        (libc::SYS_io_uring_setup, Vec::new()),
        (libc::SYS_io_uring_enter, Vec::new()),
        (libc::SYS_io_uring_register, Vec::new()),
    ]);
    let mut sockets = Vec::new();
    let mut pairs = Vec::new();
    match rules.unix {
        Unix::Refused => sockets.push(rule(&[is(0, libc::AF_UNIX)?])?),
        Unix::Own { .. } => {
            for kind in kinds_except(&[libc::SOCK_STREAM]) {
                sockets.push(rule(&[is(0, libc::AF_UNIX)?, is_kind(kind)?])?);
            }
        }
        Unix::ByNono => {}
    }

    if rules.unix != Unix::ByNono {
        // Each of a pair of datagram sockets can still be connected to a path.
        for kind in kinds_except(&[libc::SOCK_STREAM, libc::SOCK_SEQPACKET]) {
            pairs.push(rule(&[is_kind(kind)?])?);
        }
    }

    if rules.tcp == Tcp::Refused {
        pairs.push(rule(&[is_not(0, libc::AF_UNIX)?])?);
        sockets.push(rule(&[is_not(0, libc::AF_UNIX)?])?);
    }

    if let Tcp::ThisMachine { .. } = rules.tcp {
        pairs.push(rule(&[is_not(0, libc::AF_UNIX)?])?);
        sockets.push(rule(&[
            is_not(0, libc::AF_UNIX)?,
            is_not(0, libc::AF_INET)?,
            is_not(0, libc::AF_INET6)?,
        ])?);
        for kind in kinds_except(&[libc::SOCK_STREAM]) {
            sockets.push(rule(&[is_not(0, libc::AF_UNIX)?, is_kind(kind)?])?);
        }

        sockets.push(rule(&[
            is_not(0, libc::AF_UNIX)?,
            is_not(2, 0)?,
            is_not(2, libc::IPPROTO_TCP)?,
        ])?);
        for (call, flags) in [
            (libc::SYS_sendto, 3),
            (libc::SYS_sendmsg, 2),
            (libc::SYS_sendmmsg, 3),
        ] {
            let connects = u64::from(libc::MSG_FASTOPEN.cast_unsigned());
            let connects = SeccompCmpOp::MaskedEq(connects);
            let connects = condition(flags, connects, libc::MSG_FASTOPEN)?;
            refused.insert(call, vec![rule(&[connects])?]);
        }

        let options = REROUTES.iter();
        let options = options.map(|(level, name)| rule(&[is(1, *level)?, is(2, *name)?]));
        refused.insert(libc::SYS_setsockopt, options.collect::<Result<_, _>>()?);
    }

    // A call without any rule would be refused whatever it asks for.
    for (call, rules) in [(libc::SYS_socket, sockets), (libc::SYS_socketpair, pairs)] {
        if !rules.is_empty() {
            refused.insert(call, rules);
        }
    }

    let filter = SeccompFilter::new(
        refused,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EACCES.cast_unsigned()),
        ARCH.try_into()?,
    )?;
    let program: BpfProgram = filter.try_into()?;
    apply_filter(&program)?;
    install(
        &[
            skip(libc::BPF_JEQ, number_of(libc::SYS_seccomp)?, 1, 0),
            answer(libc::SECCOMP_RET_ALLOW),
            load(offset_of!(libc::seccomp_data, args) + size_of::<u64>()),
            skip(libc::BPF_JSET, NEW_LISTENER, 0, 1),
            answer(REFUSE),
        ],
        0,
    )?;

    Ok(())
}

fn kinds_except(allowed: &[i32]) -> impl Iterator<Item = i32> {
    (0..=0xf).filter(|kind| !allowed.contains(kind))
}

fn rule(conditions: &[SeccompCondition]) -> Result<SeccompRule, seccompiler::BackendError> {
    SeccompRule::new(conditions.to_vec())
}

fn is(argument: u8, value: i32) -> Result<SeccompCondition, seccompiler::BackendError> {
    condition(argument, SeccompCmpOp::Eq, value)
}

fn is_not(argument: u8, value: i32) -> Result<SeccompCondition, seccompiler::BackendError> {
    condition(argument, SeccompCmpOp::Ne, value)
}

fn is_kind(kind: i32) -> Result<SeccompCondition, seccompiler::BackendError> {
    condition(1, SeccompCmpOp::MaskedEq(KIND), kind)
}

fn condition(
    argument: u8,
    comparison: SeccompCmpOp,
    value: i32,
) -> Result<SeccompCondition, seccompiler::BackendError> {
    SeccompCondition::new(
        argument,
        Dword,
        comparison,
        u64::from(value.cast_unsigned()),
    )
}

/// From here on, each call that could reach another socket waits until whoever holds the
/// result has answered it. Once nobody holds it any more, each of them fails.
pub fn catch_calls() -> io::Result<OwnedFd> {
    catch(&[libc::SYS_connect, libc::SYS_bind, libc::SYS_listen])
}

pub fn try_to_catch_calls() -> io::Result<()> {
    set_no_new_privs(true)?;
    catch(&[])?;

    Ok(())
}

#[allow(unsafe_code)]
fn catch(calls: &[libc::c_long]) -> io::Result<OwnedFd> {
    let mut program = Vec::new();
    for call in calls {
        program.push(skip(libc::BPF_JEQ, number_of(*call)?, 0, 1));
        program.push(answer(libc::SECCOMP_RET_USER_NOTIF));
    }

    // With the second flag, a signal does not make the program ask for the same twice.
    let flags =
        libc::SECCOMP_FILTER_FLAG_NEW_LISTENER | libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV;
    let calls = install(&program, flags)?;

    // SAFETY: with these flags it is a new descriptor that nobody else holds.
    Ok(unsafe { OwnedFd::from_raw_fd(calls) })
}

fn number_of(call: libc::c_long) -> io::Result<u32> {
    u32::try_from(call).map_err(io::Error::other)
}

/// Starts each filter with the kinds of calls that we do not know, and lets through what
/// `rules` do not answer. They begin with the number of the call.
#[allow(unsafe_code)]
fn install(rules: &[libc::sock_filter], flags: libc::c_ulong) -> io::Result<i32> {
    let mut program = vec![
        load(offset_of!(libc::seccomp_data, arch)),
        skip(libc::BPF_JEQ, THIS_ARCH, 1, 0),
        answer(libc::SECCOMP_RET_KILL_PROCESS),
        load(offset_of!(libc::seccomp_data, nr)),
        skip(libc::BPF_JGE, OTHER_NUMBERS, 0, 1),
        answer(REFUSE),
    ];
    program.extend_from_slice(rules);
    program.push(answer(libc::SECCOMP_RET_ALLOW));
    let program = libc::sock_fprog {
        len: u16::try_from(program.len()).map_err(io::Error::other)?,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: `program` and the instructions that it points to outlive the call, which
    // copies them.
    let result = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            flags,
            &raw const program,
        )
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }

    i32::try_from(result).map_err(io::Error::other)
}

fn load(offset: usize) -> libc::sock_filter {
    #[allow(clippy::cast_possible_truncation)]
    instruction(
        libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
        offset as u32,
        0,
        0,
    )
}

/// Leaves out `yes` or `no` instructions.
fn skip(comparison: u32, value: u32, yes: u8, no: u8) -> libc::sock_filter {
    instruction(libc::BPF_JMP | comparison | libc::BPF_K, value, yes, no)
}

fn answer(value: u32) -> libc::sock_filter {
    instruction(libc::BPF_RET | libc::BPF_K, value, 0, 0)
}

fn instruction(code: u32, value: u32, yes: u8, no: u8) -> libc::sock_filter {
    #[allow(clippy::cast_possible_truncation)]
    libc::sock_filter {
        code: code as u16,
        jt: yes,
        jf: no,
        k: value,
    }
}

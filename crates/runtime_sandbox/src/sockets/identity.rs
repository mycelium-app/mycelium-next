//! Which file a Unix socket was bound to. The path that it was bound by can lead
//! elsewhere by the time anybody looks, but the kernel knows.

use std::{
    fs, io,
    os::fd::{AsFd, BorrowedFd},
};

use rustix::{
    fs::{AtFlags, FileType, StatxFlags, fstat, major, minor, statx},
    net::{
        AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, netlink, recv, send,
        socket_with,
    },
};

use crate::files::mounts;

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const REQUEST: u16 = 1;
const ANY_STATE: u32 = u32::MAX;
const SHOW_THE_FILE: u32 = 2;
const THE_FILE: u16 = 1;
/// The headers of the answer, before its attributes.
const HEADERS: usize = 16 + 16;

/// Whether `socket` is bound to `file`. `mount_table` lists the mounts of the process
/// that opened `file`.
pub fn is_bound_to(
    socket: BorrowedFd<'_>,
    file: BorrowedFd<'_>,
    mount_table: &str,
) -> io::Result<bool> {
    let found = fstat(file)?;
    if FileType::from_raw_mode(found.st_mode) != FileType::Socket {
        return Ok(false);
    }

    let Some((number, device)) = file_of(socket)? else {
        return Ok(false);
    };
    // The kernel tells only this half of the number.
    if u64::from(number) != found.st_ino & u64::from(u32::MAX) {
        return Ok(false);
    }

    if device == (major(found.st_dev), minor(found.st_dev)) {
        return Ok(true);
    }

    // Some file systems, such as Btrfs, show another device for each part of themselves.
    let mount = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID)?.stx_mnt_id;
    let table = fs::read_to_string(mount_table)?;
    let device = format!("{}:{}", device.0, device.1);
    let is_there = mounts(&table)
        .iter()
        .any(|it| it.id == mount && it.device == device);

    Ok(is_there)
}

/// The number of the file and its device. `None` if `socket` has no file.
fn file_of(socket: BorrowedFd<'_>) -> io::Result<Option<(u32, (u32, u32))>> {
    let number = u32::try_from(fstat(socket)?.st_ino).map_err(io::Error::other)?;
    let asks = socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC,
        Some(netlink::SOCK_DIAG),
    )?;
    let mut request = Vec::new();
    request.extend(40_u32.to_ne_bytes());
    request.extend(SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    request.extend(REQUEST.to_ne_bytes());
    request.extend([0; 8]);
    request.extend([AddressFamily::UNIX.as_raw().to_ne_bytes()[0], 0, 0, 0]);
    for word in [ANY_STATE, number, SHOW_THE_FILE, u32::MAX, u32::MAX] {
        request.extend(word.to_ne_bytes());
    }

    send(&asks, &request, SendFlags::empty())?;
    let mut answer = [0; 4096];
    let (length, _) = recv(asks.as_fd(), &mut answer, RecvFlags::empty())?;
    let answer = &answer[..length];
    if two_bytes(answer, 4) != Some(SOCK_DIAG_BY_FAMILY) {
        return Err(io::Error::other(
            "the kernel does not tell what sockets are bound to",
        ));
    }

    let mut attributes = answer.get(HEADERS..).unwrap_or_default();
    while let (Some(length), Some(kind)) = (two_bytes(attributes, 0), two_bytes(attributes, 2)) {
        if kind == THE_FILE {
            let file = four_bytes(attributes, 4).zip(four_bytes(attributes, 8));
            // Within the kernel, a device is 12 bits and then 20.
            return Ok(file.map(|(number, device)| (number, (device >> 20, device & 0xf_ffff))));
        }

        let next = usize::from(length).next_multiple_of(4).max(4);
        attributes = attributes.get(next..).unwrap_or_default();
    }

    Ok(None)
}

fn two_bytes(from: &[u8], at: usize) -> Option<u16> {
    let bytes = from.get(at..at + 2)?;

    Some(u16::from_ne_bytes(bytes.try_into().ok()?))
}

fn four_bytes(from: &[u8], at: usize) -> Option<u32> {
    let bytes = from.get(at..at + 4)?;

    Some(u32::from_ne_bytes(bytes.try_into().ok()?))
}

//! Starts the desktop of a chat for Runtime.

#![cfg(target_os = "linux")]

#[cfg(test)]
mod tests;

use std::{
    fs::{self, Permissions},
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::{UnixListener, UnixStream as BlockingStream},
        },
    },
    path::{Path, PathBuf},
    process::Stdio,
};

use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags,
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketType, recvmsg, sendmsg, sockopt,
};
use tokio::{io::Interest, net::UnixStream, process::Command};

const APART: [&str; 11] = [
    "--unshare-all",
    // The kernel then ends everything with the service, however that ends.
    "--as-pid-1",
    "--ro-bind",
    "/",
    "/",
    "--proc",
    "/proc",
    "--dev",
    "/dev",
    "--tmpfs",
    "/tmp",
];

pub struct DesktopLaunch {
    /// The program `runtime_sandbox`.
    pub sandbox: PathBuf,
    /// Without one, nothing keeps an agent of the same user from the screen.
    pub bubblewrap: Option<PathBuf>,
    /// Where the chat's programs find the desktop, as their `WAYLAND_DISPLAY`. At most
    /// 107 bytes, in a folder that no other chat may change.
    pub display: PathBuf,
    pub sway: PathBuf,
    pub wayvnc: PathBuf,
}

/// Ends the desktop when dropped.
pub struct DesktopGuard {
    control: UnixStream,
    display: PathBuf,
    /// Another desktop of the chat can have a socket at that path by now.
    socket: (u64, u64),
}

fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let found = fs::symlink_metadata(path)?;

    Ok((found.dev(), found.ino()))
}

impl Drop for DesktopGuard {
    fn drop(&mut self) {
        if identity(&self.display).is_ok_and(|found| found == self.socket) {
            let _ = fs::remove_file(&self.display);
        }
    }
}

impl DesktopLaunch {
    /// Returns the RFB connection to the screen, which only Runtime may have. Dropping
    /// the future ends what has started.
    pub async fn launch(&self) -> io::Result<(UnixStream, DesktopGuard)> {
        let removed = fs::remove_file(&self.display);
        if let Err(error) = removed
            && error.kind() != io::ErrorKind::NotFound
        {
            return Err(error);
        }

        let listener = UnixListener::bind(&self.display)?;
        let (control, input) = BlockingStream::pair()?;
        control.set_nonblocking(true)?;
        let guard = DesktopGuard {
            control: UnixStream::from_std(control)?,
            display: self.display.clone(),
            socket: identity(&self.display)?,
        };
        fs::set_permissions(&self.display, Permissions::from_mode(0o600))?;
        send_descriptor(&guard.control, listener.as_fd())?;

        let mut service = match &self.bubblewrap {
            Some(bubblewrap) => {
                let mut service = Command::new(bubblewrap);
                service.args(APART).arg("--").arg(&self.sandbox);

                service
            }
            None => Command::new(&self.sandbox),
        };
        service
            .arg("desktop-service")
            .arg(&self.sway)
            .arg(&self.wayvnc)
            // Ctrl-C in the terminal of the server is not for the desktop.
            .process_group(0)
            .current_dir("/")
            .env_clear()
            .stdin(OwnedFd::from(input))
            .stdout(Stdio::null())
            // What Sway and WayVNC say can hold names of windows, which no log may keep.
            .stderr(Stdio::null())
            .spawn()?;
        // It holds the other end open, which would hide that the desktop has ended.
        drop(service);

        let screen = guard
            .control
            .async_io(Interest::READABLE, || receive_descriptor(&guard.control))
            .await?
            .ok_or_else(|| io::Error::other("its service ended early"))?;
        if sockopt::socket_domain(&screen)? != AddressFamily::UNIX
            || sockopt::socket_type(&screen)? != SocketType::STREAM
        {
            return Err(unexpected());
        }

        let screen = BlockingStream::from(screen);
        screen.set_nonblocking(true)?;

        Ok((UnixStream::from_std(screen)?, guard))
    }
}

#[doc(hidden)]
pub fn send_descriptor(control: impl AsFd, descriptor: BorrowedFd<'_>) -> io::Result<()> {
    let descriptors = [descriptor];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !ancillary.push(SendAncillaryMessage::ScmRights(&descriptors)) {
        return Err(unexpected());
    }

    sendmsg(
        control,
        &[IoSlice::new(&[1])],
        &mut ancillary,
        SendFlags::NOSIGNAL,
    )?;

    Ok(())
}

/// `None` once the other end is closed. What it says instead of a descriptor is the error.
#[doc(hidden)]
pub fn receive_descriptor(control: impl AsFd) -> io::Result<Option<OwnedFd>> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let mut said = [0; 1024];
    let message = recvmsg(
        control,
        &mut [IoSliceMut::new(&mut said)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    let bytes = message.bytes;
    if bytes == 0 {
        return Ok(None);
    }

    if message.flags.contains(ReturnFlags::CTRUNC) {
        return Err(unexpected());
    }

    let received = ancillary.drain().find_map(|message| match message {
        RecvAncillaryMessage::ScmRights(mut descriptors) => descriptors.next(),
        _ => None,
    });

    received
        .map(Some)
        .ok_or_else(|| io::Error::other(String::from_utf8_lossy(&said[..bytes])))
}

fn unexpected() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The desktop sent something unexpected",
    )
}

//! What the supervisor and the helper tell each other, with the descriptors that belong
//! to it. One packet is one message.

use std::{
    io::{self, IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

use rustix::{
    io::Errno,
    net::{
        RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const LONGEST: usize = 4096;
const MOST_DESCRIPTORS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Connect,
    Bind,
    Listen { waiting: i32 },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToHelper {
    /// Comes with the socket and the folder that the program is in.
    Call {
        id: u64,
        action: Action,
        address: Vec<u8>,
        umask: u32,
    },
    May {
        id: u64,
        may: bool,
    },
    /// The program was interrupted, or has ended.
    Stop {
        id: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum FromHelper {
    Ready,
    /// The socket of the call is now at what comes with this.
    Made {
        id: u64,
    },
    /// May the call connect to what comes with this?
    Asks {
        id: u64,
    },
    Done {
        id: u64,
        error: i32,
    },
}

pub fn send(
    channel: impl AsFd,
    message: &impl Serialize,
    descriptors: &[BorrowedFd<'_>],
) -> io::Result<()> {
    send_with(channel, message, descriptors, SendFlags::empty())
}

/// Fails with `WouldBlock` if the other end has too much to read already.
pub fn send_at_once(channel: impl AsFd, message: &impl Serialize) -> io::Result<()> {
    send_with(channel, message, &[], SendFlags::DONTWAIT)
}

fn send_with(
    channel: impl AsFd,
    message: &impl Serialize,
    descriptors: &[BorrowedFd<'_>],
    flags: SendFlags,
) -> io::Result<()> {
    let text = serde_json::to_vec(message)?;
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_DESCRIPTORS))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    if !descriptors.is_empty() {
        let fits = ancillary.push(SendAncillaryMessage::ScmRights(descriptors));
        assert!(fits, "a message has at most {MOST_DESCRIPTORS} descriptors");
    }

    let text = [IoSlice::new(&text)];
    sendmsg(channel, &text, &mut ancillary, SendFlags::NOSIGNAL | flags)?;

    Ok(())
}

/// `None` once the other end is closed.
pub fn receive<T: DeserializeOwned>(channel: impl AsFd) -> io::Result<Option<(T, Vec<OwnedFd>)>> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_DESCRIPTORS))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let mut text = [0; LONGEST];
    let length = loop {
        let mut text = [IoSliceMut::new(&mut text)];
        let received = recvmsg(&channel, &mut text, &mut ancillary, RecvFlags::CMSG_CLOEXEC);
        match received {
            Err(Errno::INTR) => {}
            received => break received?.bytes,
        }
    };
    if length == 0 {
        return Ok(None);
    }

    let mut descriptors = Vec::new();
    for received in ancillary.drain() {
        if let RecvAncillaryMessage::ScmRights(received) = received {
            descriptors.extend(received);
        }
    }

    Ok(Some((
        serde_json::from_slice(&text[..length])?,
        descriptors,
    )))
}

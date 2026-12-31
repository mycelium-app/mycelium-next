use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

use crate::memory;

/// The largest question or answer: 256 MiB.
pub const MAX_MESSAGE: usize = 256 * 1024 * 1024;

/// Which stream goes first when a connection cannot carry everything at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Priority {
    /// Bulk copies.
    Low = 0,
    /// Chats, and anything a person is waiting for.
    Normal = 1,
    /// Votes.
    High = 2,
}

impl Priority {
    pub(crate) fn from_byte(byte: u8) -> Option<Self> {
        [Self::Low, Self::Normal, Self::High]
            .into_iter()
            .find(|priority| *priority as u8 == byte)
    }
}

/// Two-way and reliable. Both directions have the priority it was opened with.
#[derive(Debug)]
pub struct Stream {
    pub send: SendStream,
    pub recv: RecvStream,
}

impl Stream {
    /// What [`Mesh::ask`](crate::Mesh::ask) sent on this stream. A question
    /// that was cut off is an error.
    pub async fn question(&mut self) -> io::Result<Vec<u8>> {
        self.read_message().await
    }

    /// Answers the question, which need not have been read. Fails if the asker
    /// no longer waits and the answer is too long to be on its way already.
    pub async fn answer(mut self, answer: &[u8]) -> io::Result<()> {
        self.write_message(answer).await
    }

    /// Sends one message of a longer exchange, with its length in front.
    pub async fn write_message(&mut self, message: &[u8]) -> io::Result<()> {
        if message.len() > MAX_MESSAGE {
            return Err(io::ErrorKind::FileTooLarge.into());
        }

        self.send.write_u32(message.len() as u32).await?;
        self.send.write_all(message).await
    }

    /// The next message of a longer exchange.
    pub async fn read_message(&mut self) -> io::Result<Vec<u8>> {
        let length = self.recv.read_u32().await? as usize;

        if length > MAX_MESSAGE {
            return Err(io::ErrorKind::FileTooLarge.into());
        }

        let mut message = Vec::new();
        let mut announced = (&mut self.recv).take(length as u64);
        announced.read_to_end(&mut message).await?;

        if message.len() < length {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }

        Ok(message)
    }
}

/// Shutting it down tells the other side that everything was sent. So does
/// dropping it.
#[derive(Debug)]
pub struct SendStream(pub(crate) SendHalf);

/// Ends when the other side has sent everything. A lost connection is an
/// error, never an end.
#[derive(Debug)]
pub struct RecvStream(pub(crate) RecvHalf);

#[derive(Debug)]
pub(crate) enum SendHalf {
    Iroh(::iroh::endpoint::SendStream),
    Memory(memory::SendPipe),
}

#[derive(Debug)]
pub(crate) enum RecvHalf {
    Iroh(::iroh::endpoint::RecvStream),
    Memory(memory::RecvPipe),
}

impl SendStream {
    pub(crate) fn set_priority(&self, priority: Priority) -> io::Result<()> {
        match &self.0 {
            SendHalf::Iroh(stream) => stream
                .set_priority(i32::from(priority as u8))
                .map_err(io::Error::other),
            SendHalf::Memory(_) => Ok(()),
        }
    }
}

impl AsyncWrite for SendStream {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.get_mut().0 {
            SendHalf::Iroh(stream) => AsyncWrite::poll_write(Pin::new(stream), context, bytes),
            SendHalf::Memory(stream) => Pin::new(stream).poll_write(context, bytes),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            SendHalf::Iroh(stream) => AsyncWrite::poll_flush(Pin::new(stream), context),
            SendHalf::Memory(stream) => Pin::new(stream).poll_flush(context),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            SendHalf::Iroh(stream) => AsyncWrite::poll_shutdown(Pin::new(stream), context),
            SendHalf::Memory(stream) => Pin::new(stream).poll_shutdown(context),
        }
    }
}

impl AsyncRead for RecvStream {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.get_mut().0 {
            RecvHalf::Iroh(stream) => AsyncRead::poll_read(Pin::new(stream), context, buffer),
            RecvHalf::Memory(stream) => Pin::new(stream).poll_read(context, buffer),
        }
    }
}

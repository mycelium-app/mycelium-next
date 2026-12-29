use std::io;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest line the keeper carries in either direction.
pub const MAX_LINE_BYTES: usize = 256 * 1024 * 1024;

pub(crate) const MAX_HEAD_BYTES: usize = 1024 * 1024;
pub(crate) const LENGTHS_BYTES: usize = 8;
const READ_BYTES: usize = 64 * 1024;

pub(crate) struct Lengths {
    pub head: usize,
    pub body: usize,
}

impl Lengths {
    pub fn parse(bytes: [u8; LENGTHS_BYTES]) -> io::Result<Self> {
        let [a, b, c, d, e, f, g, h] = bytes;
        let lengths = Self {
            head: u32::from_le_bytes([a, b, c, d]) as usize,
            body: u32::from_le_bytes([e, f, g, h]) as usize,
        };
        if lengths.head > MAX_HEAD_BYTES || lengths.body > MAX_LINE_BYTES {
            return Err(invalid("a frame is longer than allowed"));
        }

        Ok(lengths)
    }

    pub fn total(&self) -> usize {
        self.head + self.body
    }
}

pub(crate) fn encode_head(head: &impl Serialize, body_length: usize) -> io::Result<Vec<u8>> {
    let json = serde_json::to_vec(head)?;
    if json.len() > MAX_HEAD_BYTES || body_length > MAX_LINE_BYTES {
        return Err(invalid("a frame is longer than allowed"));
    }

    let mut bytes = Vec::with_capacity(LENGTHS_BYTES + json.len());
    bytes.extend((json.len() as u32).to_le_bytes());
    bytes.extend((body_length as u32).to_le_bytes());
    bytes.extend(json);

    Ok(bytes)
}

pub(crate) async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    head: &impl Serialize,
    body: &[u8],
) -> io::Result<()> {
    stream.write_all(&encode_head(head, body.len())?).await?;
    stream.write_all(body).await
}

/// Reads frames. Dropping an unfinished `next` loses nothing.
pub(crate) struct FrameReader<S> {
    stream: S,
    buffer: Vec<u8>,
    taken: usize,
}

impl<S: AsyncRead + Unpin> FrameReader<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
            taken: 0,
        }
    }

    /// The next frame, or nothing when the other side has left.
    pub async fn next<H: DeserializeOwned>(&mut self) -> io::Result<Option<(H, Vec<u8>)>> {
        loop {
            if let Some(frame) = self.take_frame()? {
                return Ok(Some(frame));
            }

            self.buffer.drain(..self.taken);
            self.taken = 0;
            if self.buffer.is_empty() {
                self.buffer.shrink_to(READ_BYTES);
            }

            self.buffer.reserve(READ_BYTES);
            let read = self.stream.read_buf(&mut self.buffer).await?;
            if read == 0 {
                return Ok(None);
            }
        }
    }

    fn take_frame<H: DeserializeOwned>(&mut self) -> io::Result<Option<(H, Vec<u8>)>> {
        let unread = &self.buffer[self.taken..];
        let Some(lengths) = unread.first_chunk::<LENGTHS_BYTES>() else {
            return Ok(None);
        };
        let lengths = Lengths::parse(*lengths)?;
        let body_start = LENGTHS_BYTES + lengths.head;
        let end = LENGTHS_BYTES + lengths.total();
        if unread.len() < end {
            return Ok(None);
        }

        let head = serde_json::from_slice(&unread[LENGTHS_BYTES..body_start])?;
        let body = unread[body_start..end].to_vec();
        self.taken += end;

        Ok(Some((head, body)))
    }
}

pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

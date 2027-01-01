//! The desktop of a chat, on a connection of its own.

use std::{io, path::Path, sync::Arc, time::Duration};

pub use runtime_protocol::desktop::Frame;
use runtime_protocol::{
    app,
    client::RequestError,
    command::{Command, CommandError, FromClient, FromServer, VERSION},
    desktop::{Event, Request, State},
    id::ChatId,
};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader,
    },
    net::UnixStream,
    sync::{mpsc, watch},
    time::timeout,
};

const HELLO_WITHIN: Duration = Duration::from_secs(5);
const LONGEST_LINE: u64 = 64 * 1024;
const LARGEST_FRAME: usize = 256 * 1024 * 1024;

/// An open desktop. It closes when this is dropped.
pub struct Desktop {
    pub requests: mpsc::UnboundedSender<Request>,
    /// Ends when the desktop closes. After [`Update::Refused`] nothing follows.
    pub updates: mpsc::UnboundedReceiver<Update>,
    /// The newest frame, so a slow reader skips the others.
    pub frames: watch::Receiver<Option<Frame>>,
}

/// The other end of a [`Desktop`].
pub struct Served {
    pub chat: ChatId,
    pub requests: mpsc::UnboundedReceiver<Request>,
    pub updates: mpsc::UnboundedSender<Update>,
    pub frames: watch::Sender<Option<Frame>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Update {
    State {
        state: State,
        has_control: bool,
    },
    /// A request was refused, or why the desktop failed, for a person to read. Whoever
    /// opens a desktop that failed gets the reason too.
    Error(String),
    /// The desktop did not open.
    Refused(CommandError),
}

impl Desktop {
    pub(crate) fn new(chat: ChatId) -> (Self, Served) {
        let (requests, asked) = mpsc::unbounded_channel();
        let (says, updates) = mpsc::unbounded_channel();
        let (shows, frames) = watch::channel(None);
        let desktop = Self {
            requests,
            updates,
            frames,
        };
        let served = Served {
            chat,
            requests: asked,
            updates: says,
            frames: shows,
        };
        (desktop, served)
    }
}

/// Opens a desktop with `command`, and serves it until one of the ends is gone.
pub(crate) async fn serve(socket: &Path, command: app::Command, served: Served) {
    if let Ok(stream) = UnixStream::connect(socket).await {
        let (read, write) = stream.into_split();
        serve_over(read, write, command, served).await;
    }
}

/// Does the same over any two streams to a server that has read nothing yet.
pub async fn serve_over(
    read: impl AsyncRead + Unpin,
    write: impl AsyncWrite + Unpin,
    command: app::Command,
    mut served: Served,
) {
    let opened = tokio::select! {
        opened = open(read, write, command) => opened,
        () = served.updates.closed() => return,
    };
    let (read, write) = match opened {
        Ok(connection) => connection,
        Err(RequestError::Refused(error)) => {
            let _ = served.updates.send(Update::Refused(error));
            return;
        }
        Err(RequestError::Disconnected) => return,
    };
    let Served {
        requests,
        updates,
        frames,
        ..
    } = &mut served;
    tokio::select! {
        _ = pass_on(write, requests) => {}
        _ = receive(read, updates, frames) => {}
        () = updates.closed() => {}
    }
}

async fn open<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    read: R,
    mut write: W,
    command: app::Command,
) -> Result<(BufReader<R>, W), RequestError> {
    let lost = |_: io::Error| RequestError::Disconnected;
    let mut read = BufReader::new(read);
    let hello = FromClient::Hello { version: VERSION };
    write_line(&mut write, &hello).await.map_err(lost)?;
    let hello = timeout(HELLO_WITHIN, read_line(&mut read)).await;
    let hello = hello.map_err(|_| RequestError::Disconnected)?;
    if !matches!(
        hello.map_err(lost)?,
        Some(FromServer::Hello { version: VERSION })
    ) {
        return Err(RequestError::Disconnected);
    }

    let command = Command::App(command);
    let request = FromClient::Request { id: 1, command };
    write_line(&mut write, &request).await.map_err(lost)?;
    match read_line(&mut read).await.map_err(lost)? {
        Some(FromServer::Answer { result, .. }) => {
            result.map_err(RequestError::Refused)?;
            Ok((read, write))
        }
        _ => Err(RequestError::Disconnected),
    }
}

async fn pass_on(
    mut write: impl AsyncWrite + Unpin,
    requests: &mut mpsc::UnboundedReceiver<Request>,
) -> io::Result<()> {
    while let Some(request) = requests.recv().await {
        write_line(&mut write, &request).await?;
    }

    Ok(())
}

async fn receive(
    mut read: impl AsyncBufRead + Unpin,
    updates: &mpsc::UnboundedSender<Update>,
    frames: &watch::Sender<Option<Frame>>,
) -> io::Result<()> {
    while let Some(event) = read_line(&mut read).await? {
        let update = match event {
            Event::State { state, has_control } => Update::State { state, has_control },
            Event::Error { message } => Update::Error(message),
            Event::Frame { width, height } => {
                let size = usize::from(width) * usize::from(height) * 4;
                if size > LARGEST_FRAME {
                    return Err(io::ErrorKind::InvalidData.into());
                }

                let mut pixels = vec![0; size];
                read.read_exact(&mut pixels).await?;
                let pixels = Arc::from(pixels);
                frames.send_replace(Some(Frame {
                    width,
                    height,
                    pixels,
                }));
                continue;
            }
        };
        let _ = updates.send(update);
    }

    Ok(())
}

async fn write_line(
    write: &mut (impl AsyncWrite + Unpin),
    message: &impl Serialize,
) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    write.write_all(&line).await
}

/// `None` once the other end is gone.
async fn read_line<T: DeserializeOwned>(
    read: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<T>> {
    let mut line = String::new();
    let mut limited = read.take(LONGEST_LINE);
    limited.read_line(&mut line).await?;
    if line.is_empty() {
        return Ok(None);
    }

    if !line.ends_with('\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }

    Ok(Some(serde_json::from_str(&line)?))
}

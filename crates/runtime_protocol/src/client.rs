use std::{
    collections::HashMap,
    env, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, oneshot},
    time::timeout,
};

use crate::command::{Command, CommandError, FromClient, FromServer, Reply, VERSION};

/// The environment variable that moves the folder of the server's sockets.
pub const RUNTIME_FOLDER_VARIABLE: &str = "MYCELIUM_RUNTIME_RUNTIME_DIR";

const HELLO_WITHIN: Duration = Duration::from_secs(5);

/// The folder of the server's sockets, unless the server was told another
/// one. `None` if the system does not say where sockets go.
pub fn runtime_folder() -> Option<PathBuf> {
    let chosen = env::var_os(RUNTIME_FOLDER_VARIABLE).map(PathBuf::from);
    chosen.or_else(|| {
        let folder = env::var_os("XDG_RUNTIME_DIR")?;
        Some(PathBuf::from(folder).join("mycelium-runtime"))
    })
}

/// The socket that clients connect to.
pub fn socket_in(runtime_folder: &Path) -> PathBuf {
    runtime_folder.join("server.sock")
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("Mycelium Runtime is not running")]
    NotRunning(#[source] io::Error),
    #[error("the connection to Mycelium Runtime failed")]
    Failed(#[from] io::Error),
    #[error(
        "this program and the running Mycelium Runtime are different versions. Restart Runtime"
    )]
    DifferentVersion {
        server: u32,
        /// The server's process ID, if the connection tells it.
        process: Option<i32>,
    },
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum RequestError {
    #[error("{}", .0.message)]
    Refused(CommandError),
    /// Whether the command was carried out is not known. It is safe to send again.
    #[error("the connection to Mycelium Runtime was lost")]
    Disconnected,
}

/// A connection to the server on this machine. Clones share it.
///
/// It does not reconnect: when it is lost, no more messages arrive and every
/// open request fails.
#[derive(Clone)]
pub struct Client {
    lines: mpsc::UnboundedSender<String>,
    open: Arc<Mutex<OpenRequests>>,
}

type Answer = Result<Reply, CommandError>;

#[derive(Default)]
struct OpenRequests {
    last_id: u64,
    disconnected: bool,
    waiting: HashMap<u64, oneshot::Sender<Answer>>,
}

impl OpenRequests {
    fn disconnect(&mut self) {
        self.disconnected = true;
        self.waiting.clear();
    }
}

impl Client {
    /// Connects to a socket, and returns every message that is not an answer, in
    /// order. The channel closes when the connection is lost.
    pub async fn connect(
        socket: &Path,
    ) -> Result<(Self, mpsc::UnboundedReceiver<FromServer>), ConnectError> {
        let stream = UnixStream::connect(socket)
            .await
            .map_err(ConnectError::NotRunning)?;
        let process = stream.peer_cred().ok().and_then(|server| server.pid());
        let (reader, writer) = stream.into_split();
        let (messages, received) = mpsc::unbounded_channel();
        let on_message = move |message| {
            let _ = messages.send(message);
        };
        let connected = Self::over(reader, writer, on_message).await;
        let client = connected.map_err(|error| match error {
            ConnectError::DifferentVersion { server, .. } => {
                ConnectError::DifferentVersion { server, process }
            }
            error => error,
        })?;

        Ok((client, received))
    }

    /// Connects over any two streams. `on_message` gets every message that is not
    /// an answer, in order, and has returned before a later answer arrives. It is
    /// dropped when the connection is lost.
    pub async fn over(
        reader: impl AsyncRead + Unpin + Send + 'static,
        writer: impl AsyncWrite + Unpin + Send + 'static,
        on_message: impl FnMut(FromServer) + Send + 'static,
    ) -> Result<Self, ConnectError> {
        let mut reader = BufReader::new(reader);
        let (lines, to_write) = mpsc::unbounded_channel();
        let client = Self {
            lines,
            open: Arc::default(),
        };
        tokio::spawn(write_lines(writer, to_write, client.open.clone()));
        client.send(&FromClient::Hello { version: VERSION });
        let hello = timeout(HELLO_WITHIN, read_message(&mut reader))
            .await
            .map_err(io::Error::from)??;
        match hello {
            Some(FromServer::Hello { version: VERSION }) => {}
            None => return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()),
            Some(FromServer::Hello { version: server }) => {
                return Err(ConnectError::DifferentVersion {
                    server,
                    process: None,
                });
            }
            Some(_) => return Err(io::Error::from(io::ErrorKind::InvalidData).into()),
        }

        tokio::spawn(read_messages(reader, client.open.clone(), on_message));
        Ok(client)
    }

    /// Sends the command at once, so commands arrive in the order of these calls.
    pub fn request(
        &self,
        command: Command,
    ) -> impl Future<Output = Result<Reply, RequestError>> + Send + 'static {
        let (sender, answer) = oneshot::channel();
        let id = {
            let mut open = lock(&self.open);
            open.last_id += 1;
            let id = open.last_id;
            if !open.disconnected {
                open.waiting.insert(id, sender);
            }

            id
        };
        self.send(&FromClient::Request { id, command });
        async move {
            answer
                .await
                .map_err(|_| RequestError::Disconnected)?
                .map_err(RequestError::Refused)
        }
    }

    fn send(&self, message: &FromClient) {
        let line = serde_json::to_string(message).expect("messages are always valid JSON");
        let _ = self.lines.send(line + "\n");
    }
}

fn lock(open: &Mutex<OpenRequests>) -> MutexGuard<'_, OpenRequests> {
    open.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn write_lines(
    mut writer: impl AsyncWrite + Unpin,
    mut lines: mpsc::UnboundedReceiver<String>,
    open: Arc<Mutex<OpenRequests>>,
) {
    while let Some(line) = lines.recv().await {
        if writer.write_all(line.as_bytes()).await.is_err() || writer.flush().await.is_err() {
            lock(&open).disconnect();
            return;
        }
    }
}

async fn read_message(
    reader: &mut BufReader<impl AsyncRead + Unpin>,
) -> io::Result<Option<FromServer>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }

    serde_json::from_str(&line)
        .map(Some)
        .map_err(io::Error::from)
}

async fn read_messages(
    mut reader: BufReader<impl AsyncRead + Unpin>,
    open: Arc<Mutex<OpenRequests>>,
    mut on_message: impl FnMut(FromServer),
) {
    while let Ok(Some(message)) = read_message(&mut reader).await {
        if let FromServer::Answer { id, result } = message {
            let waiting = lock(&open).waiting.remove(&id);
            if let Some(waiting) = waiting {
                let _ = waiting.send(result);
            }
        } else {
            on_message(message);
        }
    }

    lock(&open).disconnect();
}

//! The `runtime_proxy` program of this machine, which outlives the server.

use std::{fs, io, path::PathBuf, process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use runtime_proxy::messages::{self, Command, Reply};
use rustix::{
    io::Errno,
    process::{Pid, Signal, kill_process},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::{UnixListener, UnixStream},
    process,
    sync::Mutex,
    time::{interval, timeout},
};

use crate::{blocking::blocking, files::write_private};

const STARTS_WITHIN: Duration = Duration::from_secs(10);
const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
/// A provider may take its time.
const PROVIDER_ANSWERS_WITHIN: Duration = Duration::from_secs(60);
const LOOK_AGAIN: Duration = Duration::from_millis(50);

pub struct Proxy {
    program: PathBuf,
    /// The server's folder for sockets.
    folder: PathBuf,
    /// Where the proxy keeps what each account's requests used.
    spending: PathBuf,
    /// Of this server, and of the proxy that belongs to it.
    version: String,
    /// The proxy that this server started last. It can be a child of the program.
    started: Mutex<Option<Pid>>,
}

struct Running {
    port: u16,
    version: String,
    process: Option<Pid>,
}

impl Proxy {
    pub fn new(program: PathBuf, folder: PathBuf, spending: PathBuf, version: &str) -> Self {
        Self {
            program,
            folder,
            spending,
            version: version.to_owned(),
            started: Mutex::default(),
        }
    }

    /// Where the proxy asks this server what a request may do. Only the server
    /// that has this folder may call it, because it takes over from an earlier one.
    pub fn listen(&self) -> Result<UnixListener> {
        let socket = self.questions();
        match fs::remove_file(&socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }

        Ok(UnixListener::bind(socket)?)
    }

    /// The port on 127.0.0.1 where agents send their requests. Starts the proxy
    /// if none runs. One that this server did not start and that runs from another
    /// program file than the one it would start is replaced, and first finishes its
    /// replies. If the files cannot be compared, one of another version is replaced.
    pub async fn port(&self) -> Result<u16> {
        let mut started = self.started.lock().await;
        let mut port_before = None;
        if let Ok(running) = self.running().await {
            let process = running.process;
            if process.is_some() && process == *started {
                return Ok(running.port);
            }

            let program = self.program.clone();
            let files = blocking(move || {
                let id = process?.as_raw_nonzero();
                let running = fs::read_link(format!("/proc/{id}/exe")).ok()?;
                Some((running, program.canonicalize().ok()?))
            })
            .await;
            let is_same_program = match files {
                Some((theirs, own)) => theirs == own,
                None => running.version == self.version,
            };
            if is_same_program {
                return Ok(running.port);
            }

            let process = process
                .context("the old proxy cannot be stopped, because its process is not known")?;
            match kill_process(process, Signal::TERM) {
                Ok(()) | Err(Errno::SRCH) => {}
                Err(error) => return Err(error.into()),
            }

            port_before = Some(running.port);
        }

        // Agents that still run know only the port that was used before.
        let port = self.start_again(port_before).await?;
        *started = self.running().await.ok().and_then(|it| it.process);
        let (file, text) = (self.port_file(), port.to_string());
        blocking(move || write_private(&file, text.as_bytes())).await?;
        Ok(port)
    }

    /// A connection for one [`Command`].
    pub async fn connect(&self) -> Result<UnixStream> {
        self.port().await?;
        Ok(UnixStream::connect(self.socket()).await?)
    }

    /// Sends a command that a provider has to answer.
    pub async fn ask(&self, command: &Command) -> Result<Reply> {
        let asked = async {
            let mut stream = BufReader::new(self.connect().await?);
            messages::write(&mut stream, command).await?;
            anyhow::Ok(messages::read(&mut stream).await?)
        };
        timeout(PROVIDER_ANSWERS_WITHIN, asked).await?
    }

    async fn running(&self) -> Result<Running> {
        timeout(ANSWERS_WITHIN, self.ask_for_status()).await?
    }

    async fn ask_for_status(&self) -> Result<Running> {
        let stream = UnixStream::connect(self.socket()).await?;
        let process = stream.peer_cred()?.pid().and_then(Pid::from_raw);
        let mut stream = BufReader::new(stream);
        messages::write(&mut stream, &Command::Status).await?;
        match messages::read(&mut stream).await? {
            Reply::Status { port, version } => Ok(Running {
                port,
                version,
                process,
            }),
            reply => bail!("the proxy answered {reply:?}"),
        }
    }

    /// On this port, or else the one that was written down.
    async fn start_again(&self, before: Option<u16>) -> Result<u16> {
        let saved = self.last_port().await;
        if let Some(port) = before.or(saved) {
            let mut tries = interval(LOOK_AGAIN);
            let started = timeout(STARTS_WITHIN, async {
                loop {
                    tries.tick().await;
                    if let Ok(port) = self.start(port).await {
                        return port;
                    }
                }
            });
            if let Ok(port) = started.await {
                return Ok(port);
            }
        }

        self.start(0).await
    }

    async fn start(&self, port: u16) -> Result<u16> {
        let mut process = process::Command::new(&self.program)
            .arg("--server")
            .arg(self.questions())
            .arg("--listen")
            .arg(self.socket())
            .arg("--spending")
            .arg(&self.spending)
            .args(["--port", &port.to_string()])
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .with_context(|| format!("{} could not be started", self.program.display()))?;
        let output = process.stdout.take().context("the proxy has no output")?;
        let mut line = String::new();
        let mut output = BufReader::new(output);
        timeout(STARTS_WITHIN, output.read_line(&mut line)).await??;
        line.trim()
            .parse()
            .context("runtime_proxy stopped before it was ready")
    }

    /// Where the proxy listens, or did before it stopped. Starts nothing.
    pub async fn last_port(&self) -> Option<u16> {
        let file = self.port_file();
        let saved = blocking(move || fs::read_to_string(file).ok()).await;
        saved.and_then(|port| port.parse().ok())
    }

    fn questions(&self) -> PathBuf {
        self.folder.join("proxy-questions.sock")
    }

    fn socket(&self) -> PathBuf {
        self.folder.join("proxy.sock")
    }

    fn port_file(&self) -> PathBuf {
        self.folder.join("proxy.port")
    }
}

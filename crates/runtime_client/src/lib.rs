//! The connection of an app to the Runtime on this computer, kept open on a
//! thread of its own.

pub mod app;
pub mod arguments;
pub mod browser;
pub mod channel;
pub mod desktop;
pub mod instance;

use std::{
    cmp::Ordering,
    env,
    fs::{self, DirBuilder, File},
    future::Future,
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, SystemTime},
};

use runtime_protocol::{
    app as protocol_app,
    client::{Client, ConnectError, RequestError},
    command::{Command, FromServer, Reply, VERSION},
    id::ChatId,
    mcp::Secret,
};
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use tokio::{
    net::UnixStream,
    process::{self, Child},
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};

use desktop::Desktop;

pub const SERVER: &str = "runtime_server";
const SERVER_LOG: &str = "runtime_server.log";
const BUILT: &str = "../share/mycelium-runtime/built";
const RETRY: Duration = Duration::from_millis(500);
const SLOW_START: Duration = Duration::from_secs(10);
const SLOW_STOP: Duration = Duration::from_secs(10);

pub type Answer = Result<Reply, RequestError>;

/// What the app asks of the connection.
#[allow(
    clippy::large_enum_variant,
    reason = "one is held at a time, so a box would save nothing"
)]
pub enum Request {
    Command {
        command: Command,
        answer: oneshot::Sender<Answer>,
    },
    /// Requests for a connection of their own, which closes when nobody can make
    /// any more.
    Apart(mpsc::UnboundedReceiver<Request>),
    /// Opens the desktop of a chat on a connection of its own.
    Desktop(desktop::Served),
    /// Answers with the whole address, once the browser comes back from a
    /// sign-in page to [`browser::RETURN_ADDRESS`]. Ends with its receiver.
    AwaitBrowser {
        answer: oneshot::Sender<Secret>,
    },
    StartRuntime,
    /// Stops a server older than this app's own, and starts that one.
    RestartRuntime,
}

/// What the connection tells the app.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "one is held at a time, so a box would save nothing"
)]
pub enum Update {
    Connected,
    /// The server that answered is older than the one of this app, but can be
    /// used.
    OtherServer(Lost),
    /// Runtime is being started or replaced.
    Connecting,
    /// It keeps trying to connect.
    Disconnected(Lost),
    Message(FromServer),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lost {
    /// For a person to read.
    pub reason: String,
    /// `None` if nothing the connection can do would help.
    pub remedy: Option<Remedy>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remedy {
    Start,
    Restart,
}

#[derive(Clone)]
pub struct Connection(mpsc::UnboundedSender<Request>);

impl Connection {
    /// A connection, and the requests made through it.
    pub fn new() -> (Self, mpsc::UnboundedReceiver<Request>) {
        let (requests, received) = mpsc::unbounded_channel();
        (Self(requests), received)
    }

    /// Requests are sent in the order they are made, whether or not the answer
    /// is awaited.
    pub fn request(&self, command: Command) -> impl Future<Output = Answer> + use<> {
        let (answer, received) = oneshot::channel();
        let _ = self.0.send(Request::Command { command, answer });
        async { received.await.unwrap_or(Err(RequestError::Disconnected)) }
    }

    /// Another connection to the same server. It closes when its last clone is
    /// dropped, and the server then gives up what it still waits for.
    pub fn apart(&self) -> Self {
        let (connection, requests) = Self::new();
        let _ = self.0.send(Request::Apart(requests));
        connection
    }

    /// Opens the desktop of a chat, for a person.
    pub fn desktop(&self, chat: ChatId) -> Desktop {
        let (desktop, served) = Desktop::new(chat);
        let _ = self.0.send(Request::Desktop(served));
        desktop
    }

    /// The address the browser comes back to. `None` if the connection is gone.
    pub fn browser_return(&self) -> impl Future<Output = Option<Secret>> + use<> {
        let (answer, received) = oneshot::channel();
        let _ = self.0.send(Request::AwaitBrowser { answer });
        async { received.await.ok() }
    }

    pub fn start_runtime(&self) {
        let _ = self.0.send(Request::StartRuntime);
    }

    pub fn restart_runtime(&self) {
        let _ = self.0.send(Request::RestartRuntime);
    }
}

/// Connects to the server at `socket`, and again whenever the connection is
/// lost. Starts `program`, the Runtime server, once if none is running.
pub fn open(
    socket: PathBuf,
    program: PathBuf,
) -> io::Result<(Connection, mpsc::UnboundedReceiver<Update>)> {
    let (connection, requests) = Connection::new();
    let (updates, received) = mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new()
        .name("runtime connection".to_owned())
        .spawn(move || runtime.block_on(keep_connected(&socket, program, requests, &updates)))?;

    Ok((connection, received))
}

async fn keep_connected(
    socket: &Path,
    program: PathBuf,
    mut requests: mpsc::UnboundedReceiver<Request>,
    updates: &mpsc::UnboundedSender<Update>,
) {
    let mut server = Server {
        program,
        folder: socket.parent().unwrap_or(Path::new("/")).to_owned(),
        wanted: true,
        started: None,
        replaced: false,
        stopping: None,
        start_failure: None,
        stop_failure: None,
    };
    loop {
        let connected = match server.is_stopping() {
            true => None,
            false => Some(Client::connect(socket).await),
        };
        let update = match connected {
            None => server
                .slow_to_stop()
                .map_or(Update::Connecting, Update::Disconnected),
            Some(Ok((client, messages))) => {
                server.answered();
                let other = server.older_than_own(socket).await;
                let _ = updates.send(Update::Connected);
                if let Some((_, reason)) = &other {
                    let _ = updates.send(Update::OtherServer(Lost {
                        reason: reason.clone(),
                        remedy: Some(Remedy::Restart),
                    }));
                }

                let other = other.map(|(process, _)| process);
                match serve(
                    &client,
                    messages,
                    &mut requests,
                    updates,
                    socket,
                    other.is_some(),
                )
                .await
                {
                    Ended::Lost => Update::Disconnected(Lost {
                        reason: "The connection to Mycelium Runtime was lost".to_owned(),
                        remedy: Some(Remedy::Start),
                    }),
                    Ended::Replaced => {
                        server.wanted = true;
                        server.stop(other);
                        Update::Connecting
                    }
                    Ended::Closed => return,
                }
            }
            Some(Err(error)) => server
                .take_care_of(error)
                .map_or(Update::Connecting, Update::Disconnected),
        };
        let _ = updates.send(update);

        if !wait(&mut requests, &mut server).await {
            return;
        }
    }
}

enum Ended {
    Lost,
    /// The person asked for this app's own server instead.
    Replaced,
    /// The app is gone.
    Closed,
}

async fn serve(
    client: &Client,
    mut messages: mpsc::UnboundedReceiver<FromServer>,
    requests: &mut mpsc::UnboundedReceiver<Request>,
    updates: &mpsc::UnboundedSender<Update>,
    socket: &Path,
    replaceable: bool,
) -> Ended {
    loop {
        tokio::select! {
            message = messages.recv() => match message {
                Some(message) => {
                    let _ = updates.send(Update::Message(message));
                }
                None => return Ended::Lost,
            },
            request = requests.recv() => match request {
                Some(Request::Command { command, answer }) => {
                    pass_on(client, command, answer);
                }
                Some(Request::Apart(requests)) => {
                    tokio::spawn(serve_apart(socket.to_owned(), requests));
                }
                Some(Request::Desktop(served)) => {
                    let socket = socket.to_owned();
                    let command = protocol_app::Command::OpenDesktop { chat: served.chat };
                    tokio::spawn(async move { desktop::serve(&socket, command, served).await });
                }
                Some(Request::AwaitBrowser { answer }) => {
                    tokio::spawn(browser::answer(answer));
                }
                Some(Request::RestartRuntime) if replaceable => return Ended::Replaced,
                Some(Request::StartRuntime | Request::RestartRuntime) => {}
                None => return Ended::Closed,
            },
        }
    }
}

fn pass_on(client: &Client, command: Command, answer: oneshot::Sender<Answer>) {
    let reply = client.request(command);
    tokio::spawn(async move {
        let _ = answer.send(reply.await);
    });
}

async fn serve_apart(socket: PathBuf, mut requests: mpsc::UnboundedReceiver<Request>) {
    let Ok((client, _messages)) = Client::connect(&socket).await else {
        return;
    };

    while let Some(request) = requests.recv().await {
        if let Request::Command { command, answer } = request {
            pass_on(&client, command, answer);
        }
    }
}

/// Refuses commands until it is time to connect again. Returns whether the app
/// is still there.
async fn wait(requests: &mut mpsc::UnboundedReceiver<Request>, server: &mut Server) -> bool {
    let retry_at = Instant::now() + RETRY;
    loop {
        tokio::select! {
            () = sleep_until(retry_at) => return true,
            request = requests.recv() => match request {
                Some(Request::Command { answer, .. }) => {
                    let _ = answer.send(Err(RequestError::Disconnected));
                }
                Some(Request::Apart(_) | Request::Desktop(_)) => {}
                Some(Request::AwaitBrowser { answer }) => {
                    tokio::spawn(browser::answer(answer));
                }
                Some(Request::StartRuntime) => {
                    server.wanted = true;
                    return true;
                }
                Some(Request::RestartRuntime) => {
                    server.wanted = true;
                    server.replaced = true;
                    server.stop_failure = None;
                    return true;
                }
                None => return false,
            },
        }
    }
}

/// Runtime, if this app started it. It keeps running when the app closes.
struct Server {
    program: PathBuf,
    folder: PathBuf,
    wanted: bool,
    /// Until the app has connected to it.
    started: Option<Started>,
    /// The person asked to stop a server of an older version.
    replaced: bool,
    /// Until its process is gone.
    stopping: Option<Stopping>,
    /// Why the last start came to nothing.
    start_failure: Option<String>,
    /// Why an older server still runs although it was asked to stop.
    stop_failure: Option<String>,
}

struct Started {
    process: Child,
    since: Instant,
    /// Where its messages begin in the log, after those of earlier starts.
    messages_from: u64,
}

struct Stopping {
    process: Pid,
    since: Instant,
}

impl Server {
    /// Nothing is left to do about a server that this app can use.
    fn answered(&mut self) {
        self.wanted = false;
        self.started = None;
        self.replaced = false;
        self.stopping = None;
        self.start_failure = None;
    }

    /// The process of the server that answered, and what to say about it, if this
    /// app's own is newer.
    async fn older_than_own(&mut self, socket: &Path) -> Option<(i32, String)> {
        let failure = self.stop_failure.take();
        let server = UnixStream::connect(socket).await.ok()?;
        let process = server.peer_cred().ok()?.pid()?;
        match compare(process, &self.program)? {
            Ordering::Less => {}
            Ordering::Equal => return None,
            Ordering::Greater => {
                self.start_like(process);
                return None;
            }
        }

        let other = || "Mycelium Runtime is running a different version from this app".to_owned();
        Some((process, failure.unwrap_or_else(other)))
    }

    /// From now on starts the program that this newer server runs, so that this
    /// app never puts an older one in its place.
    fn start_like(&mut self, process: i32) {
        let newer = executable(process)
            .zip(self.program.file_name())
            .map(|(running, name)| running.with_file_name(name))
            .filter(|program| program.exists());
        if let Some(newer) = newer {
            self.program = newer;
        }
    }

    /// Whether a server that was asked to stop is still there.
    fn is_stopping(&mut self) -> bool {
        self.stopping
            .take_if(|stopping| test_kill_process(stopping.process).is_err());
        self.stopping.is_some()
    }

    fn slow_to_stop(&self) -> Option<Lost> {
        let stopping = self.stopping.as_ref()?;
        let process = stopping.process.as_raw_nonzero();
        (stopping.since.elapsed() > SLOW_STOP).then(|| Lost {
            reason: format!(
                "The older Mycelium Runtime does not stop. End its process, {process}, to go on"
            ),
            remedy: None,
        })
    }

    /// Starts or replaces the server if that was asked for. Returns what to
    /// tell the person, unless that is under way.
    fn take_care_of(&mut self, error: ConnectError) -> Option<Lost> {
        match error {
            ConnectError::NotRunning(_) => {
                self.replaced = false;
                self.stop_failure = None;
                let reason = match self.start_if_wanted() {
                    Ok(true) => return None,
                    Ok(false) => self.start_failure.clone().unwrap_or(error.to_string()),
                    Err(reason) => {
                        self.start_failure = Some(reason.clone());
                        reason
                    }
                };
                let remedy = Some(Remedy::Start);
                Some(Lost { reason, remedy })
            }
            ConnectError::DifferentVersion { server, process }
                if server < VERSION && self.replaced && self.stop(process) =>
            {
                None
            }
            ConnectError::DifferentVersion { server, process } => {
                self.wanted = false;
                self.replaced = false;
                self.start_failure = None;
                if server > VERSION {
                    if let Some(process) = process {
                        self.start_like(process);
                    }

                    let reason = "Mycelium Runtime is running a newer version. Close this app and open it again";
                    return Some(Lost {
                        reason: reason.to_owned(),
                        remedy: None,
                    });
                }

                let older = || "Mycelium Runtime is running an older version".to_owned();
                Some(Lost {
                    reason: self.stop_failure.clone().unwrap_or_else(older),
                    remedy: Some(Remedy::Restart),
                })
            }
            ConnectError::Failed(_) => Some(Lost {
                reason: error.to_string(),
                remedy: Some(Remedy::Start),
            }),
        }
    }

    /// The server outlives the app and its terminal, so it writes to a file.
    fn log_file(&self, log: &Path) -> io::Result<File> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.folder)?;
        File::options().append(true).create(true).open(log)
    }

    /// Returns whether it is starting, or why it cannot.
    fn start_if_wanted(&mut self) -> Result<bool, String> {
        let log = self.folder.join(SERVER_LOG);
        if let Some(server) = &mut self.started {
            match server.process.try_wait() {
                Ok(None) if server.since.elapsed() < SLOW_START => return Ok(true),
                Ok(None) => {
                    return Err(format!(
                        "Mycelium Runtime has started but does not answer. Its messages are in {}",
                        log.display()
                    ));
                }
                Ok(Some(status)) => {
                    let reason = last_line(&log, server.messages_from);
                    self.started = None;
                    return Err(match reason {
                        Some(reason) => format!("Mycelium Runtime could not start. {reason}"),
                        None => format!(
                            "Mycelium Runtime stopped while starting: {status}. Its messages are in {}",
                            log.display()
                        ),
                    });
                }
                Err(error) => return Err(error.to_string()),
            }
        }

        if !self.wanted {
            return Ok(false);
        }

        self.wanted = false;
        let started = self.log_file(&log).and_then(|messages| {
            let messages_from = messages.metadata()?.len();
            let process = process::Command::new(&self.program)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(messages)
                .process_group(0)
                .spawn()?;
            Ok(Started {
                process,
                since: Instant::now(),
                messages_from,
            })
        });
        match started {
            Ok(server) => {
                self.started = Some(server);
                Ok(true)
            }
            Err(error) => Err(format!(
                "{} could not start: {error}",
                self.program.display()
            )),
        }
    }

    /// Asks the older server that answered as `process` to stop. Returns whether
    /// it was asked.
    fn stop(&mut self, process: Option<i32>) -> bool {
        self.replaced = false;
        self.started = None;
        let stopped = match process.and_then(Pid::from_raw) {
            Some(process) => kill_process(process, Signal::TERM)
                .map(|()| process)
                .map_err(|error| error.to_string()),
            None => Err("its process is not known".to_owned()),
        };
        match stopped {
            Ok(process) => {
                let since = Instant::now();
                self.stopping = Some(Stopping { process, since });
                true
            }
            Err(error) => {
                self.stop_failure = Some(format!(
                    "The older Mycelium Runtime could not be stopped: {error}"
                ));
                false
            }
        }
    }
}

/// Whether the process runs an older or a newer build than the program in this
/// file. A build whose file is gone or replaced counts as older. `None` if that
/// cannot be told.
fn compare(process: i32, program: &Path) -> Option<Ordering> {
    if !program.is_absolute() {
        return None;
    }

    let running = executable(process)?;
    let own = program.canonicalize().ok()?;
    if !running.exists() {
        return Some(Ordering::Less);
    }

    if running.parent() == own.parent() {
        return Some(Ordering::Equal);
    }

    Some(built(&running)?.cmp(&built(&own)?))
}

fn executable(process: i32) -> Option<PathBuf> {
    fs::read_link(format!("/proc/{process}/exe")).ok()
}

/// The time its package names, in seconds since 1970, or else that of the file:
/// all files of a Nix package have the same time.
fn built(program: &Path) -> Option<SystemTime> {
    let named = fs::read_to_string(program.with_file_name(BUILT)).ok();
    let named = named.and_then(|seconds| seconds.trim().parse().ok());
    match named {
        Some(seconds) => SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(seconds)),
        None => fs::metadata(program).ok()?.modified().ok(),
    }
}

/// What a server that could not start said last.
fn last_line(log: &Path, from: u64) -> Option<String> {
    let mut file = File::open(log).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut messages = Vec::new();
    file.read_to_end(&mut messages).ok()?;
    let messages = String::from_utf8_lossy(&messages);
    let line = messages
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())?;
    Some(line.strip_prefix("Error: ").unwrap_or(line).to_owned())
}

/// The program of this name that is installed beside this app, or else the one
/// on `PATH`.
pub fn program(name: &str) -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|app| app.parent().map(|folder| folder.join(name)))
        .filter(|beside| beside.exists())
        .unwrap_or_else(|| PathBuf::from(name))
}

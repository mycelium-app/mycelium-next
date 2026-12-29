use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use thiserror::Error;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    process::Command,
    time::{Instant, sleep},
};

use crate::{
    frame::{self, FrameReader, MAX_LINE_BYTES, invalid},
    hold::SOCKET,
    launch::{Job, Launch, ProcessToStart, Report, StartFailure},
    moment::Deadline,
    program::START,
    protocol::{EntryKind, ToClient, ToKeeper, VERSION},
};

const PATIENCE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

/// How to run the `runtime_keeper` program.
#[derive(Clone, Debug)]
pub struct Keeper {
    command: Vec<OsString>,
}

#[derive(Debug, Error)]
pub enum StartError {
    #[error("the keeper program did not run: {0}")]
    Program(#[from] io::Error),
    #[error(transparent)]
    Refused(#[from] StartFailure),
}

#[derive(Debug, Error)]
pub enum AttachError {
    #[error(transparent)]
    Start(#[from] StartError),
    #[error("the keeper cannot be reached: {0}")]
    Connection(#[from] io::Error),
    /// Entries this client never saw are gone, because a client said they were
    /// saved. Attaching after `oldest_after` works.
    #[error("the entries up to {oldest_after} are no longer kept")]
    Trimmed { oldest_after: u64 },
    /// This is not the journal the client read before.
    #[error("the journal ends at entry {last}, before the one asked for")]
    Ahead { last: u64 },
    #[error("the keeper speaks version {0}, which is newer than this program")]
    NewerKeeper(u16),
}

/// The keeper left, or a newer client took over. Attaching again finds out.
#[derive(Debug, Error)]
#[error("the connection to the keeper ended")]
pub struct Disconnected(#[source] Option<io::Error>);

#[derive(Debug, Error)]
pub enum SendError {
    /// Nothing was sent.
    #[error("a line cannot contain a newline")]
    ContainsNewline,
    /// Nothing was sent.
    #[error("the line is longer than {MAX_LINE_BYTES} bytes")]
    TooLong,
    #[error(transparent)]
    Disconnected(#[from] Disconnected),
}

/// A connection to a keeper.
#[derive(Debug)]
pub struct Attachment {
    /// The last entry when the client attached. Up to here it is a replay.
    pub last: u64,
    /// The highest number a line for the process was recorded with, or zero.
    pub last_input: u64,
    pub sender: Sender,
    pub receiver: Receiver,
}

#[derive(Debug)]
pub struct Sender {
    stream: OwnedWriteHalf,
    writing: bool,
}

pub struct Receiver {
    frames: FrameReader<OwnedReadHalf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Entry(Entry),
    /// The answer to [`Sender::request_stderr`]: the end of standard error.
    Stderr(Vec<u8>),
}

/// One entry of the journal. Numbers start at 1 and only go up, also across
/// processes started in the same folder. They skip ahead when a process starts,
/// when a keeper was lost, and over entries lost when the machine went down.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub number: u64,
    pub kind: EntryKind,
    pub bytes: Vec<u8>,
}

impl Keeper {
    pub fn new(program: impl Into<OsString>) -> Self {
        Self::with_command([program.into()])
    }

    /// For running the program through another one. The arguments of the
    /// keeper are added at the end.
    pub fn with_command(command: impl IntoIterator<Item = OsString>) -> Self {
        Self {
            command: command.into_iter().collect(),
        }
    }

    /// Starts a process. It runs on when this program stops. Attach to talk to
    /// it.
    pub async fn start(&self, launch: Launch) -> Result<(), StartError> {
        self.run(&Job {
            folder: launch.folder.into_os_string(),
            wait_for_previous: launch.wait_for_previous,
            process: Some(ProcessToStart {
                program: launch.program,
                arguments: launch.arguments,
                working_folder: launch.working_folder.into_os_string(),
                environment: launch.environment,
                deadline: launch.deadline,
            }),
        })
        .await
    }

    /// Connects to the keeper of a folder and receives every entry after the
    /// given one: first those already recorded, then new ones. Zero asks for
    /// all of them.
    ///
    /// This works after the process ended too, and after the keeper itself was
    /// killed. A client that is already attached is disconnected.
    pub async fn attach(&self, folder: &Path, after: u64) -> Result<Attachment, AttachError> {
        let give_up = Instant::now() + PATIENCE;
        loop {
            match attach(folder, after).await {
                Err(AttachError::Connection(error)) if means_nobody_is_there(&error) => {}
                result => return result,
            }

            match self.serve_what_is_left(folder).await {
                Err(StartError::Refused(StartFailure::AlreadyRunning))
                    if Instant::now() < give_up =>
                {
                    sleep(POLL).await;
                }
                result => result?,
            }
        }
    }

    async fn serve_what_is_left(&self, folder: &Path) -> Result<(), StartError> {
        if !folder.is_dir() {
            return Err(StartFailure::NothingKept.into());
        }

        self.run(&Job {
            folder: folder.as_os_str().to_owned(),
            wait_for_previous: Duration::ZERO,
            process: None,
        })
        .await
    }

    async fn run(&self, job: &Job) -> Result<(), StartError> {
        let (program, arguments) = self
            .command
            .split_first()
            .ok_or_else(|| invalid("no command is given for the keeper"))?;
        let mut keeper = Command::new(program)
            .args(arguments)
            .arg(START)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let (Some(mut input), Some(output)) = (keeper.stdin.take(), keeper.stdout.take()) else {
            return Err(invalid("the keeper has no pipes").into());
        };
        let job = serde_json::to_vec(job).map_err(io::Error::from)?;
        input.write_all(&job).await?;
        drop(input);

        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).await?;
        match serde_json::from_str(&line) {
            Ok(Report::Ready { .. }) => Ok(()),
            Ok(Report::Failed(failure)) => Err(failure.into()),
            Err(_) => Err(StartFailure::Keeper.into()),
        }
    }
}

async fn attach(folder: &Path, after: u64) -> Result<Attachment, AttachError> {
    let (reader, mut writer) = connect(folder).await?.into_split();
    let mut frames = FrameReader::new(reader);
    let nobody = || io::Error::from(io::ErrorKind::ConnectionReset);
    let (greeting, _) = frames.next().await?.ok_or_else(nobody)?;
    match greeting {
        ToClient::Keeper { version } if version <= VERSION => {}
        ToClient::Keeper { version } => return Err(AttachError::NewerKeeper(version)),
        _ => return Err(invalid("the keeper did not say its version").into()),
    }

    frame::write(&mut writer, &ToKeeper::Attach { after }, &[]).await?;
    let (answer, _) = frames.next().await?.ok_or_else(nobody)?;
    match answer {
        ToClient::Attached { last, last_input } => Ok(Attachment {
            last,
            last_input,
            sender: Sender {
                stream: writer,
                writing: false,
            },
            receiver: Receiver { frames },
        }),
        ToClient::Trimmed { oldest_after } => Err(AttachError::Trimmed { oldest_after }),
        ToClient::Ahead { last } => Err(AttachError::Ahead { last }),
        _ => Err(invalid("the keeper did not answer").into()),
    }
}

/// A socket's path has a short limit, so on Linux the folder is reached through
/// an open handle.
#[cfg(target_os = "linux")]
async fn connect(folder: &Path) -> io::Result<UnixStream> {
    use std::os::fd::AsRawFd;

    let folder = std::fs::File::open(folder)?;
    let short = PathBuf::from(format!("/proc/self/fd/{}", folder.as_raw_fd()));

    UnixStream::connect(short.join(SOCKET)).await
}

#[cfg(not(target_os = "linux"))]
async fn connect(folder: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(PathBuf::from(folder).join(SOCKET)).await
}

fn means_nobody_is_there(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
    )
}

/// Dropping an unfinished call may leave half a message behind, so the
/// connection then counts as ended.
impl Sender {
    /// Sends one line to the process. A number at or below one that was already
    /// recorded is ignored, so a line can be sent again after reconnecting.
    /// Numbers start at 1 and only go up.
    ///
    /// The line is safe once its [`EntryKind::Input`] arrives. A line that
    /// arrives after the process ended is ignored and its number stays free.
    pub async fn send(&mut self, number: u64, line: &[u8]) -> Result<(), SendError> {
        if line.contains(&b'\n') {
            return Err(SendError::ContainsNewline);
        }

        if line.len() > MAX_LINE_BYTES {
            return Err(SendError::TooLong);
        }

        self.write(&ToKeeper::Send { number }, line).await?;

        Ok(())
    }

    /// Says that every entry up to this one is safe elsewhere, so the keeper
    /// may forget it. Once the last entry of an ended process is saved, the
    /// keeper leaves.
    pub async fn saved(&mut self, through: u64) -> Result<(), Disconnected> {
        self.write(&ToKeeper::Saved { through }, &[]).await
    }

    /// Replaces the deadline. Without one the process is never paused.
    pub async fn set_deadline(&mut self, deadline: Option<Deadline>) -> Result<(), Disconnected> {
        self.write(&ToKeeper::Deadline(deadline), &[]).await
    }

    /// Asks the process and everything it started to end, and kills what is
    /// left after `grace`. Zero, or a paused process, is killed at once.
    pub async fn stop(&mut self, grace: Duration) -> Result<(), Disconnected> {
        let grace_milliseconds = u64::try_from(grace.as_millis()).unwrap_or(u64::MAX);

        self.write(&ToKeeper::Stop { grace_milliseconds }, &[])
            .await
    }

    /// Asks for the end of standard error, which arrives as [`Event::Stderr`].
    pub async fn request_stderr(&mut self) -> Result<(), Disconnected> {
        self.write(&ToKeeper::Stderr, &[]).await
    }

    async fn write(&mut self, message: &ToKeeper, body: &[u8]) -> Result<(), Disconnected> {
        if self.writing {
            return Err(Disconnected(None));
        }

        self.writing = true;
        let written = frame::write(&mut self.stream, message, body).await;
        written.map_err(|error| Disconnected(Some(error)))?;
        self.writing = false;

        Ok(())
    }
}

impl Receiver {
    /// Waits for the next event. Dropping an unfinished call loses nothing.
    pub async fn next(&mut self) -> Result<Event, Disconnected> {
        let received = self.frames.next().await;
        let received = received.map_err(|error| Disconnected(Some(error)))?;
        let (message, bytes) = received.ok_or(Disconnected(None))?;
        match message {
            ToClient::Entry { number, kind } => Ok(Event::Entry(Entry {
                number,
                kind,
                bytes,
            })),
            ToClient::Stderr => Ok(Event::Stderr(bytes)),
            _ => Err(Disconnected(Some(invalid("the keeper sent something odd")))),
        }
    }
}

impl std::fmt::Debug for Receiver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Receiver").finish_non_exhaustive()
    }
}

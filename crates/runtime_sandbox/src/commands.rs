//! Runs the commands that have a rule, each in a sandbox of its own.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    env,
    ffi::OsString,
    fs, io,
    net::{SocketAddr, TcpStream as Connection},
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, bail};
use rustix::{
    fs::OFlags,
    process::{
        Pid, PidfdFlags, PidfdGetfdFlags, Signal, getpid, kill_process, pidfd_getfd, pidfd_open,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    process::Command,
    sync::{Semaphore, oneshot},
    time::timeout,
};

use crate::{
    namespace,
    nono::Nono,
    settings::Runner,
    stand_in::{Reply, Request},
    start::{BEFORE_THE_COMMAND, Start, parent_of},
};

const MAX_REQUEST: u64 = 16 * 1024 * 1024;
const TIME_TO_ASK: Duration = Duration::from_secs(10);

/// Requests that are still being read, before anybody checked their token.
static READING: Semaphore = Semaphore::const_new(8);

/// The policy's limits on memory and processes hold for each command by itself.
const MAX_RUNNING: usize = 64;

#[derive(Debug, Serialize, Deserialize)]
pub struct Commands {
    pub nono: Nono,
    /// Who holds each token.
    pub callers: BTreeMap<String, Runner>,
    pub rules: BTreeMap<String, Offered>,
    #[serde(skip)]
    pub running: Arc<Mutex<Started>>,
}

/// The commands that have not ended yet, by the process that stays with each.
type Started = HashMap<Pid, String>;

#[derive(Debug, Serialize, Deserialize)]
pub struct Offered {
    pub run_by: BTreeSet<Runner>,
    /// What the caller may set for it.
    pub environment: BTreeSet<String>,
    /// Read by this command alone.
    pub folder: PathBuf,
    pub profile: PathBuf,
    /// What runs in the sandbox. The file with the call follows it.
    pub start: Vec<OsString>,
    /// Whether somebody has to look after its sockets.
    pub is_supervised: bool,
}

impl Commands {
    pub async fn answer(&self, stream: TcpStream) -> anyhow::Result<()> {
        let caller = stream.peer_addr()?;
        let own = stream.local_addr()?;
        let mut stream = BufReader::new(stream);
        let mut line = Vec::new();
        let read = async {
            let _reading = READING.acquire().await?;
            let mut limited = (&mut stream).take(MAX_REQUEST);
            limited.read_until(b'\n', &mut line).await?;

            anyhow::Ok(())
        };
        timeout(TIME_TO_ASK, read).await??;
        let request: Request = serde_json::from_slice(&line).context("not a request")?;
        drop(line);
        let reply = tokio::select! {
            reply = self.run(request, caller, own) => reply,
            // The caller sends nothing more, so this is its end.
            _ = stream.read_u8() => return Ok(()),
        };
        let reply = reply.unwrap_or_else(|error| Reply::Refused(format!("{error:#}")));
        let mut line = serde_json::to_vec(&reply)?;
        line.push(b'\n');
        stream.write_all(&line).await?;

        Ok(())
    }

    /// Dropping this ends the command.
    async fn run(
        &self,
        mut request: Request,
        caller: SocketAddr,
        own: SocketAddr,
    ) -> anyhow::Result<Reply> {
        let name = request.command.clone();
        let runner = self.callers.get(&request.token).context("unknown caller")?;
        let rule = self.rules.get(&name);
        let rule = rule
            .filter(|rule| rule.run_by.contains(runner))
            .with_context(|| format!("the policy does not let this chat run {name} here"))?;
        let mut processes = namespace::called(request.process)?;
        // A command can give away its token, but not its place among the processes.
        if let Runner::Command(caller) = runner {
            processes.retain(|process| self.is_in(*process, caller));
            if processes.is_empty() {
                bail!("only {caller} itself may run {name} here");
            }
        }

        let taken = processes
            .into_iter()
            .map(|process| taken_over(process, request.connection, caller, own))
            .reduce(|taken, next| taken.or(next))
            .context("there is no such process")?;
        let [input, output, errors] =
            taken.with_context(|| format!("{name} cannot use this terminal or file"))?;

        request.call.environment.retain(|(name, _)| {
            let name = name.to_string_lossy();
            rule.environment.contains(name.as_ref())
        });
        let call = CallFile::write(&rule.folder, &serde_json::to_vec(&request.call)?)?;
        drop(request);
        let mut arguments = rule.start.clone();
        let options = [OsString::from("--call"), call.0.clone().into()];
        arguments.splice(BEFORE_THE_COMMAND..BEFORE_THE_COMMAND, options);
        let start = Start {
            nono: self.nono.clone(),
            profile: rule.profile.clone(),
            arguments,
            supervisors: rule.is_supervised.then(|| rule.folder.clone()),
            parent: std::process::id(),
        };
        let mut command = Command::new(env::current_exe()?);
        command
            .arg("command")
            .arg(serde_json::to_string(&start)?)
            .process_group(0)
            .stdin(input)
            .stdout(output)
            .stderr(errors);
        let mut running = self.start(command, name)?;
        let status = (&mut running.ended).await??;

        Ok(Reply::Ended(code(status)))
    }

    fn start(&self, mut command: Command, name: String) -> anyhow::Result<Running> {
        let mut running = locked(&self.running);
        if running.len() >= MAX_RUNNING {
            bail!("{MAX_RUNNING} commands are running. Start {name} again when one has ended");
        }

        let mut child = command.spawn()?;
        let process = child.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        let process = process.with_context(|| format!("{name} ended at once"))?;
        running.insert(process, name);

        let (sender, ended) = oneshot::channel();
        let all = Arc::clone(&self.running);
        tokio::spawn(async move {
            let status = child.wait().await;
            locked(&all).remove(&process);
            let _ = sender.send(status);
        });

        Ok(Running {
            all: Arc::clone(&self.running),
            process,
            ended,
        })
    }

    /// Whether `process` was started by a running `command`.
    fn is_in(&self, process: Pid, command: &str) -> bool {
        let running = locked(&self.running);
        let mut ancestors = std::iter::successors(Some(process), |process| parent_of(*process));

        ancestors.any(|ancestor| running.get(&ancestor).is_some_and(|name| name == command))
    }
}

/// The caller's own input, output and errors.
fn taken_over(
    process: Pid,
    connection: i32,
    caller: SocketAddr,
    own: SocketAddr,
) -> anyhow::Result<[Stdio; 3]> {
    // This process has copies of its callers' connections.
    if process == getpid() {
        bail!("the request comes from another process");
    }

    let id = process.as_raw_nonzero();
    let process = pidfd_open(process, PidfdFlags::empty())?;
    // Only a stand-in lends its files, and only on a connection that it made: one
    // that it was given stays open when a program starts, its own does not.
    let program = fs::metadata(format!("/proc/{id}/exe"))?;
    let own_program = fs::metadata("/proc/self/exe")?;
    let is_stand_in = (program.dev(), program.ino()) == (own_program.dev(), own_program.ino());
    let descriptor = fs::read_to_string(format!("/proc/{id}/fdinfo/{connection}"))?;
    let flags = descriptor
        .lines()
        .find_map(|line| line.strip_prefix("flags:"));
    let flags = u32::from_str_radix(flags.unwrap_or_default().trim(), 8)?;
    if !is_stand_in || flags & OFlags::CLOEXEC.bits() == 0 {
        bail!("the request comes from another process");
    }

    let take = |number: i32| pidfd_getfd(&process, number, PidfdGetfdFlags::empty());
    let connection = Connection::from(take(connection)?);
    // Any other process would lend its files to whoever names it.
    if connection.local_addr()? != caller || connection.peer_addr()? != own {
        bail!("the request comes from another process");
    }

    Ok([take(0)?.into(), take(1)?.into(), take(2)?.into()])
}

pub fn code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

static CALLS: AtomicU64 = AtomicU64::new(0);

struct CallFile(PathBuf);

impl CallFile {
    fn write(folder: &Path, call: &[u8]) -> anyhow::Result<Self> {
        let number = CALLS.fetch_add(1, Ordering::Relaxed);
        let file = Self(folder.join(format!("call-{number}")));
        fs::write(&file.0, call)?;

        Ok(file)
    }
}

impl Drop for CallFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Dropping this ends the command and all it started. It counts as running until
/// that is done.
struct Running {
    all: Arc<Mutex<Started>>,
    process: Pid,
    ended: oneshot::Receiver<io::Result<ExitStatus>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        let all = locked(&self.all);
        if all.contains_key(&self.process) {
            let _ = kill_process(self.process, Signal::TERM);
        }
    }
}

fn locked(all: &Mutex<Started>) -> MutexGuard<'_, Started> {
    all.lock().unwrap_or_else(PoisonError::into_inner)
}

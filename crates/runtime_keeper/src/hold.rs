use std::{
    collections::VecDeque,
    ffi::OsStr,
    fs,
    io::{self, BufRead, BufReader, Write},
    os::{fd::AsFd, unix::net::UnixStream},
    path::Path,
    process::ExitCode,
    sync::Arc,
    time::Duration,
};

use rustix::process::Signal;
use tokio::{
    io::AsyncReadExt,
    net::UnixListener,
    signal::unix::{Signal as Signals, SignalKind, signal},
    sync::{Mutex, mpsc, watch},
    task::JoinHandle,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    connection::{Order, Shared, accept},
    journal::{Journal, Record, StoredBody},
    launch::{Job, ProcessToStart, Report, StartFailure},
    moment::{Deadline, Moment},
    process::{FOLDER_VARIABLE, Pipes, Process, keep_errors, record_output, write_input},
    protocol::{Cause, Ended, EntryKind, Exit},
    tree::{Tree, kill_marked},
};

pub(crate) const SOCKET: &str = "socket";
const POLL: Duration = Duration::from_millis(5);
const LONGEST_WAIT_TO_LOOK_AT_THE_CLOCK: Duration = Duration::from_secs(1);
const LONGEST_PAUSING: Duration = Duration::from_secs(2);
const TIME_TO_END_AFTER_CLOSING_INPUT: Duration = Duration::from_secs(5);
const STAY_WITHOUT_CLIENT: Duration = Duration::from_secs(60);

/// Holds the process. Started by the guard, with a socket to it as standard
/// input and the folder's lock as standard output.
pub(crate) fn run() -> ExitCode {
    match try_run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn try_run() -> io::Result<()> {
    let mut guard = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let mut line = String::new();
    BufReader::new(&guard).read_line(&mut line)?;
    let job: Job = serde_json::from_str(&line)?;
    let _ = rustix::process::setsid();
    #[cfg(target_os = "linux")]
    rustix::process::set_child_subreaper(Some(rustix::process::getpid()))?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let started = start(job).await;
        let report = match &started {
            Ok((_, held)) => Report::Ready {
                group: held
                    .as_ref()
                    .map(|held| held.process.pid.as_raw_nonzero().get()),
            },
            Err(failure) => Report::Failed(failure.clone()),
        };
        let mut line = serde_json::to_vec(&report)?;
        line.push(b'\n');
        let _ = guard.write_all(&line);
        let Ok((mut served, held)) = started else {
            return Ok(());
        };

        guard.set_nonblocking(true)?;
        let guard = tokio::net::UnixStream::from_std(guard)?;
        let ended = match held {
            Some(held) => held.until_ended(&mut served, guard).await,
            None => served.last_entry().await,
        };
        served.until_dismissed(ended).await;
        let _ = fs::remove_file(SOCKET);

        Ok(())
    });
    runtime.shutdown_background();

    result
}

struct Served {
    shared: Arc<Shared>,
    orders: mpsc::UnboundedReceiver<Order>,
    child_changed: Signals,
    terminate: Signals,
    stay_without_client: Duration,
}

struct Held {
    process: Process,
    tree: Tree,
    deadline: Option<Deadline>,
    paused: bool,
    stop: Option<PlannedStop>,
    gone: watch::Sender<bool>,
    output: JoinHandle<()>,
    errors: JoinHandle<()>,
    input: JoinHandle<()>,
}

#[derive(Clone)]
struct PlannedStop {
    at: Instant,
    cause: Cause,
}

async fn start(job: Job) -> Result<(Served, Option<Held>), StartFailure> {
    let folder = Path::new(&job.folder);
    if job.process.is_none() && !Journal::exists(folder) {
        return Err(StartFailure::NothingKept);
    }

    while kill_marked(FOLDER_VARIABLE, &job.folder) {
        sleep(POLL).await;
    }

    let child_changed = signal(SignalKind::child()).map_err(|error| folder_failure(&error))?;
    let terminate = signal(SignalKind::terminate()).map_err(|error| folder_failure(&error))?;
    let journal = Journal::open(folder).map_err(|error| journal_failure(&error))?;
    let mut unrecorded_end = None;
    if let Some(lost) = journal.lost().await {
        let recorded = journal.append(vec![(lost.kind.clone(), Vec::new())]).await;
        match recorded {
            Ok(()) => {}
            Err(_) if job.process.is_none() => unrecorded_end = Some(lost),
            Err(error) => return Err(journal_failure(&error)),
        }
    }

    let listener = listen(folder).map_err(|error| folder_failure(&error))?;
    let (order, orders) = mpsc::unbounded_channel();
    let (input, lines) = mpsc::unbounded_channel();
    let (errors, kept_errors) = watch::channel(VecDeque::new());
    let shared = Arc::new(Shared {
        journal,
        orders: order,
        input,
        errors: kept_errors,
        unrecorded_end: watch::channel(unrecorded_end).0,
        saved: watch::channel(0).0,
        attached: watch::channel(false).0,
        newest: watch::channel(0).0,
        seat: Mutex::new(()),
    });
    let held = match &job.process {
        Some(process) => Some(
            start_process(
                process,
                &job.folder,
                &shared.journal,
                lines,
                errors,
                &shared,
            )
            .await?,
        ),
        None => None,
    };

    tokio::spawn(accept(listener, shared.clone()));

    let served = Served {
        shared,
        orders,
        child_changed,
        terminate,
        stay_without_client: STAY_WITHOUT_CLIENT,
    };

    Ok((served, held))
}

fn listen(folder: &Path) -> io::Result<UnixListener> {
    std::env::set_current_dir(folder)?;
    if let Err(error) = fs::remove_file(SOCKET)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error);
    }

    UnixListener::bind(SOCKET)
}

async fn start_process(
    wanted: &ProcessToStart,
    folder: &OsStr,
    journal: &Journal,
    lines: mpsc::UnboundedReceiver<StoredBody>,
    kept_errors: watch::Sender<VecDeque<u8>>,
    shared: &Shared,
) -> Result<Held, StartFailure> {
    let too_late = wanted
        .deadline
        .is_some_and(|deadline| deadline.pause_at.min(deadline.stop_at) <= Moment::now());
    if too_late {
        return Err(StartFailure::Process {
            error: "its deadline passed before it could start".to_owned(),
        });
    }

    let (mut process, pipes) =
        Process::start(wanted, folder).map_err(|error| process_failure(&error))?;
    let tree = Tree::new(Some(process.pid));
    let recorded = journal.append(vec![(EntryKind::Started, Vec::new())]).await;
    if let Err(error) = recorded {
        kill(&mut process, &tree).await;
        return Err(journal_failure(&error));
    }

    let Pipes {
        input,
        output,
        errors,
    } = pipes;
    let gone = watch::channel(false).0;
    let orders = shared.orders.clone();
    let orders_about_input = shared.orders.clone();
    let journal_for_input = journal.clone();
    let recording = record_output(output, journal.clone(), gone.subscribe());

    Ok(Held {
        tree,
        process,
        deadline: wanted.deadline,
        paused: false,
        stop: None,
        output: tokio::spawn(async move {
            if recording.await.is_err() {
                let _ = orders.send(Order::LineTooLong);
            }
        }),
        errors: tokio::spawn(keep_errors(errors, kept_errors, gone.subscribe())),
        input: tokio::spawn(async move {
            if write_input(input, lines).await.is_err() {
                journal_for_input.close_input().await;
                let _ = orders_about_input.send(Order::InputClosed);
            }
        }),
        gone,
    })
}

impl Held {
    /// Returns the number of the entry that records the end.
    async fn until_ended(mut self, served: &mut Served, guard: tokio::net::UnixStream) -> u64 {
        let journal = served.shared.journal.clone();
        let mut cause = self.until_it_must_end(served, guard).await;
        if cause == Cause::KeeperStopped {
            served.stay_without_client = Duration::ZERO;
        }

        journal.close_input().await;
        self.input.abort();
        let exit = kill(&mut self.process, &self.tree).await;
        self.gone.send_replace(true);
        let _ = self.output.await;
        let _ = self.errors.await;
        while let Ok(order) = served.orders.try_recv() {
            if matches!(order, Order::LineTooLong) {
                cause = Cause::LineTooLong;
            }
        }

        if let Some(failure) = journal_failure_cause(&journal) {
            cause = failure;
        }

        let ended = |cause| {
            EntryKind::Ended(Ended {
                exit: Some(exit),
                cause,
            })
        };
        let errors: Vec<u8> = served.shared.errors.borrow().iter().copied().collect();
        let recorded = journal.append(vec![(ended(cause), errors.clone())]).await;
        let position = journal.position().await;
        let Err(error) = recorded else {
            return position.last;
        };

        let cause = Cause::Journal {
            error: error.to_string(),
        };
        served.shared.unrecorded_end.send_replace(Some(Record {
            number: position.next,
            kind: ended(cause),
            body: errors,
        }));

        position.next
    }

    async fn until_it_must_end(
        &mut self,
        served: &mut Served,
        mut guard: tokio::net::UnixStream,
    ) -> Cause {
        let journal = served.shared.journal.clone();
        let mut journal_failure = journal.failure();
        loop {
            if self.process.reap().is_some() {
                return self.stop.take().map_or(Cause::Itself, |stop| stop.cause);
            }

            if let Some(cause) = journal_failure_cause(&journal) {
                return cause;
            }

            if let Err(cause) = self.meet_deadline(&journal).await {
                return cause;
            }

            let look_at_the_clock = self.next_look_at_the_clock();
            let stop = self.stop.clone();
            let stop_at = stop.as_ref().map(|stop| stop.at);
            tokio::select! {
                _ = served.child_changed.recv() => {}
                _ = served.terminate.recv() => return Cause::KeeperStopped,
                _ = guard.read_u8() => return Cause::KeeperStopped,
                () = async { sleep(look_at_the_clock.unwrap_or_default()).await },
                    if look_at_the_clock.is_some() => {}
                _ = journal_failure.changed() => {}
                () = async { sleep_until(stop_at.unwrap_or_else(Instant::now)).await },
                    if stop_at.is_some() => {
                        return stop.map_or(Cause::Stop, |stop| stop.cause);
                    }
                Some(order) = served.orders.recv() => {
                    if let Err(cause) = self.follow(order) {
                        return cause;
                    }
                }
            }
        }
    }

    fn follow(&mut self, order: Order) -> Result<(), Cause> {
        match order {
            Order::LineTooLong => return Err(Cause::LineTooLong),
            Order::InputClosed if self.stop.is_some() => {}
            Order::InputClosed => {
                self.stop = Some(PlannedStop {
                    at: Instant::now() + TIME_TO_END_AFTER_CLOSING_INPUT,
                    cause: Cause::Itself,
                });
            }
            Order::Deadline(deadline) => {
                self.check_stop_deadline()?;
                self.deadline = deadline;
            }
            Order::Stop { grace } if grace.is_zero() || self.paused => return Err(Cause::Stop),
            Order::Stop { grace } => {
                self.tree.signal(Signal::TERM);
                let at = Instant::now() + grace;
                let earlier = self.stop.as_ref().map(|stop| stop.at);
                self.stop = Some(PlannedStop {
                    at: earlier.map_or(at, |earlier| earlier.min(at)),
                    cause: Cause::Stop,
                });
            }
        }

        Ok(())
    }

    fn check_stop_deadline(&self) -> Result<(), Cause> {
        match self.deadline {
            Some(deadline) if deadline.stop_at <= Moment::now() => Err(Cause::Deadline),
            _ => Ok(()),
        }
    }

    async fn meet_deadline(&mut self, journal: &Journal) -> Result<(), Cause> {
        self.check_stop_deadline()?;
        let pause = self
            .deadline
            .is_some_and(|deadline| deadline.pause_at <= Moment::now());
        if pause == self.paused {
            return Ok(());
        }

        self.paused = pause;
        let kind = if pause {
            let give_up = Instant::now() + LONGEST_PAUSING;
            while self.tree.pause_running() && Instant::now() < give_up {
                sleep(POLL).await;
            }

            EntryKind::Paused
        } else {
            self.tree.resume();
            EntryKind::Resumed
        };
        let _ = journal.append(vec![(kind, Vec::new())]).await;

        journal_failure_cause(journal).map_or(Ok(()), Err)
    }

    /// The clock behind [`Moment`] runs while the machine sleeps and the one
    /// behind the timer does not, so it is looked at regularly.
    fn next_look_at_the_clock(&self) -> Option<Duration> {
        let deadline = self.deadline?;
        let next = if self.paused {
            deadline.stop_at
        } else {
            deadline.pause_at.min(deadline.stop_at)
        };

        Some(
            next.since(Moment::now())
                .min(LONGEST_WAIT_TO_LOOK_AT_THE_CLOCK),
        )
    }
}

impl Served {
    async fn last_entry(&self) -> u64 {
        let unrecorded = self.shared.unrecorded_end.borrow().clone();

        match unrecorded {
            Some(end) => end.number,
            None => self.shared.journal.position().await.last,
        }
    }

    /// Stays until a client has saved everything. Without a client it leaves
    /// after a while, or at once when it was told to stop, because the journal
    /// says the same.
    async fn until_dismissed(mut self, ended: u64) {
        let mut saved = self.shared.saved.subscribe();
        let mut attached = self.shared.attached.subscribe();
        loop {
            let alone = !*attached.borrow_and_update();
            tokio::select! {
                _ = saved.wait_for(|saved| *saved >= ended) => break,
                _ = self.terminate.recv() => break,
                () = sleep(self.stay_without_client), if alone => {
                    if self.end_is_recorded().await {
                        return;
                    }

                    self.stay_without_client = STAY_WITHOUT_CLIENT;
                }
                _ = attached.changed() => {}
                Some(_) = self.orders.recv() => {}
            }
        }

        self.end_is_recorded().await;
    }

    /// Tries again to record an end that could not be recorded before.
    async fn end_is_recorded(&self) -> bool {
        let unrecorded = self.shared.unrecorded_end.borrow().clone();
        let Some(end) = unrecorded else {
            return true;
        };

        let recorded = self.shared.journal.append(vec![(end.kind, end.body)]);

        recorded.await.is_ok()
    }
}

async fn kill(process: &mut Process, tree: &Tree) -> Exit {
    loop {
        let exit = process.reap();
        let found = tree.signal(Signal::KILL);
        if let Some(exit) = exit
            && !found
        {
            return exit;
        }

        sleep(POLL).await;
    }
}

fn journal_failure_cause(journal: &Journal) -> Option<Cause> {
    let error = journal.failure().borrow().clone()?;

    Some(Cause::Journal { error })
}

fn folder_failure(error: &io::Error) -> StartFailure {
    StartFailure::Folder {
        error: error.to_string(),
    }
}

fn journal_failure(error: &io::Error) -> StartFailure {
    StartFailure::Journal {
        error: error.to_string(),
    }
}

fn process_failure(error: &io::Error) -> StartFailure {
    StartFailure::Process {
        error: error.to_string(),
    }
}

//! One login for both apps. `standing` says which of them connects, and this does it.

use std::{
    fs,
    future::pending,
    io,
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::net::UnixStream as StdUnixStream,
    },
    path::{Path, PathBuf},
    time::Duration,
};

use runtime_protocol::{id::MachineId, notifications::Answered};
use runtime_viewer::{Ended, Guest, Member, MemberCopy, Phone, Signals};
use serde::{Deserialize, Serialize};
use tokio::{
    net::UnixStream,
    sync::{mpsc, watch},
    task::{JoinHandle, spawn_blocking},
    time::{Instant, sleep},
};

use crate::{
    place::{Place, lock},
    standing::{Login, Other, Question, Step, after_removal, step},
    system::Presence,
    unasked::Unasked,
};

/// Raise it only if an older app would take a message for another one. What is new and unknown
/// to it, it refuses anyway.
const VERSION: u32 = 1;
const RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(30);
/// An update of the other app may make it look gone for a moment.
const GONE_FOR: Duration = Duration::from_secs(10);
/// The app that holds the login if nothing else decides.
const FIRST: &str = "chat";

#[derive(Serialize, Deserialize)]
struct Message<T> {
    version: u32,
    says: T,
}

/// Cannot be printed, because it may hold the key.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// `copy` is that of a `Member`, with the key.
    Login {
        login: Login,
        copy: Option<String>,
    },
    Done,
    WhenUsed(Option<u64>),
    Shown(Answered),
    Unknown,
}

/// Where the person stands with the network, for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignedIn {
    /// The other app is asked first.
    Asking,
    /// The other app may have a login, and does not answer.
    NoAnswer,
    /// The other app is too old to share its login.
    NeedsUpdate,
    No,
    /// `run` changes when the window needs a new connection.
    Yes {
        machine: MachineId,
        run: u64,
    },
}

/// What this app keeps about its login, beside the login itself.
pub(crate) struct Own {
    file: PathBuf,
    network: PathBuf,
    login: Login,
    pub(crate) unasked: Unasked,
}

impl Own {
    pub(crate) fn open(folder: &Path) -> Self {
        let network = folder.join("network");
        let file = folder.join("login.json");
        let machine = Member::open(&network).unwrap_or_else(|error| {
            log::error!("the place in the network cannot be read: {error}");
            None
        });
        let machine = machine.map(|member| member.machine());
        let kept = fs::read(&file).ok();
        let kept = kept.and_then(|kept| serde_json::from_slice(&kept).ok());
        let login = Login::opened(kept, machine.as_ref());
        if matches!(login, Login::None { .. })
            && machine.is_some()
            && let Err(error) = fs::remove_dir_all(&network)
        {
            log::error!("the login cannot be forgotten: {error}");
        }

        Self {
            file,
            network,
            login,
            unasked: Unasked::open(folder),
        }
    }

    pub(crate) fn holds(&self) -> bool {
        matches!(self.login, Login::Holds { .. })
    }

    pub(crate) fn login(&self) -> &Login {
        &self.login
    }

    pub(crate) fn set(&mut self, login: Login) -> io::Result<()> {
        if self.login == login {
            return Ok(());
        }

        self.unasked.follow(&self.login, &login)?;
        let part = self.file.with_extension("part");
        fs::write(&part, serde_json::to_vec(&login)?)?;
        fs::rename(part, &self.file)?;
        self.login = login;
        Ok(())
    }

    fn forget(&mut self, left: MachineId) -> io::Result<()> {
        self.set(Login::None { left: Some(left) })?;
        match fs::remove_dir_all(&self.network) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        }
    }

    fn copy(&self) -> io::Result<Option<MemberCopy>> {
        let member = Member::open(&self.network)?;
        member.map(|member| member.copy()).transpose()
    }
}

enum Runs {
    Holds(MachineId),
    Copied,
}

struct Running {
    runs: Runs,
    task: JoinHandle<Ended>,
}

/// Waits until what connects ends by itself, and takes it away. Returns the machine that it ran
/// as if the network removed that one.
async fn ended(running: &mut Option<Running>) -> Option<MachineId> {
    let Some(now) = running else {
        return pending().await;
    };
    let ended = (&mut now.task).await.unwrap_or_else(|error| {
        log::error!("the connection ended badly: {error}");
        Ended::Gone
    });

    match running.take()?.runs {
        Runs::Holds(machine) if ended == Ended::Removed => Some(machine),
        _ => None,
    }
}

impl Place {
    /// Connects, or leaves it to the other app, for as long as the process lives.
    pub(crate) async fn stand(&'static self) {
        let mut running: Option<Running> = None;
        let mut gone_since: Option<Instant> = None;
        let mut pause = RETRY;
        loop {
            let mine = lock(&self.own).login.clone();
            let (other, copy) = self.ask_login(&mine).await;
            if other == Other::Gone {
                gone_since.get_or_insert_with(Instant::now);
            } else {
                gone_since = None;
            }

            let step = step(&mine, &other, self.is_first());
            let takes_over =
                matches!(mine, Login::Copied { .. }) && matches!(step, Step::Hold { .. });
            let is_surely_gone = gone_since.is_some_and(|since| since.elapsed() >= GONE_FOR);
            if takes_over && other == Other::Gone && !is_surely_gone {
                sleep(RETRY).await;
                continue;
            }

            let done = match step {
                Step::Hold { machine, term } => {
                    let login = Login::Holds { machine, term };
                    let is_alone = takes_over && other == Other::Gone;
                    self.hold(login, is_alone, &mut running).await
                }
                Step::Copy { machine, term } => {
                    let login = Login::Copied { machine, term };
                    self.copy_login(login, copy, &mut running).await
                }
                Step::Leave { left } => self.leave(left, &mut running).await,
                Step::Scan => {
                    self.stop(&mut running).await;
                    self.set_signed_in(SignedIn::No);
                    Ok(true)
                }
                Step::Update => {
                    self.stop(&mut running).await;
                    self.set_signed_in(SignedIn::NeedsUpdate);
                    Ok(true)
                }
                Step::Wait => {
                    if other == Other::Silent && mine.machine().is_none() {
                        self.set_signed_in(SignedIn::NoAnswer);
                    }

                    Ok(false)
                }
            };
            let is_done = done.unwrap_or_else(|error| {
                log::error!("the login cannot be kept: {error}");
                false
            });

            pause = if other == Other::Silent {
                (pause * 2).min(LONGEST_RETRY)
            } else {
                RETRY
            };

            tokio::select! {
                () = self.look_again.notified() => pause = RETRY,
                () = sleep(pause), if !is_done => {}
                removed = ended(&mut running) => self.follow_end(removed, &mut running).await,
            }
        }
    }

    async fn follow_end(&'static self, removed: Option<MachineId>, running: &mut Option<Running>) {
        self.end_apps();
        let Some(removed) = removed else {
            return;
        };
        let step = after_removal(&lock(&self.own).login, removed);
        if let Step::Leave { left } = step
            && let Err(error) = self.leave(left, running).await
        {
            log::error!("the login cannot be forgotten: {error}");
        }
    }

    /// Returns whether nothing is left to do until something changes.
    async fn hold(
        &'static self,
        login: Login,
        takes_over: bool,
        running: &mut Option<Running>,
    ) -> io::Result<bool> {
        if let Some(Running {
            runs: Runs::Holds(machine),
            ..
        }) = running
            && login.machine() == Some(machine)
        {
            return Ok(true);
        }

        self.stop(running).await;
        let before = {
            let mut own = lock(&self.own);
            let before = own.login.clone();
            own.set(login)?;
            before
        };
        if takes_over && self.presence().await != Presence::Gone {
            lock(&self.own).set(before)?;
            return Ok(false);
        }

        let Some(member) = Member::open(&lock(&self.own).network)? else {
            lock(&self.own).set(Login::None { left: None })?;
            return Ok(false);
        };
        let (notices, arriving) = mpsc::unbounded_channel();
        let (streams, asked) = mpsc::unbounded_channel();
        let connected = watch::Sender::new(false);
        let machine = member.machine();
        self.runtime.spawn(self.stay_awake(connected.subscribe()));
        self.runtime.spawn(self.take_notices(arriving));
        let phone = Phone {
            member,
            signals: Signals {
                uses: self.uses.subscribe(),
                network: self.network.subscribe(),
            },
            apps: self.take_apps(),
            streams: asked,
            notices,
            connected,
        };
        *lock(&self.streams) = Some(streams);
        *running = Some(Running {
            runs: Runs::Holds(machine.clone()),
            task: self.runtime.spawn(phone.run()),
        });
        self.connects_as(machine);

        Ok(true)
    }

    async fn copy_login(
        &'static self,
        login: Login,
        copy: Option<MemberCopy>,
        running: &mut Option<Running>,
    ) -> io::Result<bool> {
        let Some(copy) = copy else {
            return Ok(false);
        };
        let is_holding = matches!(running, Some(running) if matches!(running.runs, Runs::Holds(_)));
        if is_holding {
            self.stop(running).await;
        }

        let (before, machine) = {
            let mut own = lock(&self.own);
            let before = own.login.machine().cloned();
            own.set(login)?;
            let machine = Member::from_copy(&own.network, &copy)?.machine();
            (before, machine)
        };
        if before.is_some_and(|before| before != machine) {
            self.stop(running).await;
        }

        if running.is_none() {
            let guest = Guest {
                uses: self.uses.subscribe(),
                apps: self.take_apps(),
                open: || self.open_through_other(),
            };
            *running = Some(Running {
                runs: Runs::Copied,
                task: self.runtime.spawn(async {
                    guest.run().await;
                    Ended::Gone
                }),
            });
        }

        self.connects_as(machine);

        Ok(true)
    }

    /// The other app hears of it when this one looks again at once.
    async fn leave(
        &'static self,
        left: MachineId,
        running: &mut Option<Running>,
    ) -> io::Result<bool> {
        self.stop(running).await;
        lock(&self.own).forget(left)?;
        self.set_signed_in(SignedIn::No);
        self.look_again.notify_one();

        Ok(true)
    }

    /// Returns once nothing of it is connected any more.
    async fn stop(&'static self, running: &mut Option<Running>) {
        let Some(running) = running.take() else {
            return;
        };

        *lock(&self.streams) = None;
        self.end_apps();
        if let Err(error) = running.task.await {
            log::error!("the connection ended badly: {error}");
        }
    }

    async fn open_through_other(&'static self) -> Option<UnixStream> {
        let (ours, theirs) = StdUnixStream::pair().ok()?;
        ours.set_nonblocking(true).ok()?;
        theirs.set_nonblocking(true).ok()?;
        let reply = self.ask(Question::Stream, Some(theirs.into())).await;
        self.look_again.notify_one();

        match reply {
            Some(Reply::Done) => UnixStream::from_std(ours).ok(),
            _ => None,
        }
    }

    pub(crate) async fn ask_login(&'static self, mine: &Login) -> (Other, Option<MemberCopy>) {
        match self.presence().await {
            Presence::Gone => return (Other::Gone, None),
            Presence::Old => return (Other::Old, None),
            Presence::There => {}
        }

        let question = Question::Login { mine: mine.clone() };
        match self.ask(question, None).await {
            Some(Reply::Login { login, copy }) => (
                Other::Says(login),
                copy.map(|copy| MemberCopy::from_bytes(copy.into_bytes())),
            ),
            _ => (Other::Silent, None),
        }
    }

    /// The answer can take as long as a question to the other app.
    pub(crate) async fn presence(&'static self) -> Presence {
        let presence = spawn_blocking(|| self.system().other()).await;
        presence.unwrap_or(Presence::There)
    }

    pub(crate) async fn ask(
        &'static self,
        question: Question,
        stream: Option<OwnedFd>,
    ) -> Option<Reply> {
        let message = Message {
            version: VERSION,
            says: question,
        };
        let question = serde_json::to_vec(&message).ok()?;
        let asked = spawn_blocking(move || self.system().ask_other(&question, stream));
        let reply = asked.await.ok().flatten()?;
        let reply: Message<Reply> = serde_json::from_slice(&reply).ok()?;

        (reply.version == VERSION).then_some(reply.says)
    }

    /// What the other app gets for its question. `stream` is -1 without one.
    pub(crate) fn answer_other(&'static self, question: &[u8], stream: i32) -> Vec<u8> {
        // Safety: Android gave this descriptor to nobody else.
        #[allow(unsafe_code)]
        let stream = (stream >= 0).then(|| unsafe { OwnedFd::from_raw_fd(stream) });
        let message: Option<Message<Question>> = serde_json::from_slice(question).ok();
        let question = message.filter(|message| message.version == VERSION);
        let reply = match question.map(|message| message.says) {
            Some(Question::Login { mine }) => self.answer_login(&mine),
            Some(Question::Stream) => self.carry(stream),
            Some(Question::WhenUsed) => Reply::WhenUsed(self.since_used()),
            Some(Question::Show(show)) => Reply::Shown(self.show(&show)),
            Some(Question::Withdraw(chat)) => {
                self.system().withdraw(chat);
                Reply::Done
            }
            None => Reply::Unknown,
        };
        let message = Message {
            version: VERSION,
            says: reply,
        };

        serde_json::to_vec(&message).unwrap_or_default()
    }

    /// The other app acts on the answer at once, so what follows from its own login is decided
    /// before.
    fn answer_login(&self, others: &Login) -> Reply {
        let mut own = lock(&self.own);
        let before = own.login.clone();
        let other = Other::Says(others.clone());
        let step = step(&before, &other, self.is_first());
        let has_news = match (&before, others) {
            (
                Login::Copied { machine, .. },
                Login::Holds {
                    machine: others, ..
                },
            ) => machine != others,
            _ => matches!(step, Step::Copy { .. }),
        };
        let changed = match step {
            Step::Hold { machine, term } => own.set(Login::Holds { machine, term }),
            Step::Leave { left } => own.forget(left),
            _ => Ok(()),
        };
        if let Err(error) = changed {
            log::error!("the login cannot be kept: {error}");
            return Reply::Unknown;
        }

        if own.login != before || has_news {
            self.look_again.notify_one();
        }

        let copy = own.copy().ok().flatten();
        Reply::Login {
            login: own.login.clone(),
            copy: copy.and_then(|copy| String::from_utf8(copy.as_bytes().to_vec()).ok()),
        }
    }

    fn carry(&self, stream: Option<OwnedFd>) -> Reply {
        let _runtime = self.runtime.enter();
        let stream = stream.and_then(|stream| UnixStream::from_std(stream.into()).ok());
        let streams = lock(&self.streams).clone();
        let is_carried = match (stream, streams) {
            (Some(stream), Some(streams)) => streams.send(stream).is_ok(),
            _ => false,
        };

        if is_carried {
            Reply::Done
        } else {
            Reply::Unknown
        }
    }

    fn is_first(&self) -> bool {
        self.tag().as_str() == FIRST
    }
}

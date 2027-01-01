#![cfg(unix)]

mod rfb;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use runtime_protocol::{app::OpenedBy, id::ChatId};
use tokio::{
    net::UnixStream,
    sync::{mpsc, oneshot, watch},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep_until},
};

use runtime_protocol::desktop::{Command, Frame, Input, State};

/// Folders to find `sway` and `wayvnc` in before those of `PATH`, which agents get too.
const DESKTOP_PATH: &str = "MYCELIUM_RUNTIME_DESKTOP_PATH";

#[derive(Debug)]
pub struct Programs {
    pub sway: PathBuf,
    pub wayvnc: PathBuf,
}

impl Programs {
    pub fn discover() -> Result<Self, Vec<String>> {
        let paths = [DESKTOP_PATH, "PATH"].map(|name| std::env::var_os(name).unwrap_or_default());
        let directories = paths.iter().flat_map(std::env::split_paths);
        let directories = directories.collect::<Vec<_>>();

        Self::in_path(&directories)
    }

    fn in_path(directories: &[PathBuf]) -> Result<Self, Vec<String>> {
        let mut missing = Vec::new();
        let mut resolve = |name: &str| {
            let path = directories
                .iter()
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join(name))
                .find(|path| {
                    path.metadata()
                        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
                });

            if path.is_none() {
                missing.push(name.to_owned());
            }

            path
        };

        match (resolve("sway"), resolve("wayvnc")) {
            (Some(sway), Some(wayvnc)) => Ok(Self { sway, wayvnc }),
            _ => Err(missing),
        }
    }
}

enum Action {
    Open,
    Close,
    Command(Command),
    Input(Input),
}

struct Request {
    id: u64,
    window: bool,
    action: Action,
    reply: Option<oneshot::Sender<io::Result<()>>>,
}

pub struct Desktop {
    chat: ChatId,
    enabled: watch::Sender<bool>,
    requests: mpsc::UnboundedSender<Request>,
    state: watch::Receiver<State>,
    problem: watch::Receiver<Option<String>>,
    frames: watch::Receiver<Option<Frame>>,
    owner: Arc<AtomicU64>,
    next: AtomicU64,
    task: JoinHandle<()>,
}

pub struct Session {
    id: u64,
    window: bool,
    requests: mpsc::WeakUnboundedSender<Request>,
    state: watch::Receiver<State>,
    frames: watch::Receiver<Option<Frame>>,
    owner: Arc<AtomicU64>,
}

impl Desktop {
    /// The launcher must isolate the chat's compositor and return a guard that
    /// stops the entire service on drop. Only Runtime may reach the RFB socket.
    pub fn new<F, G>(chat: ChatId, enabled: bool, launch: impl Fn() -> F + Send + 'static) -> Self
    where
        F: Future<Output = io::Result<(UnixStream, G)>> + Send + 'static,
        G: Send + 'static,
    {
        Self::with_probe(chat, enabled, launch, || {
            Programs::discover().err().unwrap_or_default()
        })
    }

    fn with_probe<F, G>(
        chat: ChatId,
        enabled: bool,
        launch: impl Fn() -> F + Send + 'static,
        probe: impl Fn() -> Vec<String> + Send + 'static,
    ) -> Self
    where
        F: Future<Output = io::Result<(UnixStream, G)>> + Send + 'static,
        G: Send + 'static,
    {
        let (setting, mut changes) = watch::channel(enabled);
        let (requests, mut incoming) = mpsc::unbounded_channel::<Request>();
        let (states, state) = watch::channel(State::Off);
        let (problems, problem) = watch::channel(None);
        let (pictures, frames) = watch::channel(None);
        let owner = Arc::new(AtomicU64::new(0));
        let mut worker = Worker {
            states,
            problems,
            pictures,
            owner: owner.clone(),
            agents: BTreeSet::new(),
            keys: BTreeMap::new(),
            pointer: None,
            input: None,
            service: JoinSet::new(),
        };
        worker.check(enabled, &probe);
        let task = tokio::spawn(async move {
            let mut deadline = Instant::now();
            let mut screen = watch::channel(None).1;

            loop {
                let request = tokio::select! {
                    biased;
                    changed = changes.changed() => {
                        if changed.is_err() {
                            break;
                        }

                        worker.end().await;
                        let enabled = *changes.borrow_and_update();
                        worker.check(enabled, &probe);
                        continue;
                    }
                    _ = sleep_until(deadline), if matches!(*worker.states.borrow(), State::Starting) => {
                        worker.fail("it took over 20 seconds").await;
                        continue;
                    }
                    changed = screen.changed(), if !worker.service.is_empty() => {
                        if changed.is_err() {
                            let reason = match worker.service.join_next().await {
                                Some(Ok(Err(error))) => error.to_string(),
                                _ => "it ended for an unknown reason".to_owned(),
                            };
                            worker.fail(&reason).await;
                            continue;
                        }

                        worker.pictures.send_replace(screen.borrow_and_update().clone());
                        worker.active();
                        continue;
                    }
                    request = incoming.recv() => request,
                };
                let Some(Request {
                    id,
                    window,
                    action,
                    reply,
                }) = request
                else {
                    break;
                };

                let owned = worker.owner.load(Ordering::Acquire);
                let ready = worker.pictures.borrow().is_some();
                let state = worker.states.borrow().clone();
                let may_end = window
                    && (owned == 0 || owned == id)
                    && matches!(
                        state,
                        State::Starting | State::Idle | State::Agent | State::TakenOver
                    );
                let result = match action {
                    Action::Open | Action::Close => {
                        let close = matches!(action, Action::Close);

                        if !window {
                            if close {
                                worker.agents.remove(&id);
                            } else {
                                worker.agents.insert(id);
                            }
                        }

                        if close {
                            worker.release(id).await;
                        }

                        if close && owned == id {
                            worker.owner.store(0, Ordering::Release);
                        }

                        worker.active();
                        Ok(())
                    }
                    Action::Command(Command::CheckAgain)
                        if window && matches!(state, State::Missing(_)) =>
                    {
                        worker.check(true, &probe);
                        Ok(())
                    }
                    Action::Command(Command::Start | Command::Restart)
                        if (matches!(action, Action::Command(Command::Start))
                            && matches!(state, State::None | State::Stopped))
                            || (may_end && matches!(action, Action::Command(Command::Restart))) =>
                    {
                        worker.end().await;
                        let missing = probe();

                        if missing.is_empty() {
                            worker.states.send_replace(State::Starting);
                            deadline = Instant::now() + Duration::from_secs(20);
                            let (output, receiver) = watch::channel(None);
                            screen = receiver;
                            let (sender, input) = mpsc::channel(1);
                            worker.input = Some(sender);
                            let start = launch();
                            worker.service.spawn(async move {
                                let (socket, _guard) = start.await?;

                                rfb::run(socket, output, input).await
                            });
                        } else {
                            worker.states.send_replace(State::Missing(missing));
                        }

                        Ok(())
                    }
                    Action::Command(Command::Stop) if may_end => {
                        worker.end().await;
                        worker.states.send_replace(State::None);
                        Ok(())
                    }
                    Action::Command(Command::TakeOver) if window && ready && owned == 0 => {
                        for agent in worker.agents.clone() {
                            worker.release(agent).await;
                        }

                        worker.owner.store(id, Ordering::Release);
                        worker.active();
                        Ok(())
                    }
                    Action::Command(Command::HandBack) if window && owned == id => {
                        worker.release(id).await;
                        worker.owner.store(0, Ordering::Release);
                        worker.active();
                        Ok(())
                    }
                    Action::Input(event)
                        if ready && (window && owned == id || !window && owned == 0) =>
                    {
                        worker.write(id, event).await
                    }
                    _ => Err(io::ErrorKind::PermissionDenied.into()),
                };

                if let Some(reply) = reply {
                    let _ = reply.send(result);
                }
            }
        });

        Self {
            chat,
            enabled: setting,
            requests,
            state,
            problem,
            frames,
            owner,
            next: AtomicU64::new(1),
            task,
        }
    }

    pub fn chat(&self) -> ChatId {
        self.chat
    }

    /// Why the desktop last failed to start or stopped by itself, for a person to
    /// read. `None` once it is started again, stopped or turned off.
    pub fn problem(&self) -> watch::Receiver<Option<String>> {
        self.problem.clone()
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.send_if_modified(|current| {
            let changed = *current != enabled;
            *current = enabled;
            changed
        });
    }

    /// Runtime authenticates the Workspaces app before opening a session.
    pub fn connect(&self, by: OpenedBy) -> io::Result<Session> {
        let window = match by {
            OpenedBy::Window(_) | OpenedBy::Phone { .. } => true,
            OpenedBy::Server(_) => false,
            OpenedBy::Mcp => return Err(io::ErrorKind::PermissionDenied.into()),
        };
        let session = Session {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            window,
            requests: self.requests.downgrade(),
            state: self.state.clone(),
            frames: self.frames.clone(),
            owner: self.owner.clone(),
        };
        session.send(Action::Open, None)?;

        Ok(session)
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.owner.store(0, Ordering::Release);
        self.task.abort();
    }
}

impl Session {
    pub fn watch(&self) -> watch::Receiver<State> {
        self.state.clone()
    }

    pub fn frames(&self) -> watch::Receiver<Option<Frame>> {
        self.frames.clone()
    }

    pub fn has_control(&self) -> bool {
        self.requests.strong_count() != 0 && self.owner.load(Ordering::Acquire) == self.id
    }

    pub async fn command(&self, command: Command) -> io::Result<()> {
        self.request(Action::Command(command)).await
    }

    pub async fn input(&self, event: Input) -> io::Result<()> {
        self.request(Action::Input(event)).await
    }

    async fn request(&self, action: Action) -> io::Result<()> {
        let (reply, answer) = oneshot::channel();
        self.send(action, Some(reply))?;

        answer.await.map_err(|_| io::ErrorKind::BrokenPipe)?
    }

    fn send(
        &self,
        action: Action,
        reply: Option<oneshot::Sender<io::Result<()>>>,
    ) -> io::Result<()> {
        self.requests
            .upgrade()
            .ok_or(io::ErrorKind::BrokenPipe)?
            .send(Request {
                id: self.id,
                window: self.window,
                action,
                reply,
            })
            .map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.send(Action::Close, None);
    }
}

struct Worker {
    states: watch::Sender<State>,
    problems: watch::Sender<Option<String>>,
    pictures: watch::Sender<Option<Frame>>,
    owner: Arc<AtomicU64>,
    agents: BTreeSet<u64>,
    keys: BTreeMap<u32, u64>,
    pointer: Option<(u64, u16, u16)>,
    input: Option<mpsc::Sender<rfb::Write>>,
    service: JoinSet<io::Result<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.owner.store(0, Ordering::Release);
        self.pictures.send_replace(None);
        self.states.send_replace(State::None);
    }
}

impl Worker {
    fn check(&self, enabled: bool, probe: impl Fn() -> Vec<String>) {
        let missing = if enabled { probe() } else { vec![] };
        self.states.send_replace(if !enabled {
            State::Off
        } else if missing.is_empty() {
            State::None
        } else {
            State::Missing(missing)
        });
    }

    fn active(&self) {
        if self.pictures.borrow().is_none() {
            return;
        }

        let next = if self.owner.load(Ordering::Acquire) != 0 {
            State::TakenOver
        } else if self.agents.is_empty() {
            State::Idle
        } else {
            State::Agent
        };
        self.states.send_if_modified(|state| {
            let changed = *state != next;
            *state = next;
            changed
        });
    }

    async fn end(&mut self) {
        self.input = None;
        self.service.shutdown().await;
        self.owner.store(0, Ordering::Release);
        self.keys.clear();
        self.pointer = None;
        self.pictures.send_replace(None);
        self.problems.send_replace(None);
    }

    async fn fail(&mut self, reason: &str) {
        let started = self.pictures.borrow().is_some();
        let failure = if started { "stopped" } else { "did not start" };
        self.end().await;
        let problem = format!("The desktop {failure}: {reason}");
        self.problems.send_replace(Some(problem));
        self.states.send_replace(State::Stopped);
    }

    async fn release(&mut self, id: u64) {
        let (held, kept): (BTreeMap<_, _>, BTreeMap<_, _>) = std::mem::take(&mut self.keys)
            .into_iter()
            .partition(|(_, holder)| *holder == id);
        self.keys = kept;

        for keysym in held.into_keys() {
            let key = Input::Key {
                keysym,
                down: false,
            };
            let _ = self.write(id, key).await;
        }

        if let Some((_, x, y)) = self.pointer.take_if(|(holder, _, _)| *holder == id) {
            let _ = self.write(id, Input::Pointer { x, y, buttons: 0 }).await;
        }
    }

    async fn write(&mut self, id: u64, event: Input) -> io::Result<()> {
        let mut bytes = Vec::new();

        match event {
            Input::Key { keysym, down } => {
                if down {
                    if self.keys.len() >= 256 && !self.keys.contains_key(&keysym) {
                        return Err(io::ErrorKind::InvalidInput.into());
                    }

                    self.keys.insert(keysym, id);
                } else {
                    self.keys.remove(&keysym);
                }

                bytes.extend([4, u8::from(down), 0, 0]);
                bytes.extend(keysym.to_be_bytes());
            }
            Input::Pointer { x, y, buttons } => {
                if !self
                    .pictures
                    .borrow()
                    .as_ref()
                    .is_some_and(|frame| x < frame.width && y < frame.height)
                {
                    return Err(io::ErrorKind::InvalidInput.into());
                }

                self.pointer = (buttons != 0).then_some((id, x, y));
                bytes.extend([5, buttons]);
                bytes.extend(x.to_be_bytes());
                bytes.extend(y.to_be_bytes());
            }
        }

        let sender = self.input.as_ref().ok_or(io::ErrorKind::NotConnected)?;
        let (done, ack) = oneshot::channel();
        sender
            .send((bytes, done))
            .await
            .map_err(|_| io::ErrorKind::BrokenPipe)?;

        ack.await.map_err(|_| io::ErrorKind::BrokenPipe.into())
    }
}

#[cfg(test)]
mod tests;

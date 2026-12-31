//! This phone in its network. It outlives the windows of the app, because
//! notifications arrive without one.

use std::{
    fs, io, mem,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, SystemTime},
};

use runtime_client::{Connection, Update};
use runtime_protocol::{
    client::RequestError,
    command::Command,
    id::{ChatId, MachineId, Mark},
    notifications::{Answerable, Answered, NoticeQuestion, Show},
    raw::RawJson,
};
use runtime_viewer::{App, Found, JoinFailed, Member, NoticeArriving, Phone, Scanned, Signals};
use serde_json::json;
use tokio::{
    runtime::Runtime,
    sync::{
        Notify,
        mpsc::{self, UnboundedReceiver, UnboundedSender},
        watch,
    },
    task::JoinHandle,
    time::{sleep, timeout},
};
use ui_chat::outbox::{self, has_unsent};

use crate::system::System;

const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
const SENDS_WITHIN: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_millis(500);

static PLACE: OnceLock<Place> = OnceLock::new();

pub struct Place {
    folder: PathBuf,
    runtime: Runtime,
    system: System,
    uses: watch::Sender<usize>,
    network: watch::Sender<u64>,
    apps: UnboundedSender<App>,
    /// Taken by the phone once it is in a network.
    opened: Mutex<Option<UnboundedReceiver<App>>>,
    machine: OnceLock<MachineId>,
    connection: Mutex<Connection>,
    seen: Mutex<Seen>,
    linked: watch::Sender<Option<ChatId>>,
    scanned: watch::Sender<Option<Scanned>>,
    allowed: watch::Sender<Allowed>,
    /// Told when a window goes away, which may leave messages.
    left: Notify,
}

/// What the person allows the app.
#[derive(Clone, Copy, Default)]
pub struct Allowed {
    /// Whether they said no since the app was opened.
    pub is_camera_refused: bool,
    pub notifications: bool,
    pub background: bool,
}

impl Allowed {
    /// Whether notifications arrive while the app is closed.
    pub fn is_all(&self) -> bool {
        self.notifications && self.background
    }
}

/// What a person looks at, and when they last did.
#[derive(Default)]
struct Seen {
    is_in_front: bool,
    open: Option<ChatId>,
    last: Option<SystemTime>,
}

/// `None` before Android has started the app.
pub fn place() -> Option<&'static Place> {
    PLACE.get()
}

/// Call it once, when Android starts the app.
pub fn start(system: System, folder: PathBuf) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let (apps, opened) = mpsc::unbounded_channel();
    let (app, connection, _) = new_app();
    let _ = apps.send(app);
    let member = Member::open(&folder.join("network")).unwrap_or_else(|error| {
        log::error!("the place in the network cannot be read: {error}");
        None
    });
    let place = PLACE.get_or_init(|| Place {
        folder,
        runtime,
        system,
        uses: watch::Sender::new(0),
        network: watch::Sender::new(0),
        apps,
        opened: Mutex::new(Some(opened)),
        machine: OnceLock::new(),
        connection: Mutex::new(connection),
        seen: Mutex::default(),
        linked: watch::Sender::new(None),
        scanned: watch::Sender::new(None),
        allowed: watch::Sender::default(),
        left: Notify::new(),
    });

    if let Some(member) = member {
        place.enter(member);
    }

    Ok(())
}

impl Place {
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn system(&self) -> &System {
        &self.system
    }

    /// Where unsent messages are kept.
    pub fn unsent(&self) -> PathBuf {
        self.folder.join("unsent")
    }

    /// This phone in the network, once it has joined one.
    pub fn machine(&self) -> Option<&MachineId> {
        self.machine.get()
    }

    /// Looks for the network of a code.
    pub fn find(&self, code: String) -> JoinHandle<Result<Found, JoinFailed>> {
        let name = self.system.name_of_phone();
        self.runtime
            .spawn(async move { Found::by_code(&code, &name).await })
    }

    /// Joins it, once the person has compared the pictures.
    pub fn join(&'static self, found: Found) -> JoinHandle<Result<(), JoinFailed>> {
        self.runtime.spawn(async move {
            let member = found.confirm(&self.folder.join("network")).await?;
            self.enter(member);
            self.system.follow_connection();

            Ok(())
        })
    }

    pub fn refuse(&self, found: Found) {
        self.runtime.spawn(async move { drop(found) });
    }

    /// What the camera sees. Changes only while it is shown.
    pub fn scanned(&self) -> watch::Receiver<Option<Scanned>> {
        self.scanned.subscribe()
    }

    pub fn set_scanned(&self, scanned: Scanned) {
        self.scanned.send_replace(Some(scanned));
    }

    pub fn allowed(&self) -> watch::Receiver<Allowed> {
        self.allowed.subscribe()
    }

    pub fn set_allowed(&self, allowed: Allowed) {
        self.allowed.send_replace(allowed);
    }

    /// The connection of a new window. The one of the window before ends.
    pub fn open_window(&self) -> (Connection, UnboundedReceiver<Update>) {
        let (app, connection, updates) = new_app();
        *lock(&self.connection) = connection.clone();
        let _ = self.apps.send(app);

        (connection, updates)
    }

    /// Changes when a notification is tapped.
    pub fn linked(&self) -> watch::Receiver<Option<ChatId>> {
        self.linked.subscribe()
    }

    /// The chat of the notification that was tapped last, once. Taking it is no change.
    pub fn take_linked(&self) -> Option<ChatId> {
        let mut taken = None;
        self.linked.send_if_modified(|linked| {
            taken = linked.take();
            false
        });

        taken
    }

    pub fn open_chat(&self, chat: ChatId) {
        self.linked.send_replace(Some(chat));
    }

    pub fn looks_at(&self, chat: Option<ChatId>) {
        let before = mem::replace(&mut lock(&self.seen).open, chat);
        let Some(chat) = chat.filter(|_| chat != before) else {
            return;
        };

        let written = serde_json::to_vec(&chat)
            .map_err(io::Error::from)
            .and_then(|chat| fs::write(self.last_chat(), chat));
        if let Err(error) = written {
            log::warn!("the open chat is not remembered: {error}");
        }
    }

    /// The chat that was open last, also before the app was closed.
    pub fn last_open(&self) -> Option<ChatId> {
        let last = fs::read(self.last_chat()).ok()?;
        serde_json::from_slice(&last).ok()
    }

    fn last_chat(&self) -> PathBuf {
        self.folder.join("last_chat.json")
    }

    pub fn network_changed(&self) {
        self.network.send_modify(|changes| *changes += 1);
    }

    pub fn set_in_front(&self, is_in_front: bool) {
        let mut seen = lock(&self.seen);
        if seen.is_in_front == is_in_front {
            return;
        }

        seen.is_in_front = is_in_front;
        seen.last = Some(SystemTime::now());
        self.uses.send_modify(|uses| match is_in_front {
            true => *uses += 1,
            false => *uses -= 1,
        });
        if !is_in_front {
            self.left.notify_one();
        }
    }

    /// Answers a question from its notification.
    pub fn answer(&'static self, chat: ChatId, title: String, question: Answerable, allows: bool) {
        lock(&self.seen).last = Some(SystemTime::now());
        self.uses.send_modify(|uses| *uses += 1);
        self.runtime.spawn(async move {
            let option = match allows {
                true => question.allow,
                false => question.reject,
            };
            let failure = self
                .send_answer(chat, question.request, &option)
                .await
                .err();
            self.uses.send_modify(|uses| *uses -= 1);

            if let Some(failure) = failure {
                let text = format!("Not answered: {failure}");
                self.system.show_not_answered(chat, &title, &text);
            }
        });
    }

    async fn send_answer(&self, chat: ChatId, request: Mark, option: &str) -> Result<(), String> {
        let result = json!({ "outcome": { "outcome": "selected", "optionId": option } });
        let result = RawJson::of(&result).map_err(|error| error.to_string())?;
        let answered = timeout(ANSWERS_WITHIN, async {
            loop {
                let connection = lock(&self.connection).clone();
                let command = Command::AnswerAgent {
                    chat,
                    request,
                    result: result.clone(),
                };

                match connection.request(command).await {
                    Ok(_) => return Ok(()),
                    Err(RequestError::Refused(error)) => return Err(error.message),
                    Err(RequestError::Disconnected) => sleep(RETRY).await,
                }
            }
        });

        answered
            .await
            .unwrap_or_else(|_| Err("No connection to your network".to_owned()))
    }

    fn enter(&'static self, member: Member) {
        let Some(apps) = lock(&self.opened).take() else {
            return;
        };
        self.machine.get_or_init(|| member.machine());
        let (notices, arriving) = mpsc::unbounded_channel();
        let connected = watch::Sender::new(false);
        self.runtime.spawn(self.stay_awake(connected.subscribe()));
        self.runtime.spawn(self.take_notices(arriving));
        self.runtime.spawn(self.send_unsent());
        let phone = Phone {
            member,
            signals: Signals {
                uses: self.uses.subscribe(),
                network: self.network.subscribe(),
            },
            apps,
            notices,
            connected,
        };
        self.runtime.spawn(phone.run());
    }

    async fn stay_awake(&self, mut connected: watch::Receiver<bool>) {
        while connected.changed().await.is_ok() {
            let is_connected = *connected.borrow_and_update();
            self.system.stay_awake(is_connected);
        }
    }

    /// Sends what was written without a connection, once the phone has another
    /// network or has slept, also when no window is left.
    async fn send_unsent(&self) {
        let folder = self.unsent();
        let mut network = self.network.subscribe();
        loop {
            let is_in_front = lock(&self.seen).is_in_front;
            if !is_in_front && has_unsent(&folder).unwrap_or(false) {
                self.uses.send_modify(|uses| *uses += 1);
                let sending = async {
                    while matches!(self.send_unsent_once(&folder).await, Ok(false)) {
                        sleep(RETRY).await;
                    }
                };
                let _ = timeout(SENDS_WITHIN, sending).await;
                self.uses.send_modify(|uses| *uses -= 1);
            }

            tokio::select! {
                changed = network.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                () = self.left.notified() => {}
            }
        }
    }

    async fn send_unsent_once(&self, folder: &Path) -> io::Result<bool> {
        let connection = lock(&self.connection).clone();
        outbox::send_unsent(folder, &connection).await
    }

    async fn take_notices(&self, mut arriving: UnboundedReceiver<NoticeArriving>) {
        while let Some(NoticeArriving { notice, reply, .. }) = arriving.recv().await {
            match notice {
                NoticeQuestion::WhenUsed(_) => reply.when_used(self.since_used()).await,
                NoticeQuestion::Show(show) => reply.shown(self.show(&show)).await,
                NoticeQuestion::Seen(chat) | NoticeQuestion::Withdraw(chat) => {
                    self.system.withdraw(chat);
                    reply.done().await;
                }
            }
        }
    }

    fn show(&self, show: &Show) -> Answered {
        if show.app != chats_app::window::TAG {
            return Answered::CannotShow;
        }

        let is_open = {
            let seen = lock(&self.seen);
            seen.is_in_front && seen.open == Some(show.chat)
        };
        if is_open {
            return Answered::IsOpen;
        }

        match self.system.show(show) {
            true => Answered::Shown,
            false => Answered::CannotShow,
        }
    }

    fn since_used(&self) -> Option<u64> {
        let seen = lock(&self.seen);
        if seen.is_in_front {
            return Some(0);
        }

        let since = seen.last?.elapsed().unwrap_or_default();
        Some(since.as_millis().try_into().unwrap_or(u64::MAX))
    }
}

fn new_app() -> (App, Connection, UnboundedReceiver<Update>) {
    let (connection, requests) = Connection::new();
    let (updates, updated) = mpsc::unbounded_channel();

    (App { requests, updates }, connection, updated)
}

fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

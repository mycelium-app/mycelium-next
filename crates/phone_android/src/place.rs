//! This phone in its network. It outlives the windows of the app, because
//! notifications arrive without one.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock, PoisonError},
    time::{Duration, SystemTime},
};

use runtime_client::{Connection, Update};
use runtime_protocol::{
    client::RequestError,
    command::Command,
    id::{ChatId, MachineId, Mark, Tag},
    notifications::{Answerable, Answered, NoticeQuestion, Show},
    raw::RawJson,
};
use runtime_viewer::{App, Found, JoinFailed, NoticeArriving, Scanned};
use serde_json::json;
use tokio::{
    net::UnixStream,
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

use crate::{
    share::{Own, Reply, SignedIn},
    standing::{Joins, Login, Question, joins},
    system::{Presence, System},
};

const ANSWERS_WITHIN: Duration = Duration::from_secs(30);
const SENDS_WITHIN: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_millis(500);

static PLACE: OnceLock<Place> = OnceLock::new();

pub struct Place {
    tag: Tag,
    folder: PathBuf,
    pub(crate) runtime: Runtime,
    system: System,
    pub(crate) uses: watch::Sender<usize>,
    pub(crate) network: watch::Sender<u64>,
    apps: Mutex<Apps>,
    pub(crate) own: Mutex<Own>,
    /// Where the connections of the other app go while this one holds the login.
    pub(crate) streams: Mutex<Option<UnboundedSender<UnixStream>>>,
    pub(crate) look_again: Notify,
    signed_in: watch::Sender<SignedIn>,
    connection: Mutex<Connection>,
    seen: Mutex<Seen>,
    linked: watch::Sender<Option<ChatId>>,
    scanned: watch::Sender<Option<Scanned>>,
    allowed: watch::Sender<Allowed>,
    /// Told when a window goes away, which may leave messages.
    left: Notify,
}

struct Apps {
    opens: UnboundedSender<App>,
    /// Taken by what connects.
    opened: Option<UnboundedReceiver<App>>,
    run: u64,
}

pub enum NotJoined {
    /// The other app is installed and does not answer. The network can still be joined.
    NoAnswer(Box<Found>),
    Failed(JoinFailed),
}

impl From<JoinFailed> for NotJoined {
    fn from(failed: JoinFailed) -> Self {
        Self::Failed(failed)
    }
}

/// What the person allows the app.
#[derive(Clone, Copy, Default)]
pub struct Allowed {
    /// Whether they said no since the app was opened.
    pub is_camera_refused: bool,
    pub notifications: bool,
    pub background: bool,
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
pub fn start(system: System, tag: Tag, folder: PathBuf) -> io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    let own = Own::open(&folder);
    let signed_in = match own.login().machine() {
        Some(machine) => SignedIn::Yes {
            machine: machine.clone(),
            run: 0,
        },
        None => SignedIn::Asking,
    };
    let (apps, connection) = new_apps(0);
    let place = PLACE.get_or_init(|| Place {
        tag,
        folder,
        runtime,
        system,
        uses: watch::Sender::new(0),
        network: watch::Sender::new(0),
        apps: Mutex::new(apps),
        own: Mutex::new(own),
        streams: Mutex::default(),
        look_again: Notify::new(),
        signed_in: watch::Sender::new(signed_in),
        connection: Mutex::new(connection),
        seen: Mutex::default(),
        linked: watch::Sender::new(None),
        scanned: watch::Sender::new(None),
        allowed: watch::Sender::default(),
        left: Notify::new(),
    });

    place.runtime.spawn(place.stand());
    place.runtime.spawn(place.send_unsent());

    Ok(())
}

impl Place {
    /// The one of this app's chats.
    pub fn tag(&self) -> &Tag {
        &self.tag
    }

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

    pub fn signed_in(&self) -> watch::Receiver<SignedIn> {
        self.signed_in.subscribe()
    }

    pub(crate) fn set_signed_in(&self, signed_in: SignedIn) {
        let is_changed = self.signed_in.send_if_modified(|before| {
            let is_changed = *before != signed_in;
            *before = signed_in;
            is_changed
        });
        if is_changed {
            self.system.follow_connection();
        }
    }

    pub(crate) fn connects_as(&self, machine: MachineId) {
        let run = lock(&self.apps).run;
        self.set_signed_in(SignedIn::Yes { machine, run });
        self.system.follow_connection();
    }

    /// Asks the other app for its login again.
    pub fn ask_again(&self) {
        self.set_signed_in(SignedIn::Asking);
        self.look_again.notify_one();
    }

    /// Whether this app is the one of the two that connects.
    pub fn holds_login(&self) -> bool {
        lock(&self.own).holds()
    }

    /// What opens a window, and waits until something connects.
    pub(crate) fn take_apps(&self) -> UnboundedReceiver<App> {
        let mut apps = lock(&self.apps);
        if let Some(opened) = apps.opened.take() {
            return opened;
        }

        self.renew(&mut apps);
        apps.opened
            .take()
            .unwrap_or_else(|| mpsc::unbounded_channel().1)
    }

    /// Ends what connects. A window has to be opened again.
    pub(crate) fn end_apps(&self) {
        self.renew(&mut lock(&self.apps));
    }

    fn renew(&self, apps: &mut Apps) {
        let (renewed, connection) = new_apps(apps.run + 1);
        *apps = renewed;
        *lock(&self.connection) = connection;
    }

    /// Looks for the network of a code.
    pub fn find(&self, code: String) -> JoinHandle<Result<Found, JoinFailed>> {
        let name = self.system.name_of_phone();
        self.runtime
            .spawn(async move { Found::by_code(&code, &name).await })
    }

    /// Joins it, once the person has compared the pictures. If the other app has joined in the
    /// meantime, its login is taken instead. Without an answer of the other app it joins
    /// nothing, because the phone would be in the network twice.
    pub fn join(&'static self, found: Found) -> JoinHandle<Result<(), NotJoined>> {
        self.runtime.spawn(async move {
            let mine = lock(&self.own).login().clone();
            let (other, _) = self.ask_login(&mine).await;
            match joins(&other) {
                Joins::TakesLogin => {}
                Joins::CannotAsk => return Err(NotJoined::NoAnswer(Box::new(found))),
                Joins::Yes => {
                    let member = found.confirm(&self.folder.join("network")).await?;
                    let login = Login::Holds {
                        machine: member.machine(),
                        term: term_of_now(),
                    };
                    lock(&self.own).set(login).map_err(JoinFailed::NotSaved)?;
                }
            }

            self.look_again.notify_one();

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

    /// Whether notifications arrive while the app is closed, as far as this app decides it.
    pub fn may_all(&self) -> bool {
        let allowed = *self.allowed.borrow();
        allowed.notifications && (allowed.background || !self.holds_login())
    }

    /// Whether the login is new, and the person has not been asked for notifications since.
    pub fn must_ask(&self) -> bool {
        lock(&self.own).unasked.is_due()
    }

    pub fn asked(&self) {
        if let Err(error) = lock(&self.own).unasked.answered() {
            log::error!("the answer about notifications cannot be kept: {error}");
        }
    }

    pub fn set_allowed(&self, allowed: Allowed) {
        self.allowed.send_replace(allowed);
    }

    /// The connection of a new window. The one of the window before ends.
    pub fn open_window(&self) -> (Connection, UnboundedReceiver<Update>) {
        let (app, connection, updates) = new_app();
        *lock(&self.connection) = connection.clone();
        let _ = lock(&self.apps).opens.send(app);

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

    /// The chat that the person sees while the app is in front.
    pub fn looks_at(&self, chat: Option<ChatId>) {
        lock(&self.seen).open = chat;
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
        if is_in_front {
            self.look_again.notify_one();
        } else {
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

    pub(crate) async fn stay_awake(&self, mut connected: watch::Receiver<bool>) {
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

    /// Those of the other app go to it.
    pub(crate) async fn take_notices(
        &'static self,
        mut arriving: UnboundedReceiver<NoticeArriving>,
    ) {
        while let Some(NoticeArriving { notice, reply, .. }) = arriving.recv().await {
            match notice {
                NoticeQuestion::WhenUsed(_) => {
                    let others = match self.ask_if_there(Question::WhenUsed).await {
                        Some(Reply::WhenUsed(others)) => others,
                        _ => None,
                    };
                    let since = self.since_used().into_iter().chain(others).min();
                    reply.when_used(since).await;
                }
                NoticeQuestion::Show(show) if show.app == self.tag.as_str() => {
                    reply.shown(self.show(&show)).await;
                }
                NoticeQuestion::Show(show) => {
                    let question = Question::Show(show);
                    let answered = match self.ask_if_there(question).await {
                        Some(Reply::Shown(answered)) => answered,
                        _ => Answered::CannotShow,
                    };
                    reply.shown(answered).await;
                }
                NoticeQuestion::Seen(chat) | NoticeQuestion::Withdraw(chat) => {
                    self.system.withdraw(chat);
                    self.ask_if_there(Question::Withdraw(chat)).await;
                    reply.done().await;
                }
            }
        }
    }

    async fn ask_if_there(&'static self, question: Question) -> Option<Reply> {
        match self.presence().await {
            Presence::There => self.ask(question, None).await,
            Presence::Gone | Presence::Old => None,
        }
    }

    pub(crate) fn show(&self, show: &Show) -> Answered {
        if show.app != self.tag.as_str() {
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

    pub(crate) fn since_used(&self) -> Option<u64> {
        let seen = lock(&self.seen);
        if seen.is_in_front {
            return Some(0);
        }

        let since = seen.last?.elapsed().unwrap_or_default();
        Some(since.as_millis().try_into().unwrap_or(u64::MAX))
    }
}

/// Higher than that of any login before, also one that the other app still has from a network
/// that removed this phone.
fn term_of_now() -> u64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

/// With an app that no window has, because the phone begins only once it has one.
fn new_apps(run: u64) -> (Apps, Connection) {
    let (opens, opened) = mpsc::unbounded_channel();
    let (app, connection, _) = new_app();
    let _ = opens.send(app);
    let apps = Apps {
        opens,
        opened: Some(opened),
        run,
    };

    (apps, connection)
}

fn new_app() -> (App, Connection, UnboundedReceiver<Update>) {
    let (connection, requests) = Connection::new();
    let (updates, updated) = mpsc::unbounded_channel();

    (App { requests, updates }, connection, updated)
}

pub(crate) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

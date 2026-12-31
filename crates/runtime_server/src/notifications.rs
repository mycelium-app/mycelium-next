//! Which machine shows a notification, and what happens on the one that does.
//! What there is to say is `notices.rs`.

use std::{
    collections::{BTreeSet, HashMap},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::future::join_all;
use runtime_log::{ChatState, Log, OpenRequest};
use runtime_notify::{Bus, Button, Chosen, NotShown, Notice as DesktopNotice, Notifier};
use runtime_protocol::{
    client::RUNTIME_FOLDER_VARIABLE,
    command::{CommandError, ErrorReason, FollowFrom},
    id::{ChatId, GroupId, MachineId, Mark, Tag},
    log::{Entry, Event},
    notifications::Notifications as Setting,
    raw::RawJson,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    process::Command,
    sync::{broadcast::error::RecvError, mpsc},
    time::{Instant, timeout},
};

use crate::{
    blocking::blocking,
    changes::Changes,
    chat::read_entries,
    network::{CopyReply, Network},
    notices::{Answerable, Saying, is_wanted},
    refusal::{refusal, refused},
    setup::Setup,
};

/// How long a chat that just started or moved has to reach the ledger of the machine that
/// is asked about it. Shorter than what the asking machine waits.
const OWNER_KNOWN_WITHIN: Duration = Duration::from_secs(1);
/// How long another machine has to say when it was used.
const SAYS_WHEN_USED_WITHIN: Duration = Duration::from_secs(2);
/// How long another machine has to show a notification.
const SHOWS_WITHIN: Duration = Duration::from_secs(10);
const TEST_KEY: &str = "test";

/// What a chat's task has to tell.
pub struct Notice {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub tags: BTreeSet<Tag>,
    pub title: Option<String>,
    pub saying: Saying,
}

/// What one machine asks another.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeQuestion {
    /// Answered with the milliseconds since a person last used an app there, if
    /// the asking machine runs the chat.
    WhenUsed(ChatId),
    Show(Box<Show>),
    /// A person opened the chat on the asking machine.
    Seen(ChatId),
}

/// A notification as it travels. It never names a program.
#[derive(Clone, Serialize, Deserialize)]
pub struct Show {
    pub chat: ChatId,
    /// The tag that names the app.
    pub app: String,
    pub title: String,
    pub text: String,
    pub about: Mark,
    pub is_question: bool,
    /// Set if it can be answered with a button.
    pub question: Option<Answerable>,
    pub sound: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answered {
    Shown,
    /// The chat is open in a window in front, so nothing is shown anywhere.
    IsOpen,
    CannotShow,
    /// It took too long, and it may be on the screen.
    MayBeShown,
}

/// A button that a person clicked.
pub struct Answer {
    pub chat: ChatId,
    pub request: Mark,
    pub result: RawJson,
    shown: Show,
}

#[derive(Clone)]
pub struct Notifications(Arc<Shared>);

struct Shared {
    log: Arc<Log>,
    setup: Arc<Setup>,
    network: Network,
    notices: mpsc::UnboundedSender<Notice>,
    notifier: Notifier,
    windows: Mutex<Windows>,
    shown: Mutex<HashMap<ChatId, Remembered>>,
    generation: AtomicU64,
    /// Held while what is on the screen changes.
    changing: tokio::sync::Mutex<()>,
}

struct Remembered {
    show: Show,
    /// The key of the notification shown for `show`. No later notification of
    /// this machine has the same one, so a click from before a replacement
    /// cannot count for what replaced it.
    key: String,
    /// Whether this machine's log had the chat, so that its absence means that
    /// it was deleted.
    was_here: bool,
}

impl Notifications {
    /// Also returns the clicks, which only the chats can carry out.
    pub fn begin(
        log: Arc<Log>,
        setup: Arc<Setup>,
        network: Network,
        changes: &Changes,
    ) -> (Self, mpsc::UnboundedReceiver<Chosen>) {
        let (notices, to_deliver) = mpsc::unbounded_channel();
        let (notifier, choices) = Notifier::new(Bus::Session);
        let notifications = Self(Arc::new(Shared {
            log,
            setup,
            network,
            notices,
            notifier,
            windows: Mutex::default(),
            shown: Mutex::default(),
            generation: AtomicU64::default(),
            changing: tokio::sync::Mutex::default(),
        }));
        tokio::spawn(deliver(Arc::downgrade(&notifications.0), to_deliver));
        tokio::spawn(follow_changes(
            Arc::downgrade(&notifications.0),
            changes.follow(),
        ));

        (notifications, choices)
    }

    /// Never waits.
    pub fn tell(&self, notice: Notice) {
        let _ = self.0.notices.send(notice);
    }

    /// The window of one connection, which is in front of nothing yet.
    pub fn window(&self) -> Window {
        let id = self.windows().add();

        Window {
            notifications: self.clone(),
            id,
        }
    }

    pub async fn send_test(&self) -> Result<(), CommandError> {
        let notice = DesktopNotice {
            key: TEST_KEY.to_owned(),
            app: "Mycelium Runtime".to_owned(),
            desktop_entry: "mycelium-runtime".to_owned(),
            title: "Test".to_owned(),
            text: "Notifications work on this machine.".to_owned(),
            buttons: Vec::new(),
            has_sound: self.setting().unwrap_or_default().sound,
        };
        let shown = self.0.notifier.show(notice).await;

        shown.map_err(|_| {
            refusal(
                ErrorReason::Unavailable,
                "This machine has no desktop that shows notifications. Sign in to its desktop, then try again.",
            )
        })
    }

    pub async fn answer(&self, from: MachineId, question: NoticeQuestion, reply: CopyReply) {
        match question {
            NoticeQuestion::WhenUsed(chat) => {
                let is_owner = self.is_owner(&from, chat).await;
                let used = is_owner.then(|| self.when_used());
                reply.answer(Ok(used.flatten())).await;
            }
            NoticeQuestion::Show(show) => {
                reply.answer(Ok(self.show_for(&from, *show).await)).await;
            }
            NoticeQuestion::Seen(chat) => {
                reply.answer(self.seen_by(&from, chat).await).await;
            }
        }
    }

    async fn is_owner(&self, machine: &MachineId, chat: ChatId) -> bool {
        let network = &self.0.network;

        network
            .is_owner_within(machine, chat, OWNER_KNOWN_WITHIN)
            .await
    }

    fn when_used(&self) -> Option<u64> {
        let since = self.windows().since_used(Instant::now())?;

        Some(since.as_millis().try_into().unwrap_or(u64::MAX))
    }

    /// Shows what another machine asks for, if it runs the chat.
    async fn show_for(&self, from: &MachineId, show: Show) -> Answered {
        if !self.is_owner(from, show.chat).await {
            return Answered::CannotShow;
        }

        let network = &self.0.network;
        let group = match network.recorded_group(show.chat) {
            Some(group) => Some(group),
            None => self.state(show.chat).await.ok().map(|state| state.group),
        };
        let may_open = group.is_some_and(|group| network.may_open_here(show.chat, group).is_ok());
        if !may_open {
            return Answered::CannotShow;
        }

        self.show_here(show, false).await
    }

    async fn seen_by(&self, from: &MachineId, chat: ChatId) -> Result<(), CommandError> {
        let group = match self.0.network.recorded_group(chat) {
            Some(group) => group,
            None => self.state(chat).await?.group,
        };
        self.0.network.may_open(group, from)?;
        self.withdraw(chat).await;

        Ok(())
    }

    /// The answer to give for a click, if it was on a button. A click on the
    /// notification itself opens the app.
    pub async fn chosen(&self, chosen: Chosen) -> Option<Answer> {
        let (chat, _) = chosen.key.split_once(' ')?;
        let chat: ChatId = chat.parse().ok()?;
        let show = {
            let _changing = self.0.changing.lock().await;
            take_clicked(&mut self.shown(), chat, &chosen)?
        };
        let Some(button) = chosen.button else {
            self.open_app(chat, &show.app, chosen.activation_token)
                .await;
            return None;
        };
        let question = show.question.as_ref()?;
        if button != question.allow && button != question.reject {
            return None;
        }

        let result = json!({ "outcome": { "outcome": "selected", "optionId": button } });

        Some(Answer {
            chat,
            request: question.request,
            result: RawJson::of(&result).ok()?,
            shown: show,
        })
    }

    /// Says that a click did not answer, so nobody believes it did. What the
    /// chat has told since then stays.
    pub async fn not_answered(&self, answer: Answer, error: CommandError) {
        let show = Show {
            text: format!("Not answered: {}", error.message),
            question: None,
            ..answer.shown
        };
        self.show_here(show, true).await;
    }

    async fn show_here(&self, show: Show, only_if_nothing_newer: bool) -> Answered {
        let chat = show.chat;
        let changing = self.0.changing.lock().await;
        if self.windows().is_open(chat) {
            return Answered::IsOpen;
        }

        if only_if_nothing_newer && self.shown().contains_key(&chat) {
            return Answered::Shown;
        }

        let Some(app) = self.0.setup.desktop_apps.window(&show.app) else {
            return Answered::CannotShow;
        };
        let buttons = show.question.as_ref().map(|question| {
            let button = |id: &str, label: &str| Button {
                id: id.to_owned(),
                label: label.to_owned(),
            };
            vec![
                button(&question.allow, "Allow once"),
                button(&question.reject, "Deny"),
            ]
        });
        let generation = self.0.generation.fetch_add(1, Ordering::Relaxed);
        let key = notification_key(&show, generation);
        let notice = DesktopNotice {
            key: key.clone(),
            app: app.name.clone(),
            desktop_entry: app.desktop_entry.clone(),
            title: show.title.clone(),
            text: show.text.clone(),
            buttons: buttons.unwrap_or_default(),
            has_sound: show.sound,
        };
        let was_here = self.state(chat).await.is_ok();
        self.close(chat).await;
        let answered = match self.0.notifier.show(notice).await {
            Ok(()) => Answered::Shown,
            Err(NotShown::TooSlow) => Answered::MayBeShown,
            Err(NotShown::NoSession | NotShown::NoServer) => return Answered::CannotShow,
        };
        self.shown().insert(
            chat,
            Remembered {
                show,
                key,
                was_here,
            },
        );
        drop(changing);
        self.withdraw_if_over(chat).await;

        answered
    }

    async fn open_app(&self, chat: ChatId, tag: &str, activation_token: Option<String>) {
        let Some(app) = self.0.setup.desktop_apps.window(tag) else {
            return;
        };
        let mut command = Command::new(&app.program);
        command
            .arg("--chat")
            .arg(chat.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .process_group(0)
            .envs(self.0.notifier.desktop_variables().await)
            .env(
                RUNTIME_FOLDER_VARIABLE,
                &self.0.setup.sandbox.runtime_folder,
            );
        if let Some(token) = activation_token {
            command.env("XDG_ACTIVATION_TOKEN", token);
        }

        match command.spawn() {
            Ok(mut window) => {
                tokio::spawn(async move {
                    let _ = window.wait().await;
                });
            }
            Err(error) => eprintln!("{} could not be started: {error}", app.program.display()),
        }
    }

    async fn withdraw(&self, chat: ChatId) {
        let _changing = self.0.changing.lock().await;
        self.close(chat).await;
    }

    /// Only while `changing` is held.
    async fn close(&self, chat: ChatId) {
        let closed = self.shown().remove(&chat);
        if let Some(closed) = closed {
            self.0.notifier.withdraw(&closed.key).await;
        }
    }

    async fn withdraw_if_over(&self, chat: ChatId) {
        let remembered = self.shown().get(&chat).map(|it| {
            (
                it.key.clone(),
                it.show.is_question,
                it.show.about,
                it.was_here,
            )
        });
        let Some((key, is_question, about, was_here)) = remembered else {
            return;
        };
        let log = self.0.log.clone();
        let read = blocking(move || {
            let state = log.state(chat)?;
            let is_reached = has_reached(state.newest, about);
            let since = match is_reached {
                true => read_entries(&log, chat, FollowFrom::After(about))?,
                false => Vec::new(),
            };
            runtime_log::Result::Ok((state, since))
        });
        let is_over = match read.await {
            Ok((state, since)) => {
                if let Some(remembered) = self.shown().get_mut(&chat)
                    && remembered.key == key
                {
                    remembered.was_here = true;
                }

                is_over(is_question, about, &state, &since)
            }
            Err(runtime_log::Error::ChatNotFound(_)) => was_here,
            Err(error) => {
                eprintln!("Chat {chat} could not be read: {error}");
                false
            }
        };
        if !is_over {
            return;
        }

        let _changing = self.0.changing.lock().await;
        let is_still_shown = self.shown().get(&chat).is_some_and(|it| it.key == key);
        if is_still_shown {
            self.close(chat).await;
        }
    }

    async fn deliver(&self, notice: Notice) {
        let Some(setting) = self.setting() else {
            return;
        };
        let Saying {
            about,
            text,
            needs_person,
            is_question,
            question,
        } = notice.saying;
        if !is_wanted(setting.level(notice.group), needs_person) {
            return;
        }

        let Some(app) = self.0.setup.desktop_apps.tag_of(&notice.tags) else {
            return;
        };
        let show = Show {
            chat: notice.chat,
            app,
            title: notice.title.unwrap_or_else(|| "New chat".to_owned()),
            text,
            about,
            is_question,
            question,
            sound: setting.sound,
        };

        for machine in self.machines(notice.chat, notice.group).await {
            let answered = match machine {
                None => self.show_here(show.clone(), false).await,
                Some(machine) => self.ask_to_show(&machine, show.clone()).await,
            };
            if answered != Answered::CannotShow {
                return;
            }
        }
    }

    /// Those that hold the chat's log and may open it, the one used last first.
    /// `None` is this one.
    async fn machines(&self, chat: ChatId, group: Option<GroupId>) -> Vec<Option<MachineId>> {
        let network = &self.0.network;
        let here = (None, self.windows().since_used(Instant::now()));
        let others = network.copy_targets(group).into_iter();
        let others =
            others
                .filter(|machine| network.is_online(machine))
                .map(|machine| async move {
                    let question = NoticeQuestion::WhenUsed(chat);
                    let asked = network.ask_about_notice::<Option<u64>>(&machine, &question);
                    let used = timeout(SAYS_WHEN_USED_WITHIN, asked).await.ok()??;
                    Some((Some(machine), used.map(Duration::from_millis)))
                });
        let others = join_all(others).await.into_iter().flatten();
        let here = network.may_open_here(chat, group).is_ok().then_some(here);

        in_order(here.into_iter().chain(others).collect())
    }

    async fn ask_to_show(&self, machine: &MachineId, show: Show) -> Answered {
        if !self.0.network.is_online(machine) {
            return Answered::CannotShow;
        }

        let question = NoticeQuestion::Show(Box::new(show));
        let asked = self
            .0
            .network
            .ask_about_notice::<Answered>(machine, &question);
        let answered = timeout(SHOWS_WITHIN, asked).await;

        answered.ok().flatten().unwrap_or(Answered::MayBeShown)
    }

    /// Tells the machines that may have shown something of the chat.
    async fn tell_seen(&self, chat: ChatId) {
        let network = &self.0.network;
        let nodes = network.other_control_plane_nodes().into_iter();
        let mut machines: BTreeSet<_> = nodes.collect();
        machines.extend(network.find_owner(chat).await);
        if let Some(here) = network.machine() {
            machines.remove(&here);
        }

        let told = machines
            .into_iter()
            .filter(|machine| network.is_online(machine))
            .map(|machine| async move {
                let question = NoticeQuestion::Seen(chat);
                let asked = network.ask_about_notice::<()>(&machine, &question);
                let _ = timeout(SHOWS_WITHIN, asked).await;
            });
        join_all(told).await;
    }

    async fn state(&self, chat: ChatId) -> Result<ChatState, CommandError> {
        let log = self.0.log.clone();
        let state = blocking(move || log.state(chat)).await;

        state.map_err(refused)
    }

    /// `None` if it cannot be read, such as one from a newer version. Then nothing
    /// is told, because a person may have turned it off.
    fn setting(&self) -> Option<Setting> {
        let id = Setting::setting_id();
        let settings = self.0.network.settings().unwrap_or_default();
        let value = settings.into_iter().find(|(setting, _)| *setting == id);

        match value {
            Some((_, value)) => value.read().ok(),
            None => Some(Setting::default()),
        }
    }

    fn windows(&self) -> MutexGuard<'_, Windows> {
        self.0
            .windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn shown(&self) -> MutexGuard<'_, HashMap<ChatId, Remembered>> {
        self.0.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn deliver(notifications: Weak<Shared>, mut notices: mpsc::UnboundedReceiver<Notice>) {
    while let Some(notice) = notices.recv().await {
        let Some(notifications) = notifications.upgrade().map(Notifications) else {
            return;
        };
        notifications.deliver(notice).await;
    }
}

async fn follow_changes(
    notifications: Weak<Shared>,
    mut changes: tokio::sync::broadcast::Receiver<ChatId>,
) {
    loop {
        let changed = changes.recv().await;
        let Some(notifications) = notifications.upgrade().map(Notifications) else {
            return;
        };
        let chats = match changed {
            Ok(chat) => vec![chat],
            Err(RecvError::Lagged(_)) => notifications.shown().keys().copied().collect(),
            Err(RecvError::Closed) => return,
        };
        for chat in chats {
            notifications.withdraw_if_over(chat).await;
        }
    }
}

/// What the clicked notification said. A button counts only on the notification
/// that is shown now. A click on an earlier one still opens its chat.
fn take_clicked(
    shown: &mut HashMap<ChatId, Remembered>,
    chat: ChatId,
    chosen: &Chosen,
) -> Option<Show> {
    let current = shown.get(&chat)?;
    if current.key == chosen.key {
        return shown.remove(&chat).map(|clicked| clicked.show);
    }

    chosen.button.is_none().then(|| current.show.clone())
}

/// Differs between every notification this machine shows, so that a click from
/// before a replacement cannot count for what replaced it.
fn notification_key(show: &Show, generation: u64) -> String {
    let Mark { position, term } = show.about;
    format!("{} {} {} {generation}", show.chat, term.0, position.0)
}

/// Whether a log that ends at `newest` has the entry at `about`.
fn has_reached(newest: Mark, about: Mark) -> bool {
    newest.position >= about.position && newest.term >= about.term
}

/// Whether what a notification says is over. `since` are the entries after
/// `about`. A copy that is behind cannot tell.
fn is_over(is_question: bool, about: Mark, state: &ChatState, since: &[Entry]) -> bool {
    has_reached(state.newest, about)
        && is_overtaken(is_question, about, &state.open_requests, since)
}

fn is_overtaken(is_question: bool, about: Mark, open: &[OpenRequest], since: &[Entry]) -> bool {
    let is_archived = since.iter().any(
        |entry| matches!(entry.read(), Ok(Some(Event::ArchiveChanged(change))) if change.archived),
    );
    if is_archived {
        return true;
    }

    if is_question {
        return !open.iter().any(|open| open.position == about.position);
    }

    let has_new_prompt = since.iter().any(|entry| {
        matches!(
            entry.read(),
            Ok(Some(Event::PromptQueued(_) | Event::PromptAccepted(_)))
        )
    });
    has_new_prompt || open.iter().any(|open| open.position > about.position)
}

/// The one used last first. Those not used at all come last, this one first
/// among them.
fn in_order(mut machines: Vec<(Option<MachineId>, Option<Duration>)>) -> Vec<Option<MachineId>> {
    machines.sort_by_key(|(machine, used)| (used.is_none(), *used, machine.is_some()));

    machines.into_iter().map(|(machine, _)| machine).collect()
}

/// What the connections say about their windows.
#[derive(Default)]
struct Windows {
    last_id: u64,
    in_front: HashMap<u64, Option<ChatId>>,
    last_used: Option<Instant>,
}

impl Windows {
    fn add(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    fn put_in_front(&mut self, window: u64, chat: Option<ChatId>, now: Instant) {
        self.in_front.insert(window, chat);
        self.last_used = Some(now);
    }

    fn remove(&mut self, window: u64) {
        self.in_front.remove(&window);
    }

    fn is_open(&self, chat: ChatId) -> bool {
        self.in_front.values().any(|open| *open == Some(chat))
    }

    fn since_used(&self, now: Instant) -> Option<Duration> {
        self.last_used.map(|used| now.duration_since(used))
    }
}

/// Removed when it is dropped.
pub struct Window {
    notifications: Notifications,
    id: u64,
}

impl Window {
    pub fn in_front(&self, chat: Option<ChatId>) {
        self.notifications
            .windows()
            .put_in_front(self.id, chat, Instant::now());
        let Some(chat) = chat else {
            return;
        };
        let notifications = self.notifications.clone();
        tokio::spawn(async move {
            notifications.withdraw(chat).await;
            notifications.tell_seen(chat).await;
        });
    }

    pub fn not_in_front(&self) {
        self.notifications.windows().remove(self.id);
    }

    /// A person did something in this window.
    pub fn used(&self) {
        self.notifications.windows().last_used = Some(Instant::now());
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.not_in_front();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use runtime_protocol::{
        id::{Position, PromptId, Term},
        log::{ArchiveChanged, PromptQueued},
    };

    use super::*;

    fn machine(name: &str) -> Option<MachineId> {
        Some(MachineId::new(name))
    }

    fn mark(position: u64) -> Mark {
        Mark {
            position: Position(position),
            term: Term::FIRST,
        }
    }

    fn entry(event: impl Into<Event>) -> Entry {
        let event = event.into();
        Entry {
            position: Position(5),
            term: Term::FIRST,
            at: runtime_protocol::id::Timestamp(0),
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        }
    }

    fn open(position: u64) -> OpenRequest {
        OpenRequest {
            request: json!("1"),
            position: Position(position),
        }
    }

    #[test]
    fn the_machine_used_last_comes_first_and_this_one_first_of_the_unused() {
        let seconds = |seconds| Some(Duration::from_secs(seconds));

        let order = in_order(vec![
            (machine("unused"), None),
            (machine("older"), seconds(60)),
            (None, None),
            (machine("newer"), seconds(1)),
        ]);

        assert_eq!(
            order,
            [machine("newer"), machine("older"), None, machine("unused")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn use_is_counted_from_the_last_time_a_person_did_something() {
        let mut windows = Windows::default();
        assert_eq!(windows.since_used(Instant::now()), None);

        let window = windows.add();
        windows.put_in_front(window, None, Instant::now());
        tokio::time::advance(Duration::from_secs(90)).await;
        windows.remove(window);

        assert_eq!(
            windows.since_used(Instant::now()),
            Some(Duration::from_secs(90))
        );
    }

    #[tokio::test]
    async fn a_chat_is_open_while_a_window_in_front_has_it() {
        let chat = ChatId::generate();
        let mut windows = Windows::default();
        let (first, second) = (windows.add(), windows.add());
        windows.put_in_front(first, Some(chat), Instant::now());
        windows.put_in_front(second, None, Instant::now());
        assert!(windows.is_open(chat));

        windows.remove(first);

        assert!(!windows.is_open(chat));
    }

    fn question(chat: ChatId, position: u64) -> Show {
        Show {
            chat,
            app: "chat".to_owned(),
            title: "Atlas".to_owned(),
            text: format!("Question {position}"),
            about: mark(position),
            is_question: true,
            question: Some(Answerable {
                request: mark(position),
                allow: "allow".to_owned(),
                reject: "reject".to_owned(),
            }),
            sound: false,
        }
    }

    fn click(show: &Show, generation: u64, button: Option<&str>) -> Chosen {
        Chosen {
            key: notification_key(show, generation),
            button: button.map(str::to_owned),
            activation_token: None,
        }
    }

    fn remembered(show: &Show, generation: u64) -> Remembered {
        Remembered {
            show: show.clone(),
            key: notification_key(show, generation),
            was_here: true,
        }
    }

    #[test]
    fn a_late_click_on_an_earlier_question_never_answers_the_one_shown_now() {
        let chat = ChatId::generate();
        let (earlier, now) = (question(chat, 4), question(chat, 6));
        let mut shown = HashMap::from([(chat, remembered(&now, 1))]);

        assert!(take_clicked(&mut shown, chat, &click(&earlier, 0, Some("allow"))).is_none());
        assert!(take_clicked(&mut shown, chat, &click(&earlier, 0, None)).is_some());

        let clicked = take_clicked(&mut shown, chat, &click(&now, 1, Some("allow"))).unwrap();
        assert_eq!(clicked.text, "Question 6");
        assert!(shown.is_empty());
    }

    #[test]
    fn a_click_queued_before_a_replacement_does_not_answer_the_replacement() {
        let chat = ChatId::generate();
        let replaced = question(chat, 4);
        let replacement = question(chat, 4);
        let mut shown = HashMap::from([(chat, remembered(&replacement, 1))]);

        let queued = click(&replaced, 0, Some("allow"));
        assert!(take_clicked(&mut shown, chat, &queued).is_none());

        let kept = shown.get(&chat).unwrap();
        assert_eq!(kept.key, notification_key(&replacement, 1));
        assert_eq!(kept.show.question.as_ref().unwrap().request, mark(4));
    }

    #[test]
    fn a_question_is_over_once_its_request_is_closed() {
        assert!(!is_overtaken(true, mark(4), &[open(4)], &[]));
        assert!(is_overtaken(true, mark(4), &[open(6)], &[]));
    }

    #[test]
    fn an_end_is_over_once_something_new_happened() {
        let queued = PromptQueued {
            prompt: PromptId::generate(),
            content: RawJson::of(&json!([])).unwrap(),
        };

        assert!(!is_overtaken(false, mark(4), &[], &[]));
        assert!(is_overtaken(false, mark(4), &[], &[entry(queued)]));
        assert!(is_overtaken(false, mark(4), &[open(5)], &[]));
        let archived = entry(ArchiveChanged { archived: true });
        assert!(is_overtaken(false, mark(4), &[], &[archived]));
    }

    #[test]
    fn a_log_that_is_behind_has_not_reached_the_entry() {
        assert!(!has_reached(mark(3), mark(4)));
        assert!(has_reached(mark(4), mark(4)));
        let earlier_term = Mark {
            position: Position(9),
            term: Term(0),
        };
        assert!(!has_reached(earlier_term, mark(4)));
    }
}

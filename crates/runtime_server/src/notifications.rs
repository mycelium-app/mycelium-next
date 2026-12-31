//! Which machine shows a notification, and what happens on the one that does.
//! What there is to say is `notices.rs`.

use std::{
    collections::{BTreeSet, HashMap},
    future::pending,
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, Weak,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use futures_util::future::{join, join_all};
use runtime_log::{ChatState, Log, OpenRequest};
use runtime_notify::{Bus, Button, Chosen, NotShown, Notice as DesktopNotice, Notifier};
use runtime_protocol::{
    client::RUNTIME_FOLDER_VARIABLE,
    command::{CommandError, ErrorReason, FollowFrom},
    id::{ChatId, GroupId, MachineId, Mark, Tag},
    log::{Entry, Event},
    notifications::{Answered, NoticeQuestion, Notifications as Setting, Show},
    raw::RawJson,
};
use serde_json::json;
use tokio::{
    process::Command,
    sync::{broadcast::error::RecvError, mpsc},
    time::{Instant, sleep, timeout},
};

use crate::{
    blocking::blocking,
    changes::Changes,
    chat::read_entries,
    network::{CopyReply, Network},
    notices::{Saying, is_wanted},
    phones::{News, Phones},
    refusal::{refusal, refused},
    setup::{CHAT_TAG, Setup},
};

/// How long a chat that just started or moved has to reach the ledger of the machine that
/// is asked about it. Shorter than what the asking machine waits.
const OWNER_KNOWN_WITHIN: Duration = Duration::from_secs(1);
/// How long another machine has to say when it was used.
const SAYS_WHEN_USED_WITHIN: Duration = Duration::from_secs(2);
/// How long another machine has to show a notification.
const SHOWS_WITHIN: Duration = Duration::from_secs(10);
/// A person who used a machine within this time still is at it.
const IN_USE: Duration = Duration::from_mins(5);
/// How long a phone that could not be told something is left alone at first, and at most.
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_mins(15);
const TEST_KEY: &str = "test";

/// What a chat's task has to tell.
pub struct Notice {
    pub chat: ChatId,
    pub group: Option<GroupId>,
    pub tags: BTreeSet<Tag>,
    pub title: Option<String>,
    pub saying: Saying,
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
    phones: Mutex<Phones>,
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
            phones: Mutex::default(),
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
            NoticeQuestion::Withdraw(chat) => {
                let withdrawn = if self.is_owner(&from, chat).await {
                    self.withdraw(chat).await;
                    Ok(())
                } else {
                    Err(refusal(
                        ErrorReason::NotAllowed,
                        "Only the machine that runs the chat can withdraw its notification",
                    ))
                };
                reply.answer(withdrawn).await;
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
        let group = self.group(show.chat).await;
        let may_open = group.is_ok_and(|group| network.may_open_here(show.chat, group).is_ok());
        if !may_open {
            return Answered::CannotShow;
        }

        self.show_here(show, false).await
    }

    async fn seen_by(&self, from: &MachineId, chat: ChatId) -> Result<(), CommandError> {
        let group = self.group(chat).await?;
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

    /// A person opened the chat here or on a phone, so no machine shows it any more.
    pub async fn seen(&self, chat: ChatId) {
        self.withdraw(chat).await;
        self.tell_seen(chat).await;
    }

    async fn withdraw(&self, chat: ChatId) {
        self.phones().withdraw(chat);
        self.tell_phones();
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

    /// Whether what was told is over. `None` if this machine's log does not have the chat.
    async fn has_ended(&self, chat: ChatId, is_question: bool, about: Mark) -> Option<bool> {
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

        match read.await {
            Ok((state, since)) => Some(is_over(is_question, about, &state, &since)),
            Err(runtime_log::Error::ChatNotFound(_)) => None,
            Err(error) => {
                eprintln!("Chat {chat} could not be read: {error}");
                Some(false)
            }
        }
    }

    async fn withdraw_if_over(&self, chat: ChatId) {
        let told = self.phones().told(chat).cloned();
        if let Some(told) = told
            && self
                .has_ended(chat, told.is_question, told.about)
                .await
                .unwrap_or(true)
        {
            self.phones().withdraw_told(&told);
            self.tell_phones();
        }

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
        let ended = self.has_ended(chat, is_question, about).await;
        if ended.is_some()
            && let Some(remembered) = self.shown().get_mut(&chat)
            && remembered.key == key
        {
            remembered.was_here = true;
        }

        if !ended.unwrap_or(was_here) {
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
        let phones = if app == CHAT_TAG {
            self.0.network.phones(notice.group)
        } else {
            Vec::new()
        };
        let mut show = Show {
            chat: notice.chat,
            app,
            title: notice.title.unwrap_or_else(|| "New chat".to_owned()),
            text,
            about,
            is_question,
            needs_person,
            question,
            sound: setting.sound,
        };

        let (machines, phones_used) = join(
            self.machines(notice.chat, notice.group),
            self.used(notice.chat, phones.clone()),
        )
        .await;
        let machine_used = machines.iter().filter_map(|(_, used)| *used).min();
        let phone_used = phones_used.into_iter().filter_map(|(_, used)| used).min();
        let phone_rings = rings_on_phone(machine_used, phone_used);
        if phone_rings {
            self.show_on_phones(phones.clone(), &show).await;
            show.sound &= !self.phones().ring(&phones);
        }

        let mut answered = Answered::CannotShow;
        for (machine, _) in machines {
            answered = match machine {
                None => self.show_here(show.clone(), false).await,
                Some(machine) => self.ask_to_show(&machine, show.clone()).await,
            };
            if answered != Answered::CannotShow {
                break;
            }
        }

        if phone_rings {
            return;
        }

        if answered == Answered::IsOpen {
            self.phones().withdraw(show.chat);
            self.tell_phones();
        } else {
            show.sound &= answered == Answered::CannotShow;
            self.show_on_phones(phones, &show).await;
        }
    }

    /// Does not wait for the phones.
    async fn show_on_phones(&self, phones: Vec<MachineId>, show: &Show) {
        self.phones().show(phones, show);
        self.tell_phones();
        self.withdraw_if_over(show.chat).await;
    }

    /// Has a task for each phone that something is new for.
    fn tell_phones(&self) {
        let unserved = self.phones().begin_to_serve();
        for phone in unserved {
            tokio::spawn(serve_phone(
                Arc::downgrade(&self.0),
                self.0.network.clone(),
                phone,
            ));
        }
    }

    /// Whether the phone heard it.
    async fn tell_phone(&self, phone: &MachineId, news: News) -> bool {
        let network = &self.0.network;
        match news {
            News::Show(show) => {
                let group = self.group(show.chat).await;
                if !group.is_ok_and(|group| network.may_open(group, phone).is_ok()) {
                    self.phones().give_up(phone, &show);
                    return true;
                }

                self.phones().may_show(phone, show.chat);
                let question = NoticeQuestion::Show(Box::new(show.clone()));
                let asked = network.ask_about_notice::<Answered>(phone, &question);
                let answered = timeout(SHOWS_WITHIN, asked).await;
                match answered.ok().flatten() {
                    Some(Answered::Shown | Answered::MayBeShown) => {
                        self.phones().shows(phone, &show);
                    }
                    Some(Answered::IsOpen) => {
                        self.phones().shows_nothing(phone, show.chat);
                        self.seen(show.chat).await;
                    }
                    Some(Answered::CannotShow) => self.phones().give_up(phone, &show),
                    None => return false,
                }
            }
            News::Withdraw(chat) => {
                let question = NoticeQuestion::Withdraw(chat);
                let asked = network.ask_about_notice::<()>(phone, &question);
                if !matches!(timeout(SHOWS_WITHIN, asked).await, Ok(Some(()))) {
                    return false;
                }

                self.phones().shows_nothing(phone, chat);
            }
        }

        true
    }

    /// Those that hold the chat's log and may open it, the one used last first.
    /// `None` is this one. Each with how long ago that was.
    async fn machines(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
    ) -> Vec<(Option<MachineId>, Option<Duration>)> {
        let network = &self.0.network;
        let here = (None, self.windows().since_used(Instant::now()));
        let others = self.used(chat, network.copy_targets(group)).await;
        let others = others
            .into_iter()
            .map(|(machine, used)| (Some(machine), used));
        let here = network.may_open_here(chat, group).is_ok().then_some(here);

        in_order(here.into_iter().chain(others).collect())
    }

    /// How long ago each was used, of those that are online and answer.
    async fn used(
        &self,
        chat: ChatId,
        machines: impl IntoIterator<Item = MachineId>,
    ) -> Vec<(MachineId, Option<Duration>)> {
        let network = &self.0.network;
        let machines = machines.into_iter();
        let asked =
            machines
                .filter(|machine| network.is_online(machine))
                .map(|machine| async move {
                    let question = NoticeQuestion::WhenUsed(chat);
                    let asked = network.ask_about_notice::<Option<u64>>(&machine, &question);
                    let used = timeout(SAYS_WHEN_USED_WITHIN, asked).await.ok()??;
                    Some((machine, used.map(Duration::from_millis)))
                });
        join_all(asked).await.into_iter().flatten().collect()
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

    /// The control plane says it, or the log if this machine does not hear it from there.
    async fn group(&self, chat: ChatId) -> Result<Option<GroupId>, CommandError> {
        match self.0.network.recorded_group(chat) {
            Some(group) => Ok(group),
            None => Ok(self.state(chat).await?.group),
        }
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

    fn phones(&self) -> MutexGuard<'_, Phones> {
        self.0.phones.lock().unwrap_or_else(PoisonError::into_inner)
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

/// Brings one phone up to date, however long it is out of reach, and then ends.
async fn serve_phone(notifications: Weak<Shared>, network: Network, phone: MachineId) {
    let mut retry = FIRST_RETRY;
    loop {
        let next = {
            let Some(notifications) = notifications.upgrade().map(Notifications) else {
                return;
            };
            if !network.is_viewer(&phone) {
                notifications.phones().forget(&phone);
            }

            notifications.phones().go_on(&phone)
        };
        let Some((news, changed)) = next else {
            return;
        };

        let is_there = network.call(&phone).await;
        let Some(notifications) = notifications.upgrade().map(Notifications) else {
            return;
        };
        if is_there && notifications.tell_phone(&phone, news).await {
            retry = FIRST_RETRY;
            continue;
        }

        notifications.phones().missed(&phone);
        drop(notifications);
        let comes_back = async {
            if network.is_online(&phone) {
                pending().await
            } else {
                network.wait_until_online(&phone).await
            }
        };
        tokio::select! {
            () = comes_back => {}
            () = changed.notified() => {}
            () = sleep(retry) => {}
        }
        retry = LAST_RETRY.min(retry * 2);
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
            Err(RecvError::Lagged(_)) => {
                let mut chats = notifications.phones().chats();
                chats.extend(notifications.shown().keys());
                chats.into_iter().collect()
            }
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

/// Whether a phone makes the sound, and not a desktop. Each was used this long ago.
fn rings_on_phone(desktop: Option<Duration>, phone: Option<Duration>) -> bool {
    let Some(desktop) = desktop.filter(|used| *used < IN_USE) else {
        return true;
    };

    phone.is_some_and(|phone| phone < desktop)
}

/// The one used last first. Those not used at all come last, this one first
/// among them.
fn in_order(
    mut machines: Vec<(Option<MachineId>, Option<Duration>)>,
) -> Vec<(Option<MachineId>, Option<Duration>)> {
    machines.sort_by_key(|(machine, used)| (used.is_none(), *used, machine.is_some()));
    machines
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
        tokio::spawn(async move { notifications.seen(chat).await });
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
        notifications::Answerable,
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

        let order: Vec<_> = order.into_iter().map(|(machine, _)| machine).collect();
        assert_eq!(
            order,
            [machine("newer"), machine("older"), None, machine("unused")]
        );
    }

    #[test]
    fn a_phone_rings_unless_a_desktop_was_used_a_moment_ago_and_after_it() {
        let minutes = |minutes| Some(Duration::from_mins(minutes));

        assert!(rings_on_phone(None, None));
        assert!(rings_on_phone(minutes(5), None));
        assert!(rings_on_phone(minutes(3), minutes(1)));
        assert!(!rings_on_phone(minutes(4), None));
        assert!(!rings_on_phone(minutes(1), minutes(3)));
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
            needs_person: true,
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

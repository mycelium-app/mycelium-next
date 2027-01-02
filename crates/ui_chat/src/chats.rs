//! The chats of this app. Every action shows at once, and Runtime confirms it
//! or it is taken back.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    future::ready,
    mem,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui_kit::{App, Context, EventEmitter, component::Icon};
use runtime_client::{Answer, Connection, Lost, Remedy, Update};
use runtime_protocol::{
    account::Login,
    app,
    client::RequestError,
    command::{
        self, ChatProgress, ChatSummary, Command, ErrorReason, FollowFrom, FromServer,
        HarnessSummary, MachineSummary, Reply, RunningTurn, StartChat,
    },
    git::Repository,
    id::{
        AccountId, ChatId, GroupId, HarnessId, MachineId, Mark, ModelId, PromptId, RouteId, Tag,
        Timestamp,
    },
    log::{AgentChoice, ChatFolder, Entry, RouteChanged, Status},
    node_looks::NodeLooks,
    raw::RawJson,
    settings::{GroupPolicy, LimitChoices, PlaceChoice},
};
use tokio::sync::{mpsc, watch};
use ui_appearance::node_symbol;

use crate::{
    images::Message,
    network::{ModelNames, Network},
    outbox::{Outbox, Unsent},
    touch,
    transcript::{Delivery, Transcript},
};

/// How many entries a chat opens with, and gets at once when it reads older ones.
pub const PART: u32 = 200;
/// How long the person waits before the app says that it is loading.
const SLOW: Duration = Duration::from_millis(500);
/// After this, a message that Runtime has is not among the newest ones.
const COMES_WITHIN: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Connected,
    Lost(Lost),
}

/// Whether this machine is in a network of machines.
pub enum Membership {
    /// Runtime has not said yet.
    Unknown,
    Alone,
    In(Network),
}

/// How a chat starts.
pub struct ChatSetup {
    pub group: Option<GroupId>,
    pub route: RouteId,
    pub agent: Option<AgentChoice>,
    pub place: NewPlace,
    /// `None` follows the group.
    pub policy: Option<GroupPolicy>,
    /// Only what the policy offers.
    pub limits: LimitChoices,
}

/// Where a new chat works, and what its app calls it.
#[derive(Clone, Debug)]
pub struct NewPlace {
    pub folder: ChatFolder,
    /// The only machine it may run on. `None` lets Runtime choose.
    pub machine: Option<MachineId>,
    /// In addition to the tag that every chat of the app has.
    pub tags: BTreeSet<Tag>,
    /// Cloned into the chat's own folder before its first turn.
    pub repository: Option<Repository>,
}

pub struct Chat {
    pub transcript: Transcript,
    pub status: Status,
    /// What it is doing and how far it has got. Runtime says when that is over.
    pub progress: Option<ChatProgress>,
    /// The turn that was asked to stop.
    stopping: Option<RunningTurn>,
    /// The newest entry when the person asked for the agent to be tried again.
    retried_at: Option<Mark>,
    /// The newest entry when the person asked for the repository to be cloned again.
    cloned_again_at: Option<Mark>,
    /// The route it was started with or changed to, until its log says the same.
    new_route: Option<RouteChanged>,
    /// As for the route.
    new_place: Option<PlaceChoice>,
    new_limits: Option<LimitChoices>,
    /// How to start it, until Runtime has it.
    start: Option<StartChat>,
    /// Someone else starts it, and Runtime does not have it yet.
    is_awaited: bool,
    /// The answer to following it is due, and no newer status has overtaken it.
    status_due: bool,
    /// Why its next message has not started, if its log does not say so.
    pub waits_for: Option<String>,
    history_end: Option<Option<Mark>>,
    /// How often it was followed, so that only the newest answer counts.
    follows: u64,
    opening: Option<Opening>,
    reading: Option<Reading>,
    /// The entry before which nothing could be read.
    unread_before: Option<Mark>,
}

/// What a chat waits for that is being opened.
enum Opening {
    /// The answer, and perhaps what overtook it.
    Newest(Vec<Entry>),
    /// The newest entries, which come after this.
    Context(command::Context),
    /// All entries, from a node that cannot give a context.
    Whole,
    /// The end of what it was followed for before.
    Stopped,
}

/// Older entries are on their way.
struct Reading {
    number: u64,
    is_slow: bool,
}

impl Chat {
    fn new(status: Status) -> Self {
        Self {
            transcript: Transcript::default(),
            status,
            progress: None,
            stopping: None,
            retried_at: None,
            cloned_again_at: None,
            new_route: None,
            new_place: None,
            new_limits: None,
            start: None,
            is_awaited: false,
            status_due: false,
            waits_for: None,
            history_end: None,
            follows: 0,
            opening: None,
            reading: None,
            unread_before: None,
        }
    }

    /// Takes the answer to following it. Returns whether the node has to be asked for the
    /// whole chat.
    fn begin(&mut self, newest: Option<Mark>, context: Option<command::Context>) -> bool {
        self.history_end = Some(newest);
        let opening = self.opening.take();
        if self.has_history() {
            return false;
        }

        match (opening, context) {
            (Some(Opening::Newest(early)), Some(context)) if early.is_empty() => {
                self.opening = Some(Opening::Context(context));
                false
            }
            (Some(Opening::Newest(early)), Some(context)) => {
                self.transcript.begin(context);
                self.apply(early);
                false
            }
            (Some(Opening::Newest(_)), None) => {
                newest.is_some_and(|newest| newest.position.0 > PART.into())
            }
            _ => false,
        }
    }

    fn receive(&mut self, entries: Vec<Entry>) {
        let goes_on = self.transcript.goes_on_with(&entries);
        match self.opening.take() {
            None => self.apply(entries),
            Some(Opening::Context(context)) => {
                self.transcript.begin(context);
                self.apply(entries);
            }
            Some(Opening::Newest(mut early)) if !goes_on => {
                early.extend(entries);
                self.opening = Some(Opening::Newest(early));
            }
            Some(Opening::Stopped) => self.opening = Some(Opening::Stopped),
            opening => {
                self.opening = opening;
                if goes_on {
                    self.apply(entries);
                }
            }
        }
    }

    fn apply(&mut self, entries: Vec<Entry>) {
        for entry in entries {
            self.transcript.apply(entry);
            self.settle_choices();
        }
    }

    /// The entry to read older ones before. `None` if there are none, or some are on
    /// their way.
    pub fn earlier_than(&self) -> Option<Mark> {
        let before = self.transcript.earlier_than();
        before.filter(|_| self.opening.is_none() && self.reading.is_none())
    }

    /// Nothing older could be read when that was last asked for.
    pub fn is_unreadable(&self) -> bool {
        self.unread_before.is_some() && self.unread_before == self.transcript.first()
    }

    /// Older entries take so long that the person has to know.
    pub fn loads_slowly(&self) -> bool {
        self.reading.as_ref().is_some_and(|reading| reading.is_slow)
    }

    /// All entries that Runtime had when it began to follow the chat are here.
    pub fn has_history(&self) -> bool {
        self.history_end.is_some_and(|end| {
            end.is_none_or(|end| {
                let newest = self.transcript.newest();
                newest.is_some_and(|newest| newest.position >= end.position)
            })
        })
    }

    pub fn has_started(&self) -> bool {
        self.start.is_none() && !self.is_awaited
    }

    /// Its first message starts it, and without that message it is gone.
    pub fn starts_with_message(&self) -> bool {
        self.start.is_some()
    }

    fn has_unsent(&self) -> bool {
        let mut waiting = self.transcript.waiting().iter();
        waiting.any(|prompt| prompt.delivery == Delivery::Sending)
    }

    /// Stop was asked for, and the turn has not ended yet.
    pub fn stopping(&self) -> bool {
        self.stopping.is_some() && self.stopping == self.to_stop()
    }

    /// What a person may stop: the turn that runs, or else the clone that waits for
    /// the first prompt.
    pub fn to_stop(&self) -> Option<RunningTurn> {
        if let Some(running) = self.transcript.running() {
            return Some(running);
        }

        let is_early = matches!(self.status, Status::Starting | Status::Working);
        self.transcript.to_clone().filter(|_| is_early)?;
        let mut waiting = self.transcript.waiting().iter();
        let first = waiting.find(|prompt| prompt.delivery == Delivery::Queued)?;
        Some(RunningTurn::Prompt(first.id))
    }

    /// How its next turn runs. `None` until Runtime has said.
    pub fn next_route(&self) -> Option<&RouteChanged> {
        self.new_route.as_ref().or(self.transcript.route())
    }

    /// Where its next turn runs, as far as Runtime has said.
    pub fn next_place(&self) -> &PlaceChoice {
        self.new_place.as_ref().unwrap_or(self.transcript.place())
    }

    /// What it chooses for its next turn. Its policy may not offer all of it.
    pub fn next_limits(&self) -> &LimitChoices {
        self.new_limits.as_ref().unwrap_or(self.transcript.limits())
    }

    fn settle_choices(&mut self) {
        if self.new_route.as_ref() == self.transcript.route() {
            self.new_route = None;
        }

        self.new_place
            .take_if(|new| *new == *self.transcript.place());
        self.new_limits
            .take_if(|new| *new == *self.transcript.limits());
    }

    /// The agent is signed out or not installed, and nobody has tried it again.
    pub fn needs_agent(&self) -> bool {
        self.transcript.agent_unusable()
            && (self.retried_at.is_none() || self.retried_at != self.transcript.newest())
    }

    /// The repository was asked to be cloned again, and nothing newer has come.
    pub fn clones_again(&self) -> bool {
        self.cloned_again_at.is_some() && self.cloned_again_at == self.transcript.newest()
    }

    /// The repository and why, if its folder could not be cloned.
    pub fn failed_clone(&self) -> Option<(&Repository, &str)> {
        let paused = self.transcript.paused()?;
        let is_failed = paused.clone_failed;
        let repository = is_failed.then(|| self.transcript.to_clone()).flatten()?;
        (!self.clones_again()).then_some((repository, paused.detail.as_str()))
    }
}

/// Something a person did that Runtime can refuse.
#[derive(Clone, Debug)]
pub enum Action {
    Open(ChatId),
    Stop(ChatId, RunningTurn),
    /// Sends a prompt that Runtime still has again, which starts the agent.
    Retry(ChatId, PromptId, RawJson),
    /// Clones the repository of the chat again after that failed.
    CloneAgain(ChatId),
    /// Takes back a queued message, which is then written again.
    Withdraw(ChatId, PromptId, Message),
    /// Answers a question with the result the agent waits for.
    Answer(ChatId, Mark, RawJson),
    /// Changes how the chat runs from its next turn.
    ChangeRoute(ChatId, RouteChanged),
    /// Changes where the chat runs from its next turn.
    ChangePlace(ChatId, PlaceChoice),
    /// Replaces all that the chat chooses of its limits, from its next turn.
    ChangeLimits(ChatId, LimitChoices),
    /// Archives the chat, or takes it back.
    SetArchived(ChatId, bool),
    Delete(ChatId),
}

/// Runtime refused an action, and it no longer shows.
#[derive(Clone, Debug)]
pub struct Refused {
    pub action: Action,
    pub message: String,
}

/// Runtime took a queued message back, so the agent never gets it.
#[derive(Clone, Debug)]
pub struct TakenBack {
    pub chat: ChatId,
    pub message: Message,
}

/// Something went wrong that the person did not ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub title: String,
    pub message: String,
}

/// What was written in one chat is in another one now.
pub struct Replaced {
    pub chat: ChatId,
    pub new: ChatId,
}

/// The machines and the settings of the network were read again.
pub struct NetworkRead;

/// The list has come from Runtime, which it does after each new connection.
pub struct ListRead;

pub struct Chats {
    connection: Connection,
    /// Only chats that have it are listed, and every new one gets it.
    tag: Tag,
    link: Link,
    other_server: Option<Lost>,
    list: Option<Vec<ChatSummary>>,
    /// Changes to the list that overtook the list itself, while it is due.
    early: Option<Vec<FromServer>>,
    /// The login of each that chats without an account use.
    harnesses: Option<Vec<HarnessSummary>>,
    /// Every login on this machine.
    logins: Vec<HarnessSummary>,
    /// How many answers about the harnesses are due.
    checks: usize,
    machines: Vec<MachineSummary>,
    answers: Option<MachineId>,
    network: Membership,
    model_names: ModelNames,
    /// How often the network was read, so that only the newest answer counts.
    network_reads: u64,
    /// How often older entries were asked for.
    earlier_reads: u64,
    opened: HashMap<ChatId, Chat>,
    current: Option<ChatId>,
    is_covered: bool,
    deleting: BTreeSet<ChatId>,
    /// Chats that were archived or taken back here, until Runtime confirms it.
    archiving: HashMap<ChatId, bool>,
    /// When a message was sent in these chats here, until Runtime confirms it.
    sending: HashMap<ChatId, Timestamp>,
    /// Messages that were sent again, because Runtime may not have them.
    repeated: HashSet<PromptId>,
    /// Takes the messages to keep on disk, until the app closes.
    unsent: Option<watch::Sender<Vec<Unsent>>>,
}

impl EventEmitter<Refused> for Chats {}
impl EventEmitter<TakenBack> for Chats {}
impl EventEmitter<Replaced> for Chats {}
impl EventEmitter<Problem> for Chats {}
impl EventEmitter<app::Event> for Chats {}
impl EventEmitter<ListRead> for Chats {}
impl EventEmitter<NetworkRead> for Chats {}

impl Chats {
    pub fn new(
        connection: Connection,
        mut updates: mpsc::UnboundedReceiver<Update>,
        outbox: Outbox,
        tag: Tag,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            while let Some(update) = updates.recv().await {
                let handled = this.update(cx, |this, cx| this.handle(update, cx));
                if handled.is_err() {
                    return;
                }
            }
        })
        .detach();

        let Outbox {
            unsent,
            newest,
            mut failures,
        } = outbox;
        cx.spawn(async move |this, cx| {
            while let Some(message) = failures.recv().await {
                let title = "Messages are not being kept on disk".to_owned();
                let told = this.update(cx, |_, cx| cx.emit(Problem { title, message }));
                if told.is_err() {
                    return;
                }
            }
        })
        .detach();

        cx.observe_self(Self::keep_unsent).detach();
        cx.on_app_quit(|this, _| {
            this.unsent = None;
            ready(())
        })
        .detach();

        let mut chats = Self {
            connection,
            tag,
            link: Link::Connecting,
            other_server: None,
            list: None,
            early: None,
            harnesses: None,
            logins: Vec::new(),
            checks: 0,
            machines: Vec::new(),
            answers: None,
            network: Membership::Unknown,
            model_names: ModelNames::default(),
            network_reads: 0,
            earlier_reads: 0,
            opened: HashMap::new(),
            current: None,
            is_covered: false,
            deleting: BTreeSet::new(),
            archiving: HashMap::new(),
            sending: HashMap::new(),
            repeated: HashSet::new(),
            unsent: Some(newest),
        };
        for unsent in unsent {
            chats.restore(unsent);
        }

        chats
    }

    /// For what an app asks of Runtime besides its chats.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// Set while Runtime can be used, but is not the one of this app.
    pub fn other_server(&self) -> Option<&Lost> {
        self.other_server.as_ref()
    }

    /// Most recently active first. `None` until Runtime has sent them.
    pub fn list(&self) -> Option<impl Iterator<Item = &ChatSummary>> {
        let shown = |chat: &&ChatSummary| !self.deleting.contains(&chat.chat);
        self.list.as_ref().map(|list| list.iter().filter(shown))
    }

    /// The name people know it by, or its ID until Runtime has sent the names.
    pub fn harness_name(&self, harness: &HarnessId) -> String {
        let mut known = self.harnesses.iter().flatten();
        let known = known.find(|known| known.harness == *harness);
        known.map_or_else(|| harness.to_string(), |known| known.name.clone())
    }

    /// `None` if Runtime does not know the machine, or has not sent its name.
    pub fn machine_name(&self, machine: &MachineId) -> Option<&str> {
        let mut known = self.machines.iter();
        let known = known.find(|known| known.machine == *machine)?;
        Some(&known.name)
    }

    /// The icon of a machine in its colour. It has no name of its own.
    pub fn machine_symbol(&self, machine: &MachineId, cx: &App) -> Icon {
        let look = match &self.network {
            Membership::In(network) => network.node_look(machine),
            Membership::Unknown | Membership::Alone => NodeLooks::default().of(machine, None),
        };
        node_symbol(&look.icon, &look.colour, cx)
    }

    /// The machine whose Runtime answers. A phone is connected through it, and is itself the
    /// one that `machines` marks as this machine.
    pub fn answers(&self) -> Option<&MachineId> {
        self.answers.as_ref()
    }

    /// Those of the network. Empty until Runtime has sent them.
    pub fn machines(&self) -> &[MachineSummary] {
        &self.machines
    }

    /// `None` until Runtime has sent them.
    pub fn harnesses(&self) -> Option<&[HarnessSummary]> {
        self.harnesses.as_deref()
    }

    pub fn network(&self) -> &Membership {
        &self.network
    }

    /// `None` if it is on another machine than the one that answers, or Runtime has not
    /// sent it.
    pub fn login(&self, login: &Login) -> Option<&HarnessSummary> {
        let machine = login.machine.as_ref();
        let is_known = machine.is_none_or(|machine| self.answers.as_ref() == Some(machine));
        let mut logins = self.logins.iter().filter(|_| is_known);
        logins.find(|known| {
            known.harness == login.harness
                && known.account == login.account
                && known.sandboxed == login.sandboxed
        })
    }

    /// The name people know the model by, or its ID until Runtime has sent the names.
    pub fn model_name(
        &self,
        harness: &HarnessId,
        account: Option<AccountId>,
        model: &ModelId,
    ) -> String {
        let of_account = account.and_then(|account| self.model_names.get(account, model));
        if let Some(name) = of_account {
            return name.to_owned();
        }

        let harnesses = self.harnesses.iter().flatten();
        let mut offered = harnesses
            .filter(|known| known.harness == *harness)
            .flat_map(|known| &known.models);
        let offered = offered.find(|offered| offered.model == *model);
        offered.map_or_else(|| model.to_string(), |offered| offered.name.clone())
    }

    pub fn is_checking_harnesses(&self) -> bool {
        self.checks > 0
    }

    /// `None` while a new chat is being written.
    pub fn current(&self) -> Option<ChatId> {
        self.current
    }

    /// The open chat, if it is on the screen.
    pub fn looked_at(&self) -> Option<ChatId> {
        self.current.filter(|_| !self.is_covered)
    }

    /// On a phone another page can lie over the open chat.
    pub fn set_shown(&mut self, is_shown: bool, cx: &mut Context<Self>) {
        self.is_covered = !is_shown;
        cx.notify();
    }

    pub fn chat(&self, chat: ChatId) -> Option<&Chat> {
        self.opened.get(&chat)
    }

    pub fn summary(&self, chat: ChatId) -> Option<&ChatSummary> {
        let list = self.list.as_ref()?;
        list.iter().find(|summary| summary.chat == chat)
    }

    /// Where the folder of the chat is, if it is on this machine.
    pub fn local_folder(&self, chat: ChatId) -> Option<PathBuf> {
        let summary = self.summary(chat)?;
        let mut machines = self.machines.iter();
        let is_here = summary.machine.as_ref().is_none_or(|machine| {
            machines.any(|known| known.is_this_machine && known.machine == *machine)
        });
        let chosen = match &summary.folder {
            ChatFolder::Chosen(path) => Some(path),
            ChatFolder::Throwaway => None,
        };
        let path = summary.path.as_ref().or(chosen)?;
        is_here.then(|| PathBuf::from(path))
    }

    /// `None` if Runtime does not have the chat yet.
    pub fn archived(&self, summary: &ChatSummary) -> Option<bool> {
        let chat = self.opened.get(&summary.chat);
        let shown = self.archiving.get(&summary.chat).copied();
        let archived = shown.unwrap_or(summary.archived);
        chat.is_none_or(Chat::has_started).then_some(archived)
    }

    /// When a message was last sent in it or a turn last ended.
    pub fn last_active(&self, summary: &ChatSummary) -> Timestamp {
        let sent = self.sending.get(&summary.chat).copied();
        sent.unwrap_or(summary.last_active).max(summary.last_active)
    }

    /// Whether a message in this chat waits for the person to send it again.
    pub fn has_refused(&self, chat: ChatId) -> bool {
        let chat = self.opened.get(&chat);
        let mut waiting = chat.into_iter().flat_map(|chat| chat.transcript.waiting());
        waiting.any(|prompt| matches!(prompt.delivery, Delivery::Refused(_)))
    }

    /// Items of a chat that were added or changed since the last call.
    pub fn take_changed(&mut self, chat: ChatId) -> BTreeSet<usize> {
        self.opened
            .get_mut(&chat)
            .map(|chat| chat.transcript.take_changed())
            .unwrap_or_default()
    }

    pub fn bring_back_runtime(&mut self, remedy: Remedy, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.other_server = None;
        match remedy {
            Remedy::Start => self.connection.start_runtime(),
            Remedy::Restart => self.connection.restart_runtime(),
        }

        cx.notify();
    }

    pub fn write_new(&mut self, cx: &mut Context<Self>) {
        self.current = None;
        cx.notify();
    }

    pub fn open(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        self.current = Some(chat);
        self.watch(chat, cx);
        cx.notify();
    }

    /// Opens a chat that someone else starts, if Runtime does not have it yet. What
    /// is written in it is sent once Runtime has it.
    pub fn open_awaited(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        if self.summary(chat).is_none() {
            self.opened.entry(chat).or_insert_with(|| Chat {
                is_awaited: true,
                ..Chat::new(Status::Idle)
            });
        }

        self.open(chat, cx);
    }

    /// The chats that someone else has to start, and whether messages wait for it.
    pub fn awaited(&self) -> impl Iterator<Item = (ChatId, bool)> {
        let chats = self.opened.iter().filter(|(_, chat)| chat.is_awaited);
        chats.map(|(id, chat)| (*id, chat.has_unsent()))
    }

    /// An awaited chat was not started. The person can send its messages again.
    pub fn refuse_awaited(&mut self, id: ChatId, message: &str, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get(&id).filter(|chat| chat.is_awaited) else {
            return;
        };

        let waiting = chat.transcript.waiting().iter();
        let unsent: Vec<PromptId> = waiting
            .filter(|prompt| prompt.delivery == Delivery::Sending)
            .map(|prompt| prompt.id)
            .collect();
        for prompt in unsent {
            self.refuse(id, prompt, message.to_owned(), cx);
        }
    }

    /// Someone else starts another chat in the place of this one. What was written in it
    /// and not sent goes along.
    pub fn replace(&mut self, id: ChatId, new: ChatId, cx: &mut Context<Self>) {
        let is_awaited = self.opened.get(&id).is_some_and(|chat| chat.is_awaited);
        if is_awaited && let Some(chat) = self.opened.remove(&id) {
            self.opened.insert(new, chat);
            if let Some(sent) = self.sending.remove(&id) {
                self.sending.insert(new, sent);
            }
        }

        cx.emit(Replaced { chat: id, new });
        if self.current == Some(id) {
            self.open_awaited(new, cx);
        }

        if self.summary(new).is_some() {
            self.has_started(new, cx);
        }

        cx.notify();
    }

    /// Follows a chat without opening it.
    pub fn watch(&mut self, chat: ChatId, cx: &mut Context<Self>) {
        if !self.opened.contains_key(&chat) {
            let status = self.summary(chat).map_or(Status::Idle, |chat| chat.status);
            self.opened.insert(chat, Chat::new(status));
            if self.link == Link::Connected {
                self.follow(chat, cx);
            }

            cx.notify();
        }
    }

    /// Reads what is older than the first entry of a chat: this many entries, and on until
    /// one of them, if that is given. Does nothing while some are on their way.
    pub fn read_earlier(
        &mut self,
        id: ChatId,
        count: u32,
        back_to: Option<Mark>,
        cx: &mut Context<Self>,
    ) {
        let is_connected = self.link == Link::Connected;
        let chat = self.opened.get_mut(&id).filter(|_| is_connected);
        let Some((chat, before)) = chat.and_then(|chat| {
            let before = chat.earlier_than()?;
            Some((chat, before))
        }) else {
            return;
        };

        self.earlier_reads += 1;
        let number = self.earlier_reads;
        chat.unread_before = None;
        chat.reading = Some(Reading {
            number,
            is_slow: false,
        });
        let answer = self.connection.request(Command::ReadEarlier {
            chat: id,
            before,
            count,
            back_to,
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                let is_due = |chat: &&mut Chat| {
                    let reading = chat.reading.as_ref();
                    reading.is_some_and(|reading| reading.number == number)
                };
                let Some(chat) = this.opened.get_mut(&id).filter(is_due) else {
                    return;
                };

                chat.reading = None;
                match answer {
                    Ok(Reply::Earlier(earlier)) if !earlier.entries.is_empty() => {
                        if chat.transcript.first() == Some(before) {
                            chat.transcript.prepend(earlier);
                        }
                    }
                    Err(RequestError::Refused(error)) if error.reason == ErrorReason::Changed => {
                        this.follow(id, cx);
                    }
                    _ => chat.unread_before = Some(before),
                }

                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW).await;
            let _ = this.update(cx, |this, cx| {
                let reading = this
                    .opened
                    .get_mut(&id)
                    .and_then(|chat| chat.reading.as_mut());
                if let Some(reading) = reading.filter(|reading| reading.number == number) {
                    reading.is_slow = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Starts a chat with this prompt.
    pub fn send_first(&mut self, message: Message, new: ChatSetup, cx: &mut Context<Self>) {
        let chat = self.start(&message, new);
        self.send_prompt(chat, PromptId::generate(), message, cx);
    }

    /// Sends a prompt to a chat.
    pub fn send(&mut self, chat: ChatId, message: Message, cx: &mut Context<Self>) {
        self.send_prompt(chat, PromptId::generate(), message, cx);
    }

    /// Sends a refused prompt again.
    pub fn send_again(&mut self, chat: ChatId, prompt: PromptId, cx: &mut Context<Self>) {
        let refused = self.opened.get(&chat).and_then(|chat| {
            let mut waiting = chat.transcript.waiting().iter();
            waiting.find(|waiting| waiting.id == prompt)
        });
        if let Some(message) = refused.map(|waiting| waiting.message.clone()) {
            self.send_prompt(chat, prompt, message, cx);
        }
    }

    /// Gives up a prompt that Runtime has not confirmed, and its chat if that never started.
    pub fn discard(&mut self, id: ChatId, prompt: PromptId, cx: &mut Context<Self>) {
        if let Some(chat) = self.opened.get_mut(&id) {
            chat.transcript.discard(prompt);
            if chat.start.is_some() && chat.transcript.waiting().is_empty() {
                self.opened.remove(&id);
                self.forget(id, cx);
            }

            self.take_back_sent(id);
            cx.notify();
        }
    }

    pub fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        if self.start_with(&action) {
            cx.notify();
            return;
        }

        let command = match &action {
            Action::Open(chat) => return self.follow(*chat, cx),
            Action::Stop(chat, turn) => turn.stop(*chat),
            Action::Retry(chat, prompt, content) => Command::SendPrompt {
                chat: *chat,
                prompt: *prompt,
                content: content.clone(),
            },
            Action::CloneAgain(chat) => Command::CloneAgain { chat: *chat },
            Action::Withdraw(chat, prompt, _) => Command::WithdrawPrompt {
                chat: *chat,
                prompt: *prompt,
            },
            Action::Answer(chat, request, result) => Command::AnswerAgent {
                chat: *chat,
                request: *request,
                result: result.clone(),
            },
            Action::ChangeRoute(chat, new) => Command::SetRoute {
                chat: *chat,
                route: new.route,
                agent: new.agent.clone(),
            },
            Action::ChangePlace(chat, place) => Command::SetPlace {
                chat: *chat,
                place: place.clone(),
            },
            Action::ChangeLimits(chat, limits) => Command::SetLimits {
                chat: *chat,
                limits: limits.clone(),
            },
            Action::SetArchived(chat, archived) => Command::SetArchived {
                chat: *chat,
                archived: *archived,
            },
            Action::Delete(chat) => Command::DeleteChat { chat: *chat },
        };
        self.show(&action, true);
        let answer = self.connection.request(command);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                match (action, answer) {
                    (Action::Withdraw(chat, _, message), Ok(_)) => {
                        cx.emit(TakenBack { chat, message });
                    }
                    (Action::Delete(chat), Ok(_)) => this.forget(chat, cx),
                    (Action::Delete(chat), Err(error)) if is_gone(&error) => {
                        this.forget(chat, cx);
                    }
                    (
                        Action::ChangeRoute(chat, _)
                        | Action::ChangePlace(chat, _)
                        | Action::ChangeLimits(chat, _),
                        Ok(_),
                    ) => {
                        if let Some(chat) = this.opened.get_mut(&chat) {
                            chat.settle_choices();
                        }
                    }
                    (Action::SetArchived(chat, archived), Ok(_)) => {
                        this.settle_archived(chat, archived);
                    }
                    (action, Err(error)) if this.show(&action, false) => cx.emit(Refused {
                        action,
                        message: error.to_string(),
                    }),
                    _ => {}
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Shows an action as done or not done. Returns whether it still matters:
    /// Runtime may have settled it before it answered.
    fn show(&mut self, action: &Action, done: bool) -> bool {
        match action {
            Action::Open(_) => true,
            Action::Stop(chat, turn) => self.opened.get_mut(chat).is_some_and(|chat| {
                chat.stopping = done.then_some(*turn);
                chat.to_stop() == Some(*turn)
            }),
            Action::Retry(chat, ..) => self.opened.get_mut(chat).is_some_and(|chat| {
                chat.retried_at = chat.transcript.newest().filter(|_| done);
                chat.transcript.agent_unusable()
            }),
            Action::CloneAgain(chat) => self.opened.get_mut(chat).is_some_and(|chat| {
                chat.cloned_again_at = chat.transcript.newest().filter(|_| done);
                if done {
                    chat.stopping = None;
                }

                chat.failed_clone().is_some()
            }),
            Action::Withdraw(chat, prompt, _) => self
                .opened
                .get_mut(chat)
                .is_some_and(|chat| chat.transcript.set_withdrawn(*prompt, done)),
            Action::Answer(chat, request, result) => {
                self.opened.get_mut(chat).is_some_and(|chat| {
                    let result = done.then_some(result);
                    chat.transcript.set_answer(*request, result)
                })
            }
            Action::ChangeRoute(chat, new) => self.opened.get_mut(chat).is_some_and(|chat| {
                let started_with = chat.start.as_ref().map(route_of);
                let is_newest = show_choice(&mut chat.new_route, new, started_with, done);
                if is_newest {
                    chat.retried_at = chat.transcript.newest().filter(|_| done);
                }

                is_newest
            }),
            Action::ChangePlace(chat, new) => self.opened.get_mut(chat).is_some_and(|chat| {
                let started_with = chat.start.as_ref().map(|start| start.place.clone());
                show_choice(&mut chat.new_place, new, started_with, done)
            }),
            Action::ChangeLimits(chat, new) => self.opened.get_mut(chat).is_some_and(|chat| {
                let started_with = chat.start.as_ref().map(|start| start.limits.clone());
                show_choice(&mut chat.new_limits, new, started_with, done)
            }),
            Action::SetArchived(chat, archived) if done => {
                self.archiving.insert(*chat, *archived);
                true
            }
            Action::SetArchived(chat, archived) => {
                let is_newest = self.archiving.get(chat) == Some(archived);
                if is_newest {
                    self.archiving.remove(chat);
                }

                is_newest
            }
            Action::Delete(chat) if done => {
                if self.current == Some(*chat) {
                    self.current = None;
                }

                self.deleting.insert(*chat)
            }
            Action::Delete(chat) => self.deleting.remove(chat),
        }
    }

    /// Runtime did what was asked, and may not have sent the chat again yet.
    fn settle_archived(&mut self, id: ChatId, archived: bool) {
        if !self.show(&Action::SetArchived(id, archived), false) {
            return;
        }

        let mut list = self.list.iter_mut().flatten();
        if let Some(summary) = list.find(|summary| summary.chat == id) {
            summary.archived = archived;
        }
    }

    /// Changes how a chat starts that Runtime does not have and was not asked for.
    /// Returns whether this is such a change.
    fn start_with(&mut self, action: &Action) -> bool {
        let (Action::ChangeRoute(id, _) | Action::ChangePlace(id, _) | Action::ChangeLimits(id, _)) =
            action
        else {
            return false;
        };
        let is_connected = self.link == Link::Connected;
        let Some(chat) = self.opened.get_mut(id) else {
            return false;
        };

        let is_asked_for = is_connected && chat.status != Status::Failed;
        let Some(start) = chat.start.as_mut().filter(|_| !is_asked_for) else {
            return false;
        };

        match action {
            Action::ChangeRoute(_, new) => {
                start.route = new.route;
                start.agent.clone_from(&new.agent);
            }
            Action::ChangePlace(_, new) => start.place.clone_from(new),
            Action::ChangeLimits(_, new) => start.limits.clone_from(new),
            _ => {}
        }

        if let Membership::In(network) = &self.network {
            let sandbox = network.sandbox(start.group, &start.folder, &start.place, &start.limits);
            if let Some(sandbox) = sandbox {
                start.limits = sandbox.choices;
            }
        }

        chat.new_route = Some(route_of(start));
        chat.new_place = Some(start.place.clone());
        chat.new_limits = Some(start.limits.clone());
        true
    }

    fn start(&mut self, message: &Message, new: ChatSetup) -> ChatId {
        let mut tags = new.place.tags;
        tags.insert(self.tag.clone());
        let start = StartChat {
            chat: ChatId::generate(),
            group: new.group,
            folder: new.place.folder,
            tags,
            route: Some(new.route),
            limits: new.limits,
            place: PlaceChoice {
                machine: new.place.machine,
                policy: new.policy,
            },
            inputs: Default::default(),
            agent: new.agent,
            repository: new.place.repository,
        };
        let chat = start.chat;
        self.add_not_started(start, &message.text);
        self.current = Some(chat);
        chat
    }

    /// Shows a chat that Runtime does not have yet.
    fn add_not_started(&mut self, start: StartChat, text: &str) {
        let chat = start.chat;
        self.put(ChatSummary {
            chat,
            title: (!text.is_empty()).then(|| text.to_owned()),
            group: start.group,
            machine: start.place.machine.clone(),
            place: start.place.clone(),
            folder: start.folder.clone(),
            path: None,
            agent: start.agent.as_ref().map(|agent| agent.harness.clone()),
            tags: start.tags.clone(),
            status: Status::Starting,
            last_active: now(),
            archived: false,
            repository: start.repository.clone(),
        });
        let opened = Chat {
            new_route: Some(route_of(&start)),
            new_place: Some(start.place.clone()),
            new_limits: Some(start.limits.clone()),
            start: Some(start),
            ..Chat::new(Status::Starting)
        };
        self.opened.insert(chat, opened);
    }

    /// Shows a message the app still had when it was closed.
    fn restore(&mut self, unsent: Unsent) {
        let id = unsent.chat;
        let known = self.opened.contains_key(&id);
        match unsent.start {
            Some(start) if !known => self.add_not_started(start, &unsent.text),
            _ => {
                let chat = self.opened.entry(id);
                chat.or_insert_with(|| Chat::new(Status::Idle));
            }
        }

        if let Some(chat) = self.opened.get_mut(&id) {
            let message = Message {
                text: unsent.text,
                images: unsent.images,
            };
            chat.transcript.send(unsent.prompt, message);
        }

        if let Some(reason) = unsent.refused {
            self.set_refused(id, unsent.prompt, reason);
        }
    }

    fn keep_unsent(&mut self, _: &mut Context<Self>) {
        let mut unsent = Vec::new();
        for (id, chat) in &self.opened {
            for waiting in chat.transcript.waiting() {
                let refused = match &waiting.delivery {
                    Delivery::Sending => None,
                    Delivery::Refused(reason) => Some(reason.clone()),
                    Delivery::Queued | Delivery::Withdrawn => continue,
                };
                unsent.push(Unsent {
                    prompt: waiting.id,
                    chat: *id,
                    start: chat.start.clone(),
                    text: waiting.message.text.clone(),
                    images: waiting.message.images.clone(),
                    refused,
                });
            }
        }

        if let Some(newest) = &self.unsent {
            newest.send_replace(unsent);
        }
    }

    /// Shows a prompt and sends it. Without a connection it is sent, in its turn,
    /// once there is one.
    fn send_prompt(
        &mut self,
        id: ChatId,
        prompt: PromptId,
        message: Message,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = self.opened.get_mut(&id) else {
            return;
        };

        let content = message.content();
        chat.transcript.send(prompt, message);
        cx.notify();
        let start = chat.start.clone();
        let is_awaited = chat.is_awaited;
        if start.is_some() || is_awaited {
            self.set_not_started(id, Status::Starting);
        }

        let is_archived = self.summary(id).and_then(|summary| self.archived(summary));
        if is_archived == Some(true) {
            self.show(&Action::SetArchived(id, false), true);
        }

        self.sending.insert(id, now());
        self.sort();

        if self.link != Link::Connected || is_awaited {
            return;
        }

        let start = start.map(|start| self.connection.request(Command::StartChat(start)));
        let sent = self.connection.request(Command::SendPrompt {
            chat: id,
            prompt,
            content,
        });
        cx.spawn(async move |this, cx| {
            if let Some(start) = start {
                let started = start.await;
                let proceed = this.update(cx, |this, cx| this.started(id, prompt, started, cx));
                if !matches!(proceed, Ok(true)) {
                    return;
                }
            }

            let sent = sent.await;
            let _ = this.update(cx, |this, cx| match sent {
                Ok(_) => {
                    this.settle_sent(id);
                    if this.repeated.remove(&prompt) {
                        this.drop_once_older(id, prompt, cx);
                    }
                }
                Err(RequestError::Refused(error)) => this.refuse(id, prompt, error.message, cx),
                Err(RequestError::Disconnected) => {}
            });
        })
        .detach();
    }

    /// Runtime has a message that was sent again. If it does not come, it is older than what
    /// the chat has here.
    fn drop_once_older(&mut self, id: ChatId, prompt: PromptId, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(COMES_WITHIN).await;
            let _ = this.update(cx, |this, cx| {
                let chat = this.opened.get_mut(&id).filter(|chat| chat.has_history());
                let chat = chat.filter(|chat| chat.transcript.earlier_than().is_some());
                let Some(chat) = chat else {
                    return;
                };

                let mut waiting = chat.transcript.waiting().iter();
                let is_sending =
                    waiting.any(|known| known.id == prompt && known.delivery == Delivery::Sending);
                if is_sending {
                    chat.transcript.discard(prompt);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Runtime has a message, and may not have sent the chat again yet.
    fn settle_sent(&mut self, id: ChatId) {
        self.settle_archived(id, false);
        let mut list = self.list.iter_mut().flatten();
        let summary = list.find(|summary| summary.chat == id);
        if let Some((summary, sent)) = summary.zip(self.sending.remove(&id)) {
            summary.last_active = summary.last_active.max(sent);
        }
    }

    fn take_back_sent(&mut self, id: ChatId) {
        self.show(&Action::SetArchived(id, false), false);
        self.sending.remove(&id);
        self.sort();
    }

    fn started(
        &mut self,
        id: ChatId,
        prompt: PromptId,
        answer: Answer,
        cx: &mut Context<Self>,
    ) -> bool {
        match answer {
            Ok(_) => {
                self.has_started(id, cx);
                true
            }
            Err(RequestError::Refused(error)) => {
                self.refuse(id, prompt, error.message, cx);
                false
            }
            Err(RequestError::Disconnected) => false,
        }
    }

    fn refuse(&mut self, id: ChatId, prompt: PromptId, message: String, cx: &mut Context<Self>) {
        self.set_refused(id, prompt, message);
        self.take_back_sent(id);
        cx.notify();
    }

    fn set_refused(&mut self, id: ChatId, prompt: PromptId, message: String) {
        if let Some(chat) = self.opened.get_mut(&id) {
            chat.transcript.refuse(prompt, message);
            if !chat.has_started() {
                self.set_not_started(id, Status::Failed);
            }
        }
    }

    /// Sets the status of a chat that Runtime does not have yet.
    fn set_not_started(&mut self, id: ChatId, status: Status) {
        if let Some(chat) = self.opened.get_mut(&id) {
            chat.status = status;
        }

        let mut list = self.list.iter_mut().flatten();
        if let Some(summary) = list.find(|summary| summary.chat == id) {
            summary.status = status;
        }
    }

    fn follow(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get(&id) else {
            return;
        };

        let newest = chat.transcript.newest();
        let from = newest.map_or(FollowFrom::Newest(PART), FollowFrom::After);
        self.follow_from(id, from, cx);
    }

    /// Opens a chat anew, at its newest entries. What still comes of the old ones is ignored.
    fn open_anew(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get_mut(&id) else {
            return;
        };

        chat.follows += 1;
        chat.history_end = None;
        chat.opening = Some(Opening::Stopped);
        let follows = chat.follows;
        let stopped = self.connection.request(Command::Unfollow { chat: id });
        cx.spawn(async move |this, cx| {
            let stopped = stopped.await;
            let _ = this.update(cx, |this, cx| {
                let chat = this.opened.get(&id);
                let is_due = chat.is_some_and(|chat| chat.follows == follows);
                if is_due && !matches!(stopped, Err(RequestError::Disconnected)) {
                    this.follow(id, cx);
                }
            });
        })
        .detach();
    }

    fn follow_from(&mut self, id: ChatId, from: FollowFrom, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get_mut(&id) else {
            return;
        };

        chat.status_due = true;
        chat.history_end = None;
        chat.unread_before = None;
        chat.follows += 1;
        chat.opening = match from {
            FollowFrom::Newest(_) => Some(Opening::Newest(Vec::new())),
            FollowFrom::Start => Some(Opening::Whole),
            FollowFrom::After(_) => None,
        };
        let follows = chat.follows;
        let answer = self.connection.request(Command::Follow { chat: id, from });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| match answer {
                Ok(Reply::Following {
                    newest,
                    status,
                    progress,
                    context,
                }) => {
                    let chat = this.opened.get_mut(&id);
                    let Some(chat) = chat.filter(|chat| chat.follows == follows) else {
                        return;
                    };

                    let needs_whole = chat.begin(newest, context);
                    let due = chat.status_due;
                    cx.notify();
                    if due {
                        this.set_status(id, status, None, progress, cx);
                    }

                    if needs_whole {
                        this.follow_from(id, FollowFrom::Start, cx);
                    }
                }
                Err(error) if is_gone(&error) => {
                    if this.current == Some(id) {
                        cx.emit(Problem {
                            title: "The chat cannot be opened".to_owned(),
                            message: error.to_string(),
                        });
                    }

                    this.forget(id, cx);
                    cx.notify();
                }
                Err(RequestError::Refused(error)) => cx.emit(Refused {
                    action: Action::Open(id),
                    message: error.message,
                }),
                _ => {}
            });
        })
        .detach();
    }

    fn handle(&mut self, update: Update, cx: &mut Context<Self>) {
        if !matches!(update, Update::Message(_)) {
            self.other_server = None;
        }

        match update {
            Update::Connected => self.connected(cx),
            Update::OtherServer(other) => self.other_server = Some(other),
            Update::Connecting => self.link = Link::Connecting,
            Update::Disconnected(lost) => self.link = Link::Lost(lost),
            Update::Message(message) => self.receive(message, cx),
        }

        cx.notify();
    }

    fn connected(&mut self, cx: &mut Context<Self>) {
        self.link = Link::Connected;
        self.early = Some(Vec::new());
        let tags = [self.tag.clone()].into();
        let list = self.connection.request(Command::FollowChats { tags });
        cx.spawn(async move |this, cx| {
            if let Ok(Reply::Chats(list)) = list.await {
                let _ = this.update(cx, |this, cx| {
                    this.set_list(list, cx);
                    for change in this.early.take().unwrap_or_default() {
                        this.receive(change, cx);
                    }

                    cx.emit(ListRead);
                });
            }
        })
        .detach();
        self.load_harnesses(cx);
        drop(self.connection.request(Command::FollowNetwork));
        self.load_network(cx);

        let opened: Vec<ChatId> = self.opened.keys().copied().collect();
        for id in opened {
            self.catch_up(id, cx);
        }
    }

    /// Follows a chat again and repeats what Runtime has not confirmed.
    fn catch_up(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let started = self.opened.get(&id).is_some_and(Chat::has_started);
        if started {
            self.follow(id, cx);
        }

        self.send_unconfirmed(id, cx);
    }

    fn send_unconfirmed(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get(&id) else {
            return;
        };

        let waiting = chat.transcript.waiting().iter();
        let unconfirmed: Vec<_> = waiting
            .filter(|prompt| prompt.delivery == Delivery::Sending)
            .cloned()
            .collect();
        for prompt in unconfirmed {
            self.send_prompt(id, prompt.id, prompt.message, cx);
            self.repeated.insert(prompt.id);
        }
    }

    fn load_network(&mut self, cx: &mut Context<Self>) {
        self.network_reads += 1;
        let read = self.network_reads;
        let machines = self.connection.request(Command::ListMachines);
        let settings = self.connection.request(Command::ReadSettings);
        cx.spawn(async move |this, cx| {
            let machines = match machines.await {
                Ok(Reply::Machines(machines)) => machines,
                Err(RequestError::Disconnected) => return,
                Ok(_) | Err(_) => Vec::new(),
            };
            let settings = match settings.await {
                Ok(Reply::Settings(settings)) if !machines.is_empty() => Some(settings),
                Err(_) if !machines.is_empty() => return,
                _ => None,
            };
            let _ = this.update(cx, |this, cx| {
                if this.network_reads != read {
                    return;
                }

                let mut machines = machines;
                let mut known = machines.iter();
                let answers = known.find(|known| known.is_this_machine);
                this.answers = answers.map(|known| known.machine.clone());
                if let Some(phone) = touch::machine(cx) {
                    for known in &mut machines {
                        known.is_this_machine = known.machine == *phone;
                    }
                }

                this.machines = machines;
                this.network = settings.map_or(Membership::Alone, |settings| {
                    Membership::In(Network::new(settings))
                });
                this.load_model_names(cx);
                cx.notify();
                cx.emit(NetworkRead);
            });
        })
        .detach();
    }

    fn load_model_names(&mut self, cx: &mut Context<Self>) {
        let Membership::In(network) = &self.network else {
            return;
        };

        for account in network.accounts_to_name(&self.model_names) {
            let refresh = false;
            let answer = self
                .connection
                .request(Command::ListModels { account, refresh });
            cx.spawn(async move |this, cx| {
                if let Ok(Reply::Models(models)) = answer.await {
                    let _ = this.update(cx, |this, cx| {
                        this.model_names.add(models);
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    /// Finds out whether an agent that could not be used can be used now.
    pub fn check_agents_again(&mut self, cx: &mut Context<Self>) {
        let current = self.current.and_then(|chat| self.opened.get(&chat));
        let is_needed = current.is_some_and(Chat::needs_agent);
        if is_needed && self.link == Link::Connected && self.checks == 0 {
            self.load_harnesses(cx);
        }
    }

    fn load_harnesses(&mut self, cx: &mut Context<Self>) {
        self.checks += 1;
        let answer = self.connection.request(Command::ListHarnesses);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.checks -= 1;
                if let Err(RequestError::Refused(error)) = &answer {
                    cx.emit(Problem {
                        title: "The agents could not be listed".to_owned(),
                        message: error.message.clone(),
                    });
                }

                if let Ok(Reply::Harnesses(mut harnesses)) = answer {
                    this.logins.clone_from(&harnesses);
                    harnesses.retain(|harness| harness.account.is_none());
                    let sandboxed: BTreeSet<HarnessId> = harnesses
                        .iter()
                        .filter(|harness| harness.sandboxed)
                        .map(|harness| harness.harness.clone())
                        .collect();
                    harnesses.retain(|harness| {
                        harness.sandboxed || !sandboxed.contains(&harness.harness)
                    });
                    this.harnesses = Some(harnesses);
                }

                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn receive(&mut self, message: FromServer, cx: &mut Context<Self>) {
        let changes_list = matches!(
            message,
            FromServer::ChatChanged(_) | FromServer::ChatGone { .. }
        );
        if changes_list && let Some(early) = &mut self.early {
            early.push(message.clone());
        }

        match message {
            FromServer::Entries { chat, entries } => {
                if let Some(chat) = self.opened.get_mut(&chat) {
                    let was_unusable = chat.transcript.agent_unusable();
                    chat.receive(entries);

                    let now_unusable = chat.transcript.agent_unusable() && !was_unusable;
                    if now_unusable {
                        self.load_harnesses(cx);
                    }
                }
            }
            FromServer::Rewound { chat, to } => {
                if let Some(opened) = self.opened.get_mut(&chat) {
                    if matches!(opened.opening, Some(Opening::Stopped)) {
                        return;
                    }

                    let first = opened.transcript.earlier_than();
                    let is_before =
                        first.is_some_and(|first| to.is_none_or(|to| to < first.position));
                    let is_opening = matches!(
                        opened.opening,
                        Some(Opening::Newest(_) | Opening::Context(_))
                    );
                    opened.transcript.rewind(to);
                    if opened.history_end.is_some() {
                        opened.history_end = Some(opened.transcript.newest());
                    }

                    if is_before || is_opening {
                        self.open_anew(chat, cx);
                    }

                    self.send_unconfirmed(chat, cx);
                }
            }
            FromServer::StatusChanged {
                chat,
                status,
                waits_for,
                progress,
            } => self.set_status(chat, status, waits_for, progress, cx),
            FromServer::ChatChanged(summary) => {
                let chat = summary.chat;
                self.put(summary);
                self.has_started(chat, cx);
            }
            FromServer::ChatGone { chat } => self.forget(chat, cx),
            FromServer::NetworkChanged => {
                self.load_network(cx);
                self.check_agents_again(cx);
            }
            FromServer::App(event) => cx.emit(event),
            FromServer::Hello { .. }
            | FromServer::Answer { .. }
            | FromServer::MachineJoining { .. }
            | FromServer::SignIn(_) => {}
        }
    }

    fn set_status(
        &mut self,
        id: ChatId,
        status: Status,
        waits_for: Option<String>,
        progress: Option<ChatProgress>,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.opened.get_mut(&id) {
            chat.status = status;
            chat.waits_for = waits_for;
            chat.progress = progress;
            chat.status_due = false;
            cx.notify();
        }
    }

    /// Follows a chat this app thought Runtime does not have.
    fn has_started(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let Some(chat) = self.opened.get_mut(&id).filter(|chat| !chat.has_started()) else {
            return;
        };

        chat.start = None;
        let was_awaited = mem::take(&mut chat.is_awaited);
        self.follow(id, cx);
        if was_awaited {
            self.send_unconfirmed(id, cx);
        }
    }

    fn set_list(&mut self, list: Vec<ChatSummary>, cx: &mut Context<Self>) {
        for summary in &list {
            self.has_started(summary.chat, cx);
        }

        let not_started = self.list.take().unwrap_or_default().into_iter();
        let not_started = not_started.filter(|summary| {
            self.opened
                .get(&summary.chat)
                .is_some_and(|chat| chat.start.is_some())
        });
        self.list = Some(not_started.chain(list).collect());
        self.sort();
        cx.notify();
    }

    fn put(&mut self, summary: ChatSummary) {
        self.show(&Action::SetArchived(summary.chat, summary.archived), false);
        let list = self.list.get_or_insert_default();
        list.retain(|known| known.chat != summary.chat);
        list.push(summary);
        self.sort();
    }

    fn sort(&mut self) {
        let mut list = self.list.take();
        if let Some(list) = &mut list {
            list.sort_by_key(|chat| std::cmp::Reverse((self.last_active(chat), chat.chat)));
        }

        self.list = list;
    }

    /// Shows the person what they wrote if it goes with the chat, unless they
    /// deleted the chat here.
    fn forget(&mut self, id: ChatId, cx: &mut Context<Self>) {
        let chat = self.opened.remove(&id);
        let deleted_here = self.deleting.remove(&id);
        self.archiving.remove(&id);
        self.sending.remove(&id);
        let waiting = chat.iter().flat_map(|chat| chat.transcript.waiting());
        for prompt in waiting.filter(|prompt| prompt.delivery.is_unconfirmed() && !deleted_here) {
            cx.emit(Problem {
                title: "Not sent, because the chat was deleted".to_owned(),
                message: prompt.message.text.clone(),
            });
        }

        if let Some(list) = &mut self.list {
            list.retain(|chat| chat.chat != id);
        }

        if self.current == Some(id) {
            self.current = None;
        }
    }
}

fn route_of(start: &StartChat) -> RouteChanged {
    RouteChanged {
        route: start.route,
        agent: start.agent.clone(),
    }
}

/// Shows a choice, or what the chat has without it. Returns whether it is the
/// newest one, because an older one no longer shows.
fn show_choice<T: Clone + PartialEq>(
    shown: &mut Option<T>,
    new: &T,
    started_with: Option<T>,
    done: bool,
) -> bool {
    let is_newest = done || shown.as_ref() == Some(new);
    if is_newest {
        *shown = if done {
            Some(new.clone())
        } else {
            started_with
        };
    }

    is_newest
}

fn is_gone(error: &RequestError) -> bool {
    matches!(error, RequestError::Refused(error) if error.reason == ErrorReason::ChatNotFound)
}

fn now() -> Timestamp {
    let since_1970 = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since_1970.as_millis().try_into().unwrap_or(u64::MAX))
}

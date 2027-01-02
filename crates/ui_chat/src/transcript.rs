//! What a chat shows, worked out from its log entries.

use std::{
    collections::{BTreeSet, HashMap},
    mem,
    ops::Range,
};

use agent_client_protocol::{
    schema::MaybeUndefined,
    v2::schema::{
        ContentBlock, CreateElicitationRequest, CreateElicitationResponse, ElicitationAction,
        ElicitationContentValue, ElicitationMode, ElicitationSchema, PermissionOption,
        RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
        RequestPermissionSubject, SessionUpdate, ToolCallContent, ToolCallStatus, ToolCallUpdate,
        ToolKind, UpdateSessionNotification,
    },
};
use runtime_protocol::{
    command::{Context, Earlier, RunningTurn},
    git::Repository,
    id::{HarnessId, MachineId, Mark, Position, PromptId, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentStarting, ChatPaused, Entry, Event, ExitCause, MoveReason,
        RouteChanged, TurnOutcome, WithdrawnBy,
    },
    raw::RawJson,
    settings::{LimitChoices, PlaceChoice},
};
use serde_json::{Value, value::RawValue};

use crate::{
    images::{Message, Picture, picture_in, text_of},
    input::{Input, plain},
};

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A prompt the agent has.
    Prompt(Message),
    /// A prompt the agent refused, for as long as nothing was sent after it.
    TurnedAway(Message),
    /// Markdown from the agent.
    Answer(Message),
    Thought(Message),
    Tool(Tool),
    Question(Question),
    /// The chat went on elsewhere, without these files.
    Moved {
        machine: MachineId,
        missing_files: Vec<String>,
    },
    /// The chat went on in a new session, from this summary.
    Shortened(String),
    NotShortened {
        reason: String,
    },
    Notice(Notice),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tool {
    pub kind: ToolKind,
    pub title: String,
    pub state: ToolState,
    pub details: Vec<Detail>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Done,
    Failed,
    Cancelled,
    /// The agent stopped before it said how the call ended.
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    Text(String),
    Patch(String),
    Picture(Picture),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// The entry to name in the answer.
    pub request: Mark,
    pub title: String,
    pub description: Option<String>,
    /// The call of a tool that it is about.
    pub call: Option<Call>,
    /// What the agent wants to do, after `call`.
    pub subject: Vec<Detail>,
    pub ask: Ask,
    pub answer: Answer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub title: Option<String>,
    pub input: Option<Input>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Choose one of these.
    Choice(Vec<PermissionOption>),
    /// Fill in these fields, or decline.
    Form(Box<ElicitationSchema>),
    /// Open this address, or decline.
    Link(String),
    /// Something this app cannot show, so it can only be declined.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Open,
    /// What the person answered, in words.
    Given(String),
    /// Nobody can answer it any more.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    AgentChanged(HarnessId),
    ImagesLeftOut(u32),
    Warning(String),
    Stopped,
    CutShort {
        reason: String,
    },
    OutOfUsage {
        resets_at: Option<Timestamp>,
    },
    Failed {
        message: String,
    },
    AgentGone {
        cause: ExitCause,
        detail: String,
    },
    /// Plain text from the server of an app.
    FromApp(String),
}

/// A prompt the agent does not have yet.
#[derive(Clone, Debug, PartialEq)]
pub struct WaitingPrompt {
    pub id: PromptId,
    pub message: Message,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Shown before Runtime has confirmed it.
    Sending,
    Queued,
    /// Taken back before Runtime has confirmed it.
    Withdrawn,
    Refused(String),
}

impl Delivery {
    /// Only this app has the prompt, as far as it knows.
    pub fn is_unconfirmed(&self) -> bool {
        matches!(self, Self::Sending | Self::Refused(_))
    }
}

/// Entries of one chat, in order and without a gap, from some entry on. Until a rewind or
/// an older part, an item is only ever added at the end or changed in place.
#[derive(Default)]
pub struct Transcript {
    /// What still counts of the entries before those it has.
    context: Option<Context>,
    entries: Vec<Entry>,
    items: Vec<Item>,
    /// The entry that each item began with.
    origins: Vec<Mark>,
    /// The entry that is being read.
    reading: Option<Mark>,
    /// What began before the entries it has, and shows nothing until more of it comes.
    begun: Begun,
    waiting: Vec<WaitingPrompt>,
    changed: BTreeSet<usize>,
    route: Option<RouteChanged>,
    /// The route when the last turn or agent started.
    last_route: Option<RouteChanged>,
    place: PlaceChoice,
    limits: LimitChoices,
    agent: Option<AgentStarting>,
    running: Option<RunningTurn>,
    /// What its folder is cloned from.
    repository: Option<Repository>,
    /// Whether the repository is in the folder already.
    is_cloned: bool,
    /// Set if the agent cannot start until a person helps.
    unusable: Option<ExitCause>,
    paused: Option<ChatPaused>,
    process: ProcessItems,
    /// Where the turn of each accepted prompt starts, oldest first. `None` if that is before
    /// the entries it has.
    turns: Vec<(PromptId, Option<usize>)>,
    began: HashMap<Mark, usize>,
    queued: HashMap<PromptId, Mark>,
}

/// Which item each of the running agent's own IDs stands for. A new agent
/// process may use the same IDs again.
#[derive(Default)]
struct ProcessItems {
    messages: HashMap<(MessageKind, String), usize>,
    tools: HashMap<String, usize>,
    /// Only those the log has no answer to.
    questions: HashMap<String, usize>,
}

#[derive(Default)]
struct Begun {
    messages: HashMap<(MessageKind, String), BegunMessage>,
    tools: HashMap<String, (Mark, Tool)>,
}

struct BegunMessage {
    origin: Mark,
    item: Item,
    /// The entry that had its first text.
    began: Option<Mark>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum MessageKind {
    Answer,
    Thought,
}

impl MessageKind {
    fn item(self) -> Item {
        match self {
            Self::Answer => Item::Answer(Message::default()),
            Self::Thought => Item::Thought(Message::default()),
        }
    }
}

#[derive(serde::Deserialize)]
struct Envelope<'a> {
    id: Option<Value>,
    method: Option<&'a str>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cancelled {
    request_id: Value,
}

#[derive(serde::Deserialize)]
struct Unreadable {
    message: String,
}

impl Transcript {
    /// Whether a prompt the agent refused can be sent again: nothing newer is
    /// on its way.
    pub fn offers_resend(&self) -> bool {
        let mut waiting = self.waiting.iter();
        !waiting.any(|prompt| prompt.delivery.is_unconfirmed())
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// The entry that each item began with, in the order of the items. It stays the same
    /// when the items move.
    pub fn origins(&self) -> &[Mark] {
        &self.origins
    }

    /// The items of the turn that has this prompt, as far as they are here. `None` until the
    /// agent has it.
    pub fn turn(&self, prompt: PromptId) -> Option<Range<usize>> {
        let mut turns = self.turns.iter();
        let (_, start) = turns.find(|(accepted, _)| *accepted == prompt)?;
        let next = turns.find_map(|(_, next)| (next > start).then_some(*next).flatten());
        Some(start.unwrap_or_default()..next.unwrap_or(self.items.len()))
    }

    /// Whether an older part may have more of the turn that has this prompt.
    pub fn lacks_turn(&self, prompt: PromptId) -> bool {
        let mut turns = self.turns.iter();
        let mut waiting = self.waiting.iter();
        let is_whole = turns.any(|(known, start)| *known == prompt && start.is_some());
        let is_waiting = waiting.any(|waiting| waiting.id == prompt);
        self.earlier_than().is_some() && !is_whole && !is_waiting
    }

    /// Prompts the agent does not have yet, oldest first.
    pub fn waiting(&self) -> &[WaitingPrompt] {
        &self.waiting
    }

    /// The row of the message that began in this entry, as a search names it:
    /// its item, or its place after the items while the agent does not have it.
    pub fn row_of(&self, entry: Mark) -> Option<usize> {
        if let Some(item) = self.began.get(&entry) {
            return Some(*item);
        }

        let (prompt, _) = self.queued.iter().find(|(_, queued)| **queued == entry)?;
        let waiting = self.waiting.iter();
        let mut shown = waiting.filter(|waiting| waiting.delivery != Delivery::Withdrawn);
        let place = shown.position(|waiting| waiting.id == *prompt)?;
        Some(self.items.len() + place)
    }

    /// Takes back a queued prompt before Runtime has confirmed it, or puts it
    /// back. Returns whether the prompt is still waiting.
    pub fn set_withdrawn(&mut self, id: PromptId, withdrawn: bool) -> bool {
        let prompt = self.waiting.iter_mut().find(|prompt| prompt.id == id);
        let Some(prompt) = prompt else {
            return false;
        };

        prompt.delivery = if withdrawn {
            Delivery::Withdrawn
        } else {
            Delivery::Queued
        };
        true
    }

    /// Shows an answer before Runtime has confirmed it, or opens the question
    /// again. Returns whether the question still waits for an answer; one that
    /// does not is left as the log has it.
    pub fn set_answer(&mut self, request: Mark, result: Option<&RawJson>) -> bool {
        for index in self.process.questions.values().copied() {
            if let Item::Question(question) = &mut self.items[index]
                && question.request == request
            {
                question.answer = result.map_or(Answer::Open, |result| {
                    answer_given(&question.ask, result.as_str())
                });
                self.changed.insert(index);
                return true;
            }
        }

        false
    }

    /// How the next turn runs.
    pub fn route(&self) -> Option<&RouteChanged> {
        self.route.as_ref()
    }

    /// Where the next turn runs.
    pub fn place(&self) -> &PlaceChoice {
        &self.place
    }

    /// What the next turn may do, where its policy lets the chat choose.
    pub fn limits(&self) -> &LimitChoices {
        &self.limits
    }

    /// How the chat last ran.
    pub fn last_route(&self) -> Option<&RouteChanged> {
        self.last_route.as_ref()
    }

    /// The agent the chat last ran on.
    pub fn agent(&self) -> Option<&AgentStarting> {
        self.agent.as_ref()
    }

    /// The turn that has not ended.
    pub fn running(&self) -> Option<RunningTurn> {
        self.running
    }

    /// Its repository, as long as it is not in the folder yet.
    pub fn to_clone(&self) -> Option<&Repository> {
        self.repository.as_ref().filter(|_| !self.is_cloned)
    }

    /// Whether the agent is signed out or not installed, since it was last
    /// started.
    pub fn agent_unusable(&self) -> bool {
        self.unusable.is_some()
    }

    pub fn agent_signed_out(&self) -> bool {
        self.unusable == Some(ExitCause::SignedOut)
    }

    /// Why the chat last paused.
    pub fn paused(&self) -> Option<&ChatPaused> {
        self.paused.as_ref()
    }

    /// The oldest prompt Runtime has and the agent does not, with its content.
    pub fn next_queued(&self) -> Option<(PromptId, RawJson)> {
        let mut waiting = self.waiting.iter();
        let next = waiting.find(|prompt| prompt.delivery == Delivery::Queued)?;
        let context = self.context.iter().flat_map(|context| &context.entries);
        context
            .chain(&self.entries)
            .rev()
            .find_map(|entry| match entry.read() {
                Ok(Some(Event::PromptQueued(queued))) if queued.prompt == next.id => {
                    Some((queued.prompt, queued.content))
                }
                _ => None,
            })
    }

    /// Where to follow the chat from after a lost connection.
    pub fn newest(&self) -> Option<Mark> {
        self.entries.last().map(Entry::mark)
    }

    /// The first entry it has.
    pub fn first(&self) -> Option<Mark> {
        self.entries.first().map(Entry::mark)
    }

    /// The first entry it has, if the chat has older ones.
    pub fn earlier_than(&self) -> Option<Mark> {
        let context = self.context.as_ref()?;
        self.first().filter(|_| context.has_earlier)
    }

    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entry is missing between these and those it has.
    pub fn goes_on_with(&self, entries: &[Entry]) -> bool {
        let next = self
            .newest()
            .map_or(Position::FIRST, |it| it.position.next());
        entries.first().is_some_and(|first| first.position <= next)
    }

    /// Starts anew with entries that come after this context. Keeps what Runtime has not
    /// confirmed.
    pub fn begin(&mut self, context: Context) {
        self.rebuild(Some(context), Vec::new(), Vec::new());
    }

    /// Puts an older part before the entries it has. All that is shown stays, and what the
    /// older part began becomes whole.
    pub fn prepend(&mut self, earlier: Earlier) {
        let Earlier {
            mut entries,
            context,
        } = earlier;
        entries.append(&mut self.entries);
        let asked = self.process.questions.values();
        let answered: Vec<_> = asked
            .filter_map(|index| match &self.items[*index] {
                Item::Question(question) if question.answer != Answer::Open => {
                    Some((question.request, question.answer.clone()))
                }
                _ => None,
            })
            .collect();
        let changed = mem::take(&mut self.changed);
        let origins = mem::take(&mut self.origins).into_iter();
        let shown = origins.zip(mem::take(&mut self.items)).enumerate();
        let shown: HashMap<Mark, Item> = shown
            .filter(|(index, _)| !changed.contains(index))
            .map(|(_, row)| row)
            .collect();
        self.rebuild(Some(context), entries, Vec::new());
        for index in self.process.questions.values() {
            if let Item::Question(question) = &mut self.items[*index] {
                let mut answered = answered.iter();
                let given = answered.find(|(request, _)| *request == question.request);
                if let Some((_, answer)) = given {
                    question.answer = answer.clone();
                }
            }
        }

        let same = self.origins.iter().zip(&self.items);
        let same = same.map(|(origin, item)| shown.get(origin) == Some(item));
        self.changed = same
            .enumerate()
            .filter_map(|(index, is_same)| (!is_same).then_some(index))
            .collect();
    }

    /// Items that were added or changed since the last call.
    pub fn take_changed(&mut self) -> BTreeSet<usize> {
        mem::take(&mut self.changed)
    }

    /// Shows a prompt before Runtime has confirmed it. Sending a refused prompt
    /// again keeps its place.
    pub fn send(&mut self, id: PromptId, message: Message) {
        let prompt = WaitingPrompt {
            id,
            message,
            delivery: Delivery::Sending,
        };
        match self.waiting.iter_mut().find(|waiting| waiting.id == id) {
            Some(waiting) => *waiting = prompt,
            None => self.waiting.push(prompt),
        }
    }

    /// Does nothing once Runtime has confirmed the prompt.
    pub fn refuse(&mut self, id: PromptId, message: String) {
        let prompt = self.waiting.iter_mut().find(|prompt| prompt.id == id);
        if let Some(prompt) = prompt
            && prompt.delivery == Delivery::Sending
        {
            prompt.delivery = Delivery::Refused(message);
        }
    }

    /// Drops a prompt that Runtime has not confirmed.
    pub fn discard(&mut self, id: PromptId) {
        self.waiting
            .retain(|prompt| prompt.id != id || !prompt.delivery.is_unconfirmed());
    }

    /// Drops every entry after `to`, or all of them. A prompt whose entry is
    /// dropped is refused, so that the person decides whether to send it again.
    pub fn rewind(&mut self, to: Option<Position>) {
        let kept = to.map_or(0, |to| {
            self.entries.partition_point(|entry| entry.position <= to)
        });
        let mut entries = mem::take(&mut self.entries);
        let mut dropped = entries.split_off(kept);
        let mut context = self.context.take();
        if entries.is_empty()
            && let Some(context) = context.take()
        {
            let lost = context.entries.into_iter();
            let lost = lost.filter(|entry| to.is_none_or(|to| entry.position > to));
            dropped.splice(0..0, lost);
        }

        self.rebuild(context, entries, prompts_of(&dropped));
    }

    /// `lost` are prompts that Runtime has no more.
    fn rebuild(
        &mut self,
        context: Option<Context>,
        entries: Vec<Entry>,
        mut lost: Vec<WaitingPrompt>,
    ) {
        let waiting = mem::take(&mut self.waiting);
        *self = Self::default();
        for entry in context.iter().flat_map(|context| &context.entries) {
            self.show(entry);
        }

        self.hide_begun();
        self.context = context;
        for entry in entries {
            self.apply(entry);
        }

        let taken_back: Vec<PromptId> = waiting
            .iter()
            .filter(|prompt| prompt.delivery == Delivery::Withdrawn)
            .map(|prompt| prompt.id)
            .collect();
        lost.retain(|prompt| !taken_back.contains(&prompt.id));
        for id in taken_back {
            self.set_withdrawn(id, true);
        }

        let unconfirmed = waiting
            .into_iter()
            .filter(|prompt| prompt.delivery.is_unconfirmed());
        for prompt in lost.into_iter().chain(unconfirmed) {
            let known = self.waiting.iter().any(|known| known.id == prompt.id);
            if !known {
                self.waiting.push(prompt);
            }
        }
    }

    /// Leaves out the items of the context, which are only the beginnings of others.
    fn hide_begun(&mut self) {
        let process = mem::take(&mut self.process);
        let began: HashMap<usize, Mark> = self
            .began
            .drain()
            .map(|(mark, index)| (index, mark))
            .collect();
        let messages = process.messages.into_iter();
        self.begun.messages = messages
            .map(|(key, index)| {
                let begun = BegunMessage {
                    origin: self.origins[index],
                    item: self.items[index].clone(),
                    began: began.get(&index).copied(),
                };
                (key, begun)
            })
            .collect();
        let tools = process.tools.into_iter();
        self.begun.tools = tools
            .filter_map(|(id, index)| match &self.items[index] {
                Item::Tool(tool) => Some((id, (self.origins[index], tool.clone()))),
                _ => None,
            })
            .collect();
        for (_, start) in &mut self.turns {
            *start = None;
        }

        self.items.clear();
        self.origins.clear();
        self.changed.clear();
    }

    /// Adds the next entry. One that cannot be read shows nothing, and one the
    /// transcript already has changes nothing.
    pub fn apply(&mut self, entry: Entry) {
        let newest = self.entries.last().map(|newest| newest.position);
        if newest.is_some_and(|newest| entry.position <= newest) {
            return;
        }

        self.show(&entry);
        self.entries.push(entry);
    }

    fn show(&mut self, entry: &Entry) {
        let Ok(Some(event)) = entry.read() else {
            return;
        };

        self.reading = Some(entry.mark());
        match event {
            Event::PromptQueued(queued) => {
                self.settle_turned_away();
                self.take_waiting(queued.prompt);
                self.queued.insert(queued.prompt, entry.mark());
                let mut waiting = self.waiting.iter();
                let place = waiting.position(|prompt| prompt.delivery.is_unconfirmed());
                let prompt = WaitingPrompt {
                    id: queued.prompt,
                    message: Message::read(&queued.content),
                    delivery: Delivery::Queued,
                };
                self.waiting
                    .insert(place.unwrap_or(self.waiting.len()), prompt);
            }
            Event::PromptWithdrawn(withdrawn) => {
                let prompt = self.take_waiting(withdrawn.prompt);
                if let Some(prompt) = prompt.filter(|_| withdrawn.by == WithdrawnBy::Agent) {
                    self.add_prompt(withdrawn.prompt, Item::TurnedAway(prompt.message));
                }
            }
            Event::PromptAccepted(accepted) => self.accept(accepted.prompt),
            Event::TurnStarted(_) => {
                self.running.get_or_insert(RunningTurn::Own(entry.mark()));
            }
            Event::AgentStarting(starting) => {
                self.unusable = None;
                self.last_route.clone_from(&self.route);
                self.end_process();
                let harness = starting.harness.clone();
                let previous = self.agent.replace(starting);
                if previous.is_some_and(|previous| previous.harness != harness) {
                    self.add(Item::Notice(Notice::AgentChanged(harness)));
                }
            }
            Event::AcpMessage(message) => self.apply_message(entry.mark(), &message),
            Event::TurnEnded(ended) => self.end_turn(ended.outcome),
            Event::ChatMoved(moved) => {
                self.end_process();
                self.unusable = None;
                self.add(Item::Moved {
                    machine: moved.machine,
                    missing_files: moved.missing_files,
                });
            }
            Event::ImagesLeftOut(left) => {
                self.add(Item::Notice(Notice::ImagesLeftOut(left.count)));
            }
            Event::GitOutOfReach(git) => {
                self.add(Item::Notice(Notice::Warning(git.detail)));
            }
            Event::NotEnforced(missing) => {
                self.add(Item::Notice(Notice::Warning(missing.detail)));
            }
            Event::AppNoted(noted) => {
                self.add(Item::Notice(Notice::FromApp(noted.text)));
            }
            Event::ChatPaused(paused) => self.paused = Some(paused),
            Event::AgentExited(exited) => {
                let needs_person =
                    matches!(exited.cause, ExitCause::SignedOut | ExitCause::NotInstalled);
                self.unusable = needs_person.then_some(exited.cause);
                self.end_process();
                if exited.cause != ExitCause::Stopped {
                    self.agent_gone(exited.cause, exited.detail);
                }
            }
            Event::SummaryWritten(summary) => {
                if summary.reason == Some(MoveReason::Compaction) {
                    self.add(Item::Shortened(summary.text));
                }
            }
            Event::ChatNotShortened(failure) => {
                let reason = failure.detail;
                self.add(Item::NotShortened { reason });
            }
            Event::ChatCreated(created) => {
                self.limits = created.limits;
                self.route = Some(RouteChanged {
                    route: created.route,
                    agent: created.agent,
                });
            }
            Event::RouteChanged(changed) => {
                self.unusable = None;
                self.route = Some(changed);
            }
            Event::PlaceChanged(changed) => self.place = changed.place,
            Event::LimitsChanged(changed) => self.limits = changed.limits,
            Event::RepositoryChosen(chosen) => {
                self.repository = Some(chosen.repository);
                self.paused = None;
                self.is_cloned = false;
            }
            Event::RepositoryCloned(_) => self.is_cloned = true,
            Event::InputsGiven(_)
            | Event::ToolAllowed(_)
            | Event::TagsChanged(_)
            | Event::ArchiveChanged(_)
            | Event::ChatLeaving(_)
            | Event::SessionReady(_)
            | Event::StopRequested(_) => {}
        }
    }

    fn take_waiting(&mut self, id: PromptId) -> Option<WaitingPrompt> {
        let place = self.waiting.iter().position(|prompt| prompt.id == id)?;
        Some(self.waiting.remove(place))
    }

    fn accept(&mut self, id: PromptId) {
        let current = self.turns.last().map(|(_, start)| *start);
        let before = self.running.replace(RunningTurn::Prompt(id));
        let start = if before.and_then(RunningTurn::prompt).is_none() {
            self.last_route.clone_from(&self.route);
            None
        } else {
            current
        };
        self.turns
            .push((id, start.unwrap_or(Some(self.items.len()))));

        if let Some(prompt) = self.take_waiting(id) {
            self.add_prompt(id, Item::Prompt(prompt.message));
        }
    }

    fn add_prompt(&mut self, id: PromptId, item: Item) {
        let index = self.add(item);
        if let Some(entry) = self.queued.remove(&id) {
            self.began.insert(entry, index);
        }
    }

    /// Stops offering to send prompts again that the agent refused.
    fn settle_turned_away(&mut self) {
        for (index, item) in self.items.iter_mut().enumerate().rev() {
            if let Item::TurnedAway(message) = item {
                *item = Item::Prompt(mem::take(message));
                self.changed.insert(index);
            }
        }
    }

    fn end_turn(&mut self, outcome: TurnOutcome) {
        self.running = None;
        let notice = match outcome {
            TurnOutcome::Finished => return,
            TurnOutcome::Stopped => Notice::Stopped,
            TurnOutcome::CutShort { reason } => Notice::CutShort { reason },
            TurnOutcome::OutOfUsage { resets_at } => Notice::OutOfUsage { resets_at },
            TurnOutcome::Failed { message } => Notice::Failed { message },
        };
        self.add(Item::Notice(notice));
    }

    /// Takes the place of the failure of its turn when that says the same.
    fn agent_gone(&mut self, cause: ExitCause, detail: String) {
        let same = Item::Notice(Notice::Failed {
            message: detail.clone(),
        });
        let gone = Item::Notice(Notice::AgentGone { cause, detail });
        let last = self.items.len().saturating_sub(1);
        match self.items.last_mut() {
            Some(item) if *item == same => {
                *item = gone;
                self.changed.insert(last);
            }
            _ => {
                self.add(gone);
            }
        }
    }

    fn end_process(&mut self) {
        self.running
            .take_if(|turn| matches!(turn, RunningTurn::Own(_)));
        self.begun = Begun::default();
        let process = mem::take(&mut self.process);
        for index in process.questions.into_values() {
            if let Item::Question(question) = &mut self.items[index] {
                question.answer = Answer::Closed;
                self.changed.insert(index);
            }
        }

        for index in process.tools.into_values() {
            if let Item::Tool(tool) = &mut self.items[index]
                && tool.state == ToolState::Running
            {
                tool.state = ToolState::Unknown;
                self.changed.insert(index);
            }
        }
    }

    fn apply_message(&mut self, mark: Mark, message: &AcpMessage) {
        let Ok(envelope) = serde_json::from_str::<Envelope>(message.message.as_str()) else {
            return;
        };

        match (message.from, envelope.method) {
            (AcpSide::Agent, Some("session/update")) => {
                if let Some(notification) = read::<UpdateSessionNotification>(envelope.params) {
                    self.update(mark, notification.update);
                }
            }
            (AcpSide::Runtime, Some("session/request_permission")) => {
                let request = read::<RequestPermissionRequest>(envelope.params);
                if let (Some(id), Some(request)) = (envelope.id, request) {
                    self.ask(id, permission(mark, request, read(envelope.params)));
                }
            }
            (AcpSide::Agent, Some("elicitation/create")) => {
                let request = read::<CreateElicitationRequest>(envelope.params);
                if let Some(id) = envelope.id {
                    let question = match request {
                        Some(request) => elicitation(mark, request),
                        None => unreadable(mark, read(envelope.params)),
                    };
                    self.ask(id, question);
                }
            }
            (AcpSide::Agent | AcpSide::Runtime, Some("$/cancel_request")) => {
                if let Some(cancelled) = read::<Cancelled>(envelope.params) {
                    self.answer(&cancelled.request_id, None);
                }
            }
            (AcpSide::Client, None) => {
                if let Some(id) = envelope.id {
                    self.answer(&id, envelope.result.map(RawValue::get));
                }
            }
            _ => {}
        }
    }

    fn update(&mut self, mark: Mark, update: SessionUpdate) {
        match update {
            SessionUpdate::AgentMessageChunk(chunk) => {
                let id = chunk.message_id.to_string();
                self.append(mark, MessageKind::Answer, id, &chunk.content);
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                let id = chunk.message_id.to_string();
                self.append(mark, MessageKind::Thought, id, &chunk.content);
            }
            SessionUpdate::AgentMessage(message) => {
                let id = message.message_id.to_string();
                self.replace(mark, MessageKind::Answer, id, message.content);
            }
            SessionUpdate::AgentThought(thought) => {
                let id = thought.message_id.to_string();
                self.replace(mark, MessageKind::Thought, id, thought.content);
            }
            SessionUpdate::ToolCallUpdate(call) => self.update_tool(call),
            SessionUpdate::ToolCallContentChunk(chunk) => {
                if let Some(detail) = detail(chunk.content) {
                    self.tool(chunk.tool_call_id.to_string())
                        .details
                        .push(detail);
                }
            }
            _ => {}
        }
    }

    fn append(&mut self, mark: Mark, kind: MessageKind, id: String, block: &ContentBlock) {
        self.change_message(mark, kind, id, |shown| shown.push(block));
    }

    fn replace(
        &mut self,
        mark: Mark,
        kind: MessageKind,
        id: String,
        content: MaybeUndefined<Vec<ContentBlock>>,
    ) {
        let message = match content {
            MaybeUndefined::Value(blocks) => Message::of(&blocks),
            MaybeUndefined::Null => Message::default(),
            MaybeUndefined::Undefined => return,
        };
        self.change_message(mark, kind, id, |shown| *shown = message);
    }

    fn change_message(
        &mut self,
        mark: Mark,
        kind: MessageKind,
        id: String,
        change: impl FnOnce(&mut Message),
    ) {
        let key = (kind, id);
        let index = match self.process.messages.get(&key) {
            Some(index) => *index,
            None => {
                let index = match self.begun.messages.remove(&key) {
                    Some(begun) => {
                        let index = self.add_from(begun.origin, begun.item);
                        self.began.extend(begun.began.map(|mark| (mark, index)));
                        index
                    }
                    None => self.add(kind.item()),
                };
                self.process.messages.insert(key, index);
                index
            }
        };
        self.changed.insert(index);
        let (Item::Answer(message) | Item::Thought(message)) = &mut self.items[index] else {
            return;
        };

        let was_empty = message.text.is_empty();
        change(message);
        if kind == MessageKind::Answer && was_empty && !message.text.is_empty() {
            self.began.insert(mark, index);
        }
    }

    fn update_tool(&mut self, call: ToolCallUpdate) {
        let tool = self.tool(call.tool_call_id.to_string());
        match call.title {
            MaybeUndefined::Value(title) => tool.title = title,
            MaybeUndefined::Null => tool.title.clear(),
            MaybeUndefined::Undefined => {}
        }

        match call.kind {
            MaybeUndefined::Value(kind) => tool.kind = kind,
            MaybeUndefined::Null => tool.kind = ToolKind::default(),
            MaybeUndefined::Undefined => {}
        }

        match call.status {
            MaybeUndefined::Value(status) => tool.state = tool_state(&status),
            MaybeUndefined::Null => tool.state = ToolState::Running,
            MaybeUndefined::Undefined => {}
        }

        match call.content {
            MaybeUndefined::Value(content) => {
                tool.details = content.into_iter().filter_map(detail).collect();
            }
            MaybeUndefined::Null => tool.details.clear(),
            MaybeUndefined::Undefined => {}
        }
    }

    fn tool(&mut self, id: String) -> &mut Tool {
        let index = match self.process.tools.get(&id) {
            Some(index) => *index,
            None => {
                let index = match self.begun.tools.remove(&id) {
                    Some((origin, tool)) => self.add_from(origin, Item::Tool(tool)),
                    None => self.add(Item::Tool(Tool {
                        kind: ToolKind::default(),
                        title: String::new(),
                        state: ToolState::Running,
                        details: Vec::new(),
                    })),
                };
                self.process.tools.insert(id, index);
                index
            }
        };
        self.changed.insert(index);
        match &mut self.items[index] {
            Item::Tool(tool) => tool,
            _ => unreachable!("tool IDs only point at tools"),
        }
    }

    fn ask(&mut self, id: Value, question: Question) {
        let index = self.add(Item::Question(question));
        self.process.questions.insert(id.to_string(), index);
    }

    fn answer(&mut self, id: &Value, result: Option<&str>) {
        let Some(index) = self.process.questions.remove(&id.to_string()) else {
            return;
        };
        let Item::Question(question) = &mut self.items[index] else {
            return;
        };

        question.answer =
            result.map_or(Answer::Closed, |result| answer_given(&question.ask, result));
        self.changed.insert(index);
    }

    fn add(&mut self, item: Item) -> usize {
        let origin = self.reading.expect("items are only added for an entry");
        self.add_from(origin, item)
    }

    fn add_from(&mut self, origin: Mark, item: Item) -> usize {
        let index = self.items.len();
        self.items.push(item);
        self.origins.push(origin);
        self.changed.insert(index);
        index
    }
}

fn read<'a, T: serde::Deserialize<'a>>(json: Option<&'a RawValue>) -> Option<T> {
    serde_json::from_str(json?.get()).ok()
}

/// Prompts these entries brought and did not take back, as refused.
fn prompts_of(entries: &[Entry]) -> Vec<WaitingPrompt> {
    let mut prompts: Vec<WaitingPrompt> = Vec::new();
    for entry in entries {
        match entry.read() {
            Ok(Some(Event::PromptQueued(queued))) => prompts.push(WaitingPrompt {
                id: queued.prompt,
                message: Message::read(&queued.content),
                delivery: Delivery::Refused("The machine that had it was lost".to_owned()),
            }),
            Ok(Some(Event::PromptWithdrawn(withdrawn))) if withdrawn.by == WithdrawnBy::Person => {
                prompts.retain(|prompt| prompt.id != withdrawn.prompt);
            }
            _ => {}
        }
    }

    prompts
}

/// The text of what a tool gets, before it was read as values.
#[derive(serde::Deserialize)]
struct AskedInput<'a> {
    #[serde(borrow)]
    subject: InputSubject<'a>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputSubject<'a> {
    #[serde(borrow)]
    tool_call: InputCall<'a>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputCall<'a> {
    #[serde(borrow)]
    raw_input: Option<&'a RawValue>,
}

fn permission(
    request: Mark,
    asked: RequestPermissionRequest,
    input: Option<AskedInput>,
) -> Question {
    let call = match &asked.subject {
        Some(RequestPermissionSubject::ToolCall(subject)) => Some(Call {
            title: subject
                .tool_call
                .title
                .clone()
                .take()
                .map(|title| plain(&title)),
            input: input
                .and_then(|asked| asked.subject.tool_call.raw_input)
                .map(Input::of),
        }),
        _ => None,
    };
    Question {
        request,
        title: asked.title,
        description: asked.description,
        call,
        subject: asked.subject.map(subject).unwrap_or_default(),
        ask: Ask::Choice(asked.options),
        answer: Answer::Open,
    }
}

fn subject(subject: RequestPermissionSubject) -> Vec<Detail> {
    match subject {
        RequestPermissionSubject::Command(command) => vec![
            Detail::Text(command.command),
            Detail::Text(format!("In {}", command.cwd.0.display())),
        ],
        RequestPermissionSubject::ToolCall(subject) => {
            let content = subject.tool_call.content.take().unwrap_or_default();
            content.into_iter().filter_map(detail).collect()
        }
        RequestPermissionSubject::Other(other) => {
            let fields = serde_json::to_string_pretty(&other.fields);
            fields.ok().map(Detail::Text).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

fn elicitation(request: Mark, asked: CreateElicitationRequest) -> Question {
    let (description, ask) = match asked.mode {
        ElicitationMode::Form(form) => {
            let schema = form.requested_schema;
            (schema.description.clone(), Ask::Form(Box::new(schema)))
        }
        ElicitationMode::Url(link) => (None, Ask::Link(link.url)),
        _ => (None, Ask::Unknown),
    };
    Question {
        request,
        title: asked.message,
        description,
        call: None,
        subject: Vec::new(),
        ask,
        answer: Answer::Open,
    }
}

/// The agent waits for an answer to this too, so it has to be seen and declined.
fn unreadable(request: Mark, asked: Option<Unreadable>) -> Question {
    let message = asked.map(|asked| asked.message);
    Question {
        request,
        title: message.unwrap_or_else(|| "The agent has a question".to_owned()),
        description: None,
        call: None,
        subject: Vec::new(),
        ask: Ask::Unknown,
        answer: Answer::Open,
    }
}

fn answer_given(ask: &Ask, result: &str) -> Answer {
    let given = match ask {
        Ask::Choice(options) => chosen_name(options, result),
        Ask::Form(_) | Ask::Link(_) | Ask::Unknown => filled_in(ask, result),
    };
    given.map_or(Answer::Closed, Answer::Given)
}

fn chosen_name(options: &[PermissionOption], result: &str) -> Option<String> {
    let response: RequestPermissionResponse = serde_json::from_str(result).ok()?;
    let RequestPermissionOutcome::Selected(selected) = response.outcome else {
        return None;
    };

    let mut options = options.iter();
    let chosen = options.find(|option| option.option_id == selected.option_id)?;
    Some(chosen.name.clone())
}

fn filled_in(ask: &Ask, result: &str) -> Option<String> {
    let response: CreateElicitationResponse = serde_json::from_str(result).ok()?;
    match response.action {
        ElicitationAction::Accept(_) if matches!(ask, Ask::Link(_)) => Some("Opened".to_owned()),
        ElicitationAction::Accept(accepted) => {
            let content = accepted.content.unwrap_or_default();
            let given: Vec<String> = content.values().map(value_text).collect();
            Some(given.join(", "))
        }
        ElicitationAction::Decline => Some("Declined".to_owned()),
        _ => None,
    }
}

fn value_text(value: &ElicitationContentValue) -> String {
    match value {
        ElicitationContentValue::String(text) => text.clone(),
        ElicitationContentValue::Integer(number) => number.to_string(),
        ElicitationContentValue::Number(number) => number.to_string(),
        ElicitationContentValue::Boolean(true) => "Yes".to_owned(),
        ElicitationContentValue::Boolean(false) => "No".to_owned(),
        ElicitationContentValue::StringArray(texts) => texts.join(", "),
        _ => String::new(),
    }
}

fn detail(content: ToolCallContent) -> Option<Detail> {
    match content {
        ToolCallContent::Content(content) => Some(match picture_in(&content.content) {
            Some(picture) => Detail::Picture(picture),
            None => Detail::Text(text_of(&content.content)),
        }),
        ToolCallContent::Diff(diff) => diff.patch.map(|patch| Detail::Patch(patch.text)),
        _ => None,
    }
}

fn tool_state(status: &ToolCallStatus) -> ToolState {
    match status {
        ToolCallStatus::Completed => ToolState::Done,
        ToolCallStatus::Failed => ToolState::Failed,
        ToolCallStatus::Cancelled => ToolState::Cancelled,
        _ => ToolState::Running,
    }
}

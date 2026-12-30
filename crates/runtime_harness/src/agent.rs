use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    future::ready,
    io,
    path::PathBuf,
    time::Duration,
};

use runtime_keeper::{
    AttachError, Attachment, Cause, Disconnected, Entry, EntryKind, Event as KeeperEvent, Exit,
    Keeper, Launch, Receiver, Sender, StartError as KeeperStartError, StartFailure,
};
use runtime_protocol::{
    command::ModelSummary,
    harness::Compaction,
    id::{ChatId, PromptId},
    log::{
        Entry as LogEntry, Event, ExitCause, MoveReason, PromptWithdrawn, TurnEnded, TurnOutcome,
        WithdrawnBy,
    },
    raw::RawJson,
    settings::{ApiFormat, Percent},
    usage::UsageWindow,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{sync::mpsc, time::Instant};

use crate::{
    conversation::{Conversation, Record},
    harness::ProgramMissing,
    redact::without_secrets,
    settings::{SettingError, check, chosen},
    setup::{command, give_environment, make_places, set_environment},
    spec::{Spec, VariableError},
    summary::{NoSummary, Summary, tool_titles},
    usage::Refusal,
    version_1::{self, Version1},
};

/// How long an agent has to end a turn it was asked to stop.
const STOP_DEADLINE: Duration = Duration::from_secs(10);
/// How long an agent has to write a summary.
const SUMMARY_TIME: Duration = Duration::from_secs(120);
/// How long a process has to leave before it is killed.
const GRACE: Duration = Duration::from_secs(5);
const LARGEST_BATCH: usize = 256;
/// In hundredths of a percent. A summary still has to fit.
const TURN_NEARLY_FULL: u32 = 9_500;

/// Where the agents of a machine run.
#[derive(Clone, Debug)]
pub struct Agents {
    keeper: Keeper,
    folder: PathBuf,
}

/// A running agent. Dropping it leaves the agent running.
#[derive(Debug)]
pub struct Agent {
    spec: Spec,
    conversation: Conversation,
    version_1: Version1,
    receiver: Receiver,
    to_keeper: mpsc::UnboundedSender<ToKeeper>,
    seen: u64,
    /// Entries up to here existed when this connected.
    replay_through: u64,
    /// A new process begins in the replay, so what came before it is dropped.
    is_new: bool,
    last_sent: u64,
    last_echoed: u64,
    /// The prompt that no returned batch has settled yet.
    unsettled: Option<PromptId>,
    /// The number of the last line that carried a prompt.
    prompt_line: u64,
    wishes: VecDeque<Wish>,
    stop_by: Option<Instant>,
    is_leaving_turn: bool,
    summary_by: Option<Instant>,
    is_leaving: bool,
    events: Vec<Event>,
    reported_usage: Option<Vec<UsageWindow>>,
    refusal: Option<Refusal>,
    summary: Option<Summary>,
    /// What a summary was asked for, until a returned batch has it.
    owes_summary: Option<MoveReason>,
    images_left_out: usize,
}

pub use runtime_keeper::{Deadline, Moment};

/// What happened since the last batch.
#[derive(Debug)]
pub struct Batch {
    /// To be appended to the chat's log, in this order.
    pub events: Vec<Event>,
    /// To be stored with the events, and given to [`Agent::confirm`] after that.
    pub bookmark: RawJson,
    /// Every usage window of the account, if a new reading differs from the last.
    pub usage: Option<Vec<UsageWindow>>,
    /// The provider turned a request away.
    pub refusal: Option<Refusal>,
    /// What came of [`Agent::summarise`]: a text for [`Start::Summarised`]. Exactly one
    /// batch has it, at the latest the last one.
    ///
    /// [`Start::Summarised`]: crate::spec::Start::Summarised
    pub summary: Option<Summary>,
    /// How many images were left out of prompts, because the agent takes none or refused
    /// a prompt that came with earlier ones. A short text stands in their place.
    pub images_left_out: usize,
    /// What the agent used that no `TurnEnded` counts, such as for a summary or a turn that
    /// goes on elsewhere. Only the last batch has it, and only if the agent said so.
    pub unreported_tokens: Option<u64>,
    /// Set on the last batch.
    pub ended: Option<ExitCause>,
}

#[derive(Debug, Error)]
pub enum StartError {
    #[error(transparent)]
    ProgramMissing(#[from] ProgramMissing),
    #[error(transparent)]
    Setting(#[from] SettingError),
    #[error(transparent)]
    Variable(#[from] VariableError),
    #[error(transparent)]
    Keeper(#[from] KeeperStartError),
    #[error(transparent)]
    Attach(#[from] AttachError),
    #[error(transparent)]
    Disconnected(#[from] Disconnected),
    #[error("the agent's own folder could not be made: {0}")]
    Folder(#[source] io::Error),
    #[error("an API provider needs a model")]
    NoModel,
    #[error("{0} cannot use a provider that speaks {1:?}")]
    WrongFormat(&'static str, ApiFormat),
    #[error("the bookmark cannot be read: {0}")]
    Bookmark(#[source] serde_json::Error),
}

/// The option could take the agent away from the provider it was given.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("this option cannot be changed while the agent uses an API provider")]
pub struct LeavesProvider;

#[derive(Debug, Error)]
pub enum AgentError {
    /// Reconnecting finds out whether the agent still runs.
    #[error(transparent)]
    Disconnected(#[from] Disconnected),
    #[error("a message could not be written as JSON: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Default, Serialize, Deserialize)]
struct Bookmark {
    entry: u64,
    conversation: Conversation,
    #[serde(default)]
    version_1: Version1,
}

#[derive(Debug)]
enum Wish {
    Prompt {
        id: PromptId,
        content: RawJson,
    },
    Continue {
        id: PromptId,
        unfinished: Vec<String>,
    },
    CutShort(MoveReason),
    Summarise(MoveReason),
    EndLateSummary,
    Stop,
    SetOption {
        option: String,
        value: RawJson,
    },
    Answer {
        request: RawJson,
        result: RawJson,
    },
}

#[derive(Debug)]
enum ToKeeper {
    Line { number: u64, line: RawJson },
    Saved(u64),
    Deadline(Option<Deadline>),
    Stop,
}

impl Agents {
    /// `keeper_program` is where `runtime_keeper` is. `folder` holds one folder for
    /// each chat, and has to survive a reboot.
    pub fn new(keeper_program: impl Into<OsString>, folder: impl Into<PathBuf>) -> Self {
        Self {
            keeper: Keeper::new(keeper_program),
            folder: folder.into(),
        }
    }

    /// Starts an agent for a chat. Everything an earlier agent of the chat left
    /// must have been read first, through [`Agents::reconnect`]. The `deadline`
    /// already holds when the agent reads its first line.
    pub async fn start(
        &self,
        chat: ChatId,
        spec: Spec,
        deadline: Option<Deadline>,
    ) -> Result<Agent, StartError> {
        if let Some(provider) = &spec.provider {
            if spec.model.is_none() {
                return Err(StartError::NoModel);
            }

            if !spec.harness.api_formats().contains(&provider.format) {
                return Err(StartError::WrongFormat(
                    spec.harness.name(),
                    provider.format,
                ));
            }
        }

        check(spec.harness, &spec.settings)?;
        let program = spec.harness.find_program(spec.program.as_deref())?;
        let folder = self.folder_of(chat);
        let mut environment: BTreeMap<_, _> = std::env::vars_os().collect();
        set_environment(&spec, &mut environment);
        if spec.is_wrapped() {
            make_places(spec.harness, spec.port, &environment).map_err(StartError::Folder)?;
        }

        give_environment(&spec, &mut environment)?;
        let (program, arguments) = command(
            &spec.wrapper,
            &program,
            spec.harness.arguments().iter().copied(),
        );
        let launch = Launch {
            folder: folder.clone(),
            program,
            arguments,
            working_folder: spec.folder.clone().into(),
            environment: environment.into_iter().collect(),
            deadline,
            wait_for_previous: GRACE,
        };
        self.keeper.start(launch).await?;

        let (after, attachment) = match self.keeper.attach(&folder, 0).await {
            Err(AttachError::Trimmed { oldest_after }) => {
                let attachment = self.keeper.attach(&folder, oldest_after).await?;
                (oldest_after, attachment)
            }
            attachment => (0, attachment?),
        };
        let bookmark = Bookmark {
            entry: after,
            ..Bookmark::default()
        };
        Ok(Agent::new(spec, bookmark, attachment, true))
    }

    /// Picks up the agent of a chat after a restart, from the last bookmark that
    /// was stored. `None` if there is nothing left to pick up. What the agent did
    /// in the meantime has been read once this returns.
    pub async fn reconnect(
        &self,
        chat: ChatId,
        spec: Spec,
        bookmark: Option<&RawJson>,
    ) -> Result<Option<Agent>, StartError> {
        let bookmark: Bookmark = match bookmark {
            Some(bookmark) => bookmark.read().map_err(StartError::Bookmark)?,
            None => Bookmark::default(),
        };
        let folder = self.folder_of(chat);
        let attachment = match self.keeper.attach(&folder, bookmark.entry).await {
            Err(AttachError::Start(KeeperStartError::Refused(StartFailure::NothingKept))) => {
                return Ok(None);
            }
            attachment => attachment?,
        };
        let is_over = bookmark.conversation.ended().is_some();
        let has_more = attachment.last > bookmark.entry;
        let entry = bookmark.entry;
        let mut agent = Agent::new(spec, bookmark, attachment, false);
        if is_over && !has_more {
            agent.tell(ToKeeper::Saved(entry));
            return Ok(None);
        }

        agent.replay().await?;
        Ok(Some(agent))
    }

    fn folder_of(&self, chat: ChatId) -> PathBuf {
        self.folder.join(chat.to_string())
    }
}

impl Agent {
    fn new(spec: Spec, bookmark: Bookmark, attachment: Attachment, is_new: bool) -> Self {
        let (to_keeper, messages) = mpsc::unbounded_channel();
        tokio::spawn(write_to_keeper(attachment.sender, messages));
        let is_stopping = bookmark.conversation.is_stopping();
        let summary_reason = bookmark.conversation.summary_reason();
        Self {
            spec,
            reported_usage: bookmark.conversation.usage().map(<[_]>::to_vec),
            refusal: None,
            conversation: bookmark.conversation,
            version_1: bookmark.version_1,
            receiver: attachment.receiver,
            to_keeper,
            seen: bookmark.entry,
            replay_through: attachment.last,
            is_new,
            last_sent: attachment.last_input,
            last_echoed: attachment.last_input,
            unsettled: None,
            prompt_line: 0,
            wishes: VecDeque::new(),
            stop_by: is_stopping.then(|| Instant::now() + STOP_DEADLINE),
            summary_by: summary_reason.map(|_| Instant::now() + SUMMARY_TIME),
            summary: None,
            owes_summary: summary_reason,
            images_left_out: 0,
            is_leaving_turn: false,
            is_leaving: false,
            events: Vec::new(),
        }
    }

    async fn replay(&mut self) -> Result<(), Disconnected> {
        while self.is_replaying() {
            if let KeeperEvent::Entry(entry) = self.receiver.next().await? {
                self.take(entry);
            }
        }

        let settled = self.events.iter().rev().find_map(|event| match event {
            Event::PromptAccepted(accepted) => Some(accepted.prompt),
            Event::PromptWithdrawn(withdrawn) => Some(withdrawn.prompt),
            _ => None,
        });
        self.unsettled = self.conversation.pending_prompt().or(settled);
        if let Some(reason) = self.conversation.summary_reason() {
            self.owes_summary = Some(reason);
            self.summary_by = Some(Instant::now() + SUMMARY_TIME);
            if !self.conversation.is_summarising() {
                self.wishes.push_back(Wish::Summarise(reason));
            }
        }

        if self.conversation.goes_on_elsewhere() {
            self.leave_turn();
        }

        Ok(())
    }

    /// Waits for something to log. It has to be called all the time, also
    /// between turns, because this is what keeps the agent going. Dropping an
    /// unfinished call loses nothing.
    pub async fn next(&mut self) -> Result<Batch, AgentError> {
        loop {
            self.act()?;
            let has_news = !self.events.is_empty()
                || self.summary.is_some()
                || self.conversation.ended().is_some()
                || self.conversation.usage() != self.reported_usage.as_deref();
            let can_report = has_news && !(self.is_new && self.is_replaying());
            if can_report && self.events.len() >= LARGEST_BATCH {
                return self.batch();
            }

            tokio::select! {
                biased;
                event = self.receiver.next() => {
                    if let KeeperEvent::Entry(entry) = event? {
                        self.take(entry);
                    }
                }
                () = ready(()), if can_report => return self.batch(),
                () = sleep_until(self.stop_by), if self.stop_by.is_some() => self.close(),
                () = sleep_until(self.summary_by), if self.summary_by.is_some() => {
                    self.summary_by = None;
                    self.end_late_summary();
                }
            }
        }
    }

    /// Says that a batch is stored, so the keeper can forget what led to it.
    pub fn confirm(&self, bookmark: &RawJson) -> serde_json::Result<()> {
        let bookmark: Bookmark = bookmark.read()?;
        self.tell(ToKeeper::Saved(bookmark.entry));
        Ok(())
    }

    /// The prompt that was given to the agent, if no returned batch has said yet
    /// what became of it. It can no longer be withdrawn.
    pub fn pending_prompt(&self) -> Option<PromptId> {
        self.unsettled
    }

    /// Replaces the deadline at once, also when [`Agent::next`] is not being
    /// called. Without one the agent is never paused. A reconnected agent keeps
    /// the one it had.
    pub fn set_deadline(&self, deadline: Option<Deadline>) {
        self.tell(ToKeeper::Deadline(deadline));
    }

    /// The models the agent offers. Empty until it has a session.
    pub fn models(&self) -> &[ModelSummary] {
        self.conversation.models()
    }

    /// Gives the agent a prompt: a list of ACP content blocks. Repeating a
    /// prompt that the agent has does nothing. If a batch leaves the prompt neither
    /// pending nor accepted nor withdrawn, the agent refused the earlier images that came
    /// with it or its provider refused the request, and it can be given again.
    pub fn prompt(&mut self, id: PromptId, content: &RawJson) {
        let content = content.clone();
        self.unsettled = Some(id);
        self.wishes.push_back(Wish::Prompt { id, content });
    }

    /// Carries on with a prompt that another agent process accepted and did not
    /// finish. `unfinished` are the log entries of tool calls without a result.
    pub fn continue_prompt(&mut self, id: PromptId, unfinished: &[LogEntry]) {
        let unfinished = tool_titles(unfinished);
        self.unsettled = Some(id);
        self.wishes.push_back(Wish::Continue { id, unfinished });
    }

    /// Asks for a summary of the chat, for the session that takes over. It is written
    /// after the turns that were asked for before. Nothing of it is in [`Batch::events`]:
    /// it comes in [`Batch::summary`], two minutes after it was asked for at the latest.
    /// [`Agent::stop`] ends it early. Asking again before that batch does nothing, also
    /// after a reconnect.
    pub fn summarise(&mut self, reason: MoveReason) {
        if self.owes_summary.is_none() {
            self.owes_summary = Some(reason);
            self.summary_by = Some(Instant::now() + SUMMARY_TIME);
            self.wishes.push_back(Wish::Summarise(reason));
        }
    }

    /// Like [`Agent::summarise`], but cuts the turn short that runs now. No event says that
    /// it ended, also after a reconnect, because it goes on in the session that takes over.
    pub fn hand_over(&mut self, reason: MoveReason) {
        if self.owes_summary.is_none() {
            self.wishes.push_back(Wish::CutShort(reason));
            self.summarise(reason);
        }
    }

    /// What a summary was asked for that no returned batch has yet.
    pub fn summing_up_for(&self) -> Option<MoveReason> {
        self.owes_summary
    }

    fn end_late_summary(&mut self) {
        if self.conversation.is_summarising() {
            self.wishes.push_front(Wish::EndLateSummary);
        } else if let Some(reason) = self.owes_summary {
            let is_for_summary =
                |wish: &Wish| matches!(wish, Wish::CutShort(_) | Wish::Summarise(_));
            self.wishes.retain(|wish| !is_for_summary(wish));
            let text = Err(NoSummary::Stopped);
            self.summary = Some(Summary { reason, text });
        }
    }

    /// Whether the chat has become so long that it should go on from a summary, by what the
    /// agent says about its context and what a person set. Never during a turn. A chat that
    /// is left idle is shortened when its context is half as full.
    pub fn is_shortening_due(&self, is_left_idle: bool) -> bool {
        let is_free = self.is_free() && self.conversation.can_summarise();
        let chosen = chosen(&self.spec);
        if !is_free || !self.wishes.is_empty() || chosen.compaction != Some(Compaction::Runtime) {
            return false;
        }

        let Some(Percent(full)) = chosen.compact_at else {
            return false;
        };
        if is_left_idle {
            chosen.compact_when_idle == Some(true) && self.conversation.has_outgrown(full / 2)
        } else {
            self.conversation.has_outgrown(full)
        }
    }

    /// Whether a turn has left so little room that it should go on from a summary. An agent
    /// that always compacts its own chats makes room itself.
    pub fn is_turn_nearly_full(&self) -> bool {
        self.conversation.is_in_a_turn()
            && self.wishes.is_empty()
            && !self.spec.harness.always_compacts()
            && chosen(&self.spec).compaction == Some(Compaction::Runtime)
            && self.conversation.has_outgrown_in_a_turn(TURN_NEARLY_FULL)
    }

    /// Stops the turn. If the agent does not stop in time, its process is ended,
    /// and the turn with it.
    pub fn stop(&mut self) {
        self.wishes.push_back(Wish::Stop);
    }

    /// Changes one of the options in [`SessionReady::setup`], also during a turn.
    /// With a provider, the model stays the one of the [`Spec`].
    ///
    /// [`SessionReady::setup`]: runtime_protocol::log::SessionReady::setup
    pub fn set_option(&mut self, option: String, value: RawJson) -> Result<(), LeavesProvider> {
        if !self.conversation.keeps_provider(&option) {
            return Err(LeavesProvider);
        }

        self.wishes.push_back(Wish::SetOption { option, value });
        Ok(())
    }

    /// Answers a logged request of the agent with an ACP result. Nothing happens
    /// if the agent no longer waits for it.
    pub fn answer(&mut self, request: &RawJson, result: &RawJson) {
        self.wishes.push_back(Wish::Answer {
            request: request.clone(),
            result: result.clone(),
        });
    }

    /// Ends the agent. The last batch says when it is gone.
    pub fn close(&mut self) {
        self.stop_by = None;
        if !self.is_leaving {
            self.is_leaving = true;
            self.tell(ToKeeper::Stop);
        }
    }

    /// Like [`Agent::close`], but lets the agent say first what it used for a turn that
    /// another one goes on with: in [`Batch::unreported_tokens`], within 10 seconds. It gets
    /// no other prompt. No event says that the turn was stopped or a prompt withdrawn, also
    /// after a reconnect, which goes on with this.
    ///
    /// `is_resumed` says that the next agent has the same session. One whose session would
    /// then tell it to wait for the person is closed at once, and its count is lost.
    pub fn close_mid_turn(&mut self, is_resumed: bool) {
        if is_resumed && self.spec.harness.waits_after_a_cancel() {
            self.close();
        } else if !self.is_leaving_turn && !self.is_leaving {
            self.leave_turn();
        }
    }

    fn leave_turn(&mut self) {
        self.is_leaving_turn = true;
        self.stop_by = Some(Instant::now() + STOP_DEADLINE);
    }

    fn has_open_prompt(&self) -> bool {
        let is_prompt = |wish: &Wish| matches!(wish, Wish::Prompt { .. } | Wish::Continue { .. });
        self.wishes.iter().any(is_prompt)
            || self.prompt_line > self.last_echoed
            || self.conversation.pending_prompt().is_some()
    }

    fn is_free(&self) -> bool {
        self.conversation.can_take_prompt() && !self.version_1.is_in_a_turn()
    }

    fn is_replaying(&self) -> bool {
        self.seen < self.replay_through
    }

    fn is_up_to_date(&self) -> bool {
        !self.is_replaying() && self.last_echoed >= self.last_sent
    }

    /// Sends whatever is due. One message at a time, because what comes next
    /// depends on the journal having the one before.
    fn act(&mut self) -> serde_json::Result<()> {
        if self.is_replaying() || self.conversation.ended().is_some() {
            return Ok(());
        }

        if self.conversation.has_failed() {
            self.close();
        }

        while !self.is_leaving && self.is_up_to_date() {
            if let Some(message) = self.conversation.next_message(&self.spec)? {
                self.send(message)?;
                continue;
            }

            if self.is_leaving_turn {
                if let Some(message) = self.conversation.leave_turn()? {
                    self.send(message)?;
                } else if self.conversation.is_at_rest() {
                    self.close();
                }

                return Ok(());
            }

            let is_summarise = |wish: &Wish| matches!(wish, Wish::Summarise(_));
            let has_summary_before = |index| self.wishes.iter().take(index).any(is_summarise);
            let is_possible = |(index, wish): (usize, &Wish)| match wish {
                Wish::Prompt { .. } | Wish::Continue { .. } => {
                    self.is_free() && self.summary.is_none() && !has_summary_before(index)
                }
                Wish::Summarise(_) => self.is_free() && self.conversation.can_summarise(),
                Wish::SetOption { .. } => self.conversation.can_change_option(),
                Wish::Answer { .. } => !self.conversation.is_summarising(),
                Wish::CutShort(_) | Wish::EndLateSummary | Wish::Stop => true,
            };
            let next = self.wishes.iter().enumerate().position(is_possible);
            let Some(index) = next else {
                return Ok(());
            };
            let Some(wish) = self.wishes.remove(index) else {
                return Ok(());
            };

            if matches!(wish, Wish::Stop) {
                self.drop_prompts(index);
            }

            let is_prompt = matches!(wish, Wish::Prompt { .. } | Wish::Continue { .. });
            let is_too_late = matches!(wish, Wish::EndLateSummary)
                && self.conversation.is_summarising()
                && !self.conversation.is_stopping();
            match self.message_for(wish)? {
                Some(message) => {
                    self.send(message)?;
                    if is_prompt {
                        self.prompt_line = self.last_sent;
                    }
                }
                None if is_prompt && self.events.is_empty() => self.unsettled = None,
                None if is_too_late => self.close(),
                None => {}
            }
        }

        Ok(())
    }

    /// Prompts that were given before a stop and have not reached the agent.
    fn drop_prompts(&mut self, before: usize) {
        let later = self.wishes.split_off(before);
        for wish in std::mem::replace(&mut self.wishes, later).into_iter().rev() {
            match wish {
                Wish::Prompt { id, .. } => {
                    self.events.push(
                        PromptWithdrawn {
                            prompt: id,
                            by: WithdrawnBy::Person,
                        }
                        .into(),
                    );
                }
                Wish::Continue { .. } => {
                    let outcome = TurnOutcome::Stopped;
                    self.events.push(
                        TurnEnded {
                            outcome,
                            tokens: None,
                        }
                        .into(),
                    );
                }
                Wish::CutShort(_) => {}
                Wish::Summarise(reason) => {
                    let text = Err(NoSummary::Stopped);
                    self.summary = Some(Summary { reason, text });
                }
                other => self.wishes.push_front(other),
            }
        }
    }

    fn message_for(&self, wish: Wish) -> serde_json::Result<Option<RawJson>> {
        match wish {
            Wish::Prompt { id, content } => self.conversation.prompt(&self.spec, id, &content),
            Wish::Continue { id, unfinished } => {
                self.conversation
                    .continue_prompt(&self.spec, id, &unfinished)
            }
            Wish::CutShort(reason) => self.conversation.cut_short(reason),
            Wish::Summarise(reason) => self.conversation.summarise(&self.spec, reason).map(Some),
            Wish::EndLateSummary if !self.conversation.is_summarising() => Ok(None),
            Wish::EndLateSummary | Wish::Stop => self.conversation.stop(),
            Wish::SetOption { option, value } => {
                if !self.conversation.keeps_provider(&option) {
                    return Ok(None);
                }

                self.conversation.set_option(&option, &value).map(Some)
            }
            Wish::Answer { request, result } => self.conversation.answer(&request, &result),
        }
    }

    fn send(&mut self, message: RawJson) -> serde_json::Result<()> {
        let line = if self.spec.harness.speaks_version_1() {
            version_1::to_agent(&message)?
        } else {
            message
        };
        self.last_sent += 1;
        let number = self.last_sent;
        self.tell(ToKeeper::Line { number, line });
        Ok(())
    }

    /// If the writer is gone, so is the connection, and [`Agent::next`] says so.
    fn tell(&self, message: ToKeeper) {
        let _ = self.to_keeper.send(message);
    }

    fn take(&mut self, entry: Entry) {
        self.seen = entry.number;
        let text = String::from_utf8_lossy(&entry.bytes).into_owned();
        let record = match entry.kind {
            EntryKind::Started => {
                self.conversation = Conversation::default();
                self.version_1 = Version1::default();
                if self.is_new {
                    self.events.clear();
                    self.refusal = None;
                    self.summary = None;
                    self.images_left_out = 0;
                }

                return;
            }
            EntryKind::Input { number } => {
                self.last_echoed = number;
                Record::Input(text)
            }
            EntryKind::Output { .. } => Record::Output(text),
            EntryKind::Paused | EntryKind::Resumed => return,
            EntryKind::Ended(ended) => Record::Exited {
                cause: match ended.cause {
                    Cause::Stop => ExitCause::Stopped,
                    Cause::Deadline | Cause::KeeperStopped | Cause::KeeperLost => {
                        ExitCause::Interrupted
                    }
                    Cause::Itself | Cause::Journal { .. } | Cause::LineTooLong => {
                        ExitCause::Crashed
                    }
                },
                detail: describe(&ended.cause, ended.exit, &text),
            },
        };
        let records = if self.spec.harness.speaks_version_1() {
            self.version_1.read(entry.number, record)
        } else {
            vec![record]
        };
        for record in records {
            let events = self.conversation.observe(&self.spec, record);
            self.events.extend(events);
            self.refusal = self.conversation.take_refusal().or(self.refusal.take());
            self.summary = self.conversation.take_summary().or(self.summary.take());
            self.images_left_out += self.conversation.take_images_left_out();
        }

        let is_of_an_earlier_agent = self.is_new && self.is_replaying();
        if !is_of_an_earlier_agent {
            let reported = self.summary.as_ref().map(|summary| summary.reason);
            self.owes_summary = self.owes_summary.or(reported);
        }

        if self.owes_summary.is_none() || self.summary.is_some() {
            self.summary_by = None;
        }

        if self.is_leaving_turn {
            return;
        }

        if !self.conversation.is_stopping() {
            self.stop_by = None;
        } else if self.stop_by.is_none() && !self.is_leaving {
            self.stop_by = Some(Instant::now() + STOP_DEADLINE);
        }
    }

    fn batch(&mut self) -> Result<Batch, AgentError> {
        let bookmark = RawJson::of(&Bookmark {
            entry: self.seen,
            conversation: self.conversation.clone(),
            version_1: self.version_1.clone(),
        })?;
        if !self.has_open_prompt() {
            self.unsettled = None;
        }

        let usage = self.conversation.usage().map(<[_]>::to_vec);
        let has_new_usage = usage != self.reported_usage;
        if has_new_usage {
            self.reported_usage.clone_from(&usage);
        }

        let ended = self.conversation.ended();
        let mut summary = self.summary.take();
        if let Some(reason) = self.owes_summary
            && ended.is_some()
        {
            let text = Err(NoSummary::AgentEnded);
            summary = summary.or(Some(Summary { reason, text }));
        }

        if let Some(summary) = &mut summary {
            self.owes_summary = None;
            if summary.text.is_err() && self.conversation.is_full() {
                summary.text = Err(NoSummary::ContextFull);
            }
        }

        Ok(Batch {
            events: std::mem::take(&mut self.events),
            bookmark,
            usage: usage.filter(|_| has_new_usage),
            refusal: self.refusal.take(),
            summary,
            images_left_out: std::mem::take(&mut self.images_left_out),
            unreported_tokens: ended.and(self.conversation.unreported_tokens()),
            ended,
        })
    }
}

async fn write_to_keeper(mut keeper: Sender, mut messages: mpsc::UnboundedReceiver<ToKeeper>) {
    while let Some(message) = messages.recv().await {
        let is_written = match message {
            ToKeeper::Line { number, line } => {
                keeper.send(number, line.as_str().as_bytes()).await.is_ok()
            }
            ToKeeper::Saved(entry) => keeper.saved(entry).await.is_ok(),
            ToKeeper::Deadline(deadline) => keeper.set_deadline(deadline).await.is_ok(),
            ToKeeper::Stop => keeper.stop(GRACE).await.is_ok(),
        };
        if !is_written {
            return;
        }
    }
}

async fn sleep_until(moment: Option<Instant>) {
    match moment {
        Some(moment) => tokio::time::sleep_until(moment).await,
        None => std::future::pending().await,
    }
}

fn describe(cause: &Cause, exit: Option<Exit>, error_output: &str) -> String {
    let what = match cause {
        Cause::Stop => "Stopped by Runtime".to_owned(),
        Cause::Deadline => "Stopped because this machine lost contact".to_owned(),
        Cause::Journal { error } => format!("Stopped because its output was not saved: {error}"),
        Cause::LineTooLong => "Stopped because it sent a message that is too long".to_owned(),
        Cause::KeeperStopped => "Stopped with its keeper".to_owned(),
        Cause::KeeperLost => "Lost when its keeper was killed or the machine went down".to_owned(),
        Cause::Itself => match exit {
            Some(Exit::Code(code)) => format!("Exited with code {code}"),
            Some(Exit::Signal(signal)) => format!("Ended by signal {signal}"),
            None => "Exited".to_owned(),
        },
    };
    let last_words = error_output.lines().rfind(|line| !line.trim().is_empty());
    match last_words {
        Some(line) if *cause == Cause::Itself => format!("{what}: {}", without_secrets(line)),
        _ => what,
    }
}

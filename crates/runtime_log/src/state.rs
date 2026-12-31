use std::collections::BTreeSet;

use runtime_protocol::{
    git::Repository,
    id::{
        GroupId, HarnessId, Mark, McpServerId, ModelId, Position, PromptId, RouteId, SessionId,
        Tag, Timestamp,
    },
    log::{
        AcpMessage, AcpSide, AgentChoice, ChatFolder, ChatPaused, Entry, Event, ExitCause,
        InputsGiven, PromptAccepted, PromptWithdrawn, Status, TurnOutcome,
    },
    settings::{LimitChoices, PlaceChoice},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    acp::{AcpFact, ToolCallStatus, fact, title_from_prompt},
    error::{Error, Result},
};

/// Goes up whenever the same entries would give a different [`ChatState`], or
/// it is stored differently. Stored copies of another version are worked out
/// again when the log is opened.
pub const STATE_VERSION: i64 = 9;

/// Everything the log says about a chat as of its newest entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatState {
    pub group: Option<GroupId>,
    /// A chosen folder is a path on the machine the chat moved to last.
    pub folder: ChatFolder,
    /// Where the chat's folder is on the machine it was on last, as an absolute path.
    /// `None` until an agent first starts or the chat moves.
    pub path: Option<String>,
    pub tags: BTreeSet<Tag>,
    /// Put away by a person, until a new prompt or a question of the agent.
    pub archived: bool,
    /// `None` is the group's default route, or the harness's own login if No Group
    /// has no routes.
    pub route: Option<RouteId>,
    /// The chat's own limits. What it leaves out follows the policy.
    pub limits: LimitChoices,
    /// The machine and sandbox a person chose. What it leaves out Runtime and the
    /// group decide.
    pub place: PlaceChoice,
    /// A person chose it when the chat started.
    pub repository: Option<Repository>,
    /// Whether the repository is in the chat's folder already.
    pub is_cloned: bool,
    /// The records an app named last, to read whenever an agent starts.
    pub inputs: Option<InputsGiven>,
    /// The MCP tools a person allowed for the rest of this chat.
    pub allowed_tools: BTreeSet<(McpServerId, String)>,
    /// The agent the chat was created to use. `None` lets Runtime choose.
    pub chosen_agent: Option<AgentChoice>,
    pub newest: Mark,
    pub last_active: Timestamp,
    /// When a prompt last joined or a turn last ended, by which chats are listed.
    pub last_turn: Timestamp,
    /// Prompts the agent does not have yet, oldest first.
    pub queue: Vec<QueuedPrompt>,
    /// The agent that was started last. It may be gone.
    pub agent: Option<StartedAgent>,
    /// The session to resume. It outlives the agent process.
    pub session: Option<CurrentSession>,
    /// The turn the agent is working on.
    pub turn: Option<Turn>,
    /// What was cut off when an agent went away during a turn.
    pub interrupted: Option<Interrupted>,
    /// What the agent or Runtime asked a person and still waits to hear, oldest
    /// first. Without an agent only Runtime asks, for a command of an app.
    pub open_requests: Vec<OpenRequest>,
    /// Why the chat's waiting prompts cannot run. It stays until an agent
    /// starts or accepts a prompt, or until the last waiting prompt is gone.
    pub paused: Option<ChatPaused>,
    /// The first entry this version of Runtime cannot read. A machine must not
    /// take over a chat that has one.
    pub first_unreadable: Option<Position>,
    agent_title: Option<String>,
    first_prompt_title: Option<String>,
    process: Process,
    failed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub prompt: PromptId,
    /// The entry that holds its content.
    pub position: Position,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartedAgent {
    pub harness: HarnessId,
    pub model: Option<ModelId>,
    pub folder: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentSession {
    pub session: SessionId,
    pub harness: HarnessId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    /// The entry that says the agent started it by itself. `None` if a prompt did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<Mark>,
    /// The prompts the agent accepted. Empty until one joins a turn of its own.
    pub prompts: Vec<PromptId>,
    /// Tool calls without a result, oldest first.
    pub unfinished_tool_calls: Vec<OpenToolCall>,
    finished_tool_calls: BTreeSet<String>,
}

/// It stays until each prompt is accepted again or withdrawn, or until a turn_ended entry
/// is written while no turn is running, which gives the rest up. A turn without a prompt
/// leaves nothing, because nobody waits for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Interrupted {
    /// Accepted prompts whose turn has no end.
    pub prompts: Vec<PromptId>,
    /// Tool calls that may have run without the log knowing, oldest first.
    pub unfinished_tool_calls: Vec<OpenToolCall>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenToolCall {
    /// The ID the agent gave it.
    pub tool_call: String,
    /// The entry that first mentioned it.
    pub position: Position,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenRequest {
    /// The ID the asking side gave it. The answer carries the same one.
    pub request: Value,
    /// The entry that holds the request.
    pub position: Position,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Process {
    Gone,
    Starting,
    Ready,
}

impl ChatState {
    /// The state after a log's first entry.
    pub(crate) fn begin(first: &Entry) -> Result<Self> {
        let Ok(Some(Event::ChatCreated(created))) = first.read() else {
            return Err(Error::Damaged(
                "the first entry does not create the chat".to_owned(),
            ));
        };
        Ok(Self {
            group: created.group,
            folder: created.folder,
            path: None,
            tags: created.tags,
            archived: false,
            route: created.route,
            limits: created.limits,
            place: PlaceChoice::default(),
            repository: None,
            is_cloned: false,
            inputs: None,
            allowed_tools: BTreeSet::new(),
            chosen_agent: created.agent,
            newest: first.mark(),
            last_active: first.at,
            last_turn: first.at,
            queue: Vec::new(),
            agent: None,
            session: None,
            turn: None,
            interrupted: None,
            open_requests: Vec::new(),
            paused: None,
            first_unreadable: None,
            agent_title: None,
            first_prompt_title: None,
            process: Process::Gone,
            failed: false,
        })
    }

    pub fn status(&self) -> Status {
        if !self.open_requests.is_empty() {
            Status::Waiting
        } else if self.turn.is_some() {
            Status::Working
        } else if self.is_starting() {
            Status::Starting
        } else if self.paused.is_some() {
            Status::Paused
        } else if self.failed {
            Status::Failed
        } else {
            Status::Idle
        }
    }

    /// The agent's own title, or the start of the first prompt until it gives one.
    pub fn title(&self) -> Option<&str> {
        self.agent_title
            .as_deref()
            .or(self.first_prompt_title.as_deref())
    }

    /// Whether the log says an agent process exists: one was started, and no
    /// exit was recorded.
    pub fn has_agent(&self) -> bool {
        self.process != Process::Gone
    }

    /// Whether an agent was started and its session is not ready yet, also while the
    /// status is [`Status::Waiting`].
    pub fn is_starting(&self) -> bool {
        self.process == Process::Starting
    }

    pub(crate) fn has_queued(&self, prompt: PromptId) -> bool {
        self.queue.iter().any(|queued| queued.prompt == prompt)
    }

    /// Whether `event` can come next. A prompt that was used before is not
    /// noticed here, because the state does not hold every old prompt.
    pub(crate) fn check(&self, event: &Event) -> Result<()> {
        match event {
            Event::ChatCreated(_) => Err(Error::AlreadyCreated),
            Event::PromptWithdrawn(PromptWithdrawn { prompt, .. })
            | Event::PromptAccepted(PromptAccepted { prompt, .. })
                if !self.has_queued(*prompt) && !self.was_interrupted(*prompt) =>
            {
                Err(Error::PromptNotQueued(*prompt))
            }
            Event::SessionReady(_) if !self.has_agent() => Err(Error::NoAgentStarted),
            _ => Ok(()),
        }
    }

    pub(crate) fn was_interrupted(&self, prompt: PromptId) -> bool {
        self.interrupted
            .as_ref()
            .is_some_and(|interrupted| interrupted.prompts.contains(&prompt))
    }

    pub(crate) fn apply(&mut self, entry: &Entry) {
        self.newest = entry.mark();
        self.last_active = entry.at;
        let Ok(Some(event)) = entry.read() else {
            self.first_unreadable.get_or_insert(entry.position);
            return;
        };
        match event {
            Event::ChatCreated(_)
            | Event::ChatLeaving(_)
            | Event::SummaryWritten(_)
            | Event::ChatNotShortened(_)
            | Event::ImagesLeftOut(_)
            | Event::GitOutOfReach(_)
            | Event::NotEnforced(_)
            | Event::AppNoted(_)
            | Event::StopRequested(_) => {}
            Event::TagsChanged(changed) => self.tags = changed.tags,
            Event::ArchiveChanged(changed) => self.archived = changed.archived,
            Event::LimitsChanged(changed) => self.limits = changed.limits,
            Event::RouteChanged(changed) => {
                self.route = changed.route;
                self.chosen_agent = changed.agent;
            }
            Event::PlaceChanged(changed) => self.place = changed.place,
            Event::RepositoryChosen(chosen) => {
                self.repository = Some(chosen.repository);
                self.paused = None;
            }
            Event::RepositoryCloned(_) => self.is_cloned = true,
            Event::InputsGiven(given) => self.inputs = Some(given),
            Event::ToolAllowed(allowed) => {
                self.allowed_tools.insert((allowed.server, allowed.tool));
            }
            Event::PromptQueued(queued) => {
                self.archived = false;
                self.last_turn = entry.at;
                if self.first_prompt_title.is_none() {
                    self.first_prompt_title = title_from_prompt(&queued.content);
                }

                self.queue.push(QueuedPrompt {
                    prompt: queued.prompt,
                    position: entry.position,
                });
            }
            Event::PromptWithdrawn(withdrawn) => self.stop_waiting(withdrawn.prompt),
            Event::PromptAccepted(accepted) => self.begin_or_join_turn(accepted.prompt),
            Event::TurnStarted(_) => {
                if self.has_agent() && self.turn.is_none() {
                    self.failed = false;
                    self.turn = Some(Turn {
                        started: Some(entry.mark()),
                        ..Turn::default()
                    });
                }
            }
            Event::ChatPaused(paused) => self.paused = Some(paused),
            Event::ChatMoved(moved) => {
                self.lose_agent();
                self.failed = false;
                self.path = Some(moved.folder.clone());
                if let ChatFolder::Chosen(folder) = &mut self.folder {
                    *folder = moved.folder;
                }
            }
            Event::AgentStarting(starting) => {
                self.lose_agent();
                self.paused = None;
                self.path = Some(starting.folder.clone());
                self.agent = Some(StartedAgent {
                    harness: starting.harness,
                    model: starting.model,
                    folder: starting.folder,
                });
                self.process = Process::Starting;
                self.failed = false;
            }
            Event::SessionReady(ready) => {
                self.process = Process::Ready;
                self.session = self.agent.as_ref().map(|agent| CurrentSession {
                    session: ready.session,
                    harness: agent.harness.clone(),
                });
            }
            Event::AcpMessage(message) => self.apply_acp(entry.position, &message),
            Event::TurnEnded(ended) => {
                self.last_turn = entry.at;
                if self.turn.take().is_none() {
                    self.interrupted = None;
                }

                self.unpause_without_work();
                self.failed = matches!(
                    ended.outcome,
                    TurnOutcome::Failed { .. } | TurnOutcome::OutOfUsage { .. }
                );
            }
            Event::AgentExited(exited) => {
                let was_busy = self.process == Process::Starting || self.turn.is_some();
                let needs_attention = match exited.cause {
                    ExitCause::Stopped | ExitCause::Interrupted | ExitCause::SessionLost => false,
                    ExitCause::Crashed
                    | ExitCause::ModelNotOffered
                    | ExitCause::SignedOut
                    | ExitCause::NotInstalled => true,
                };
                self.failed |= was_busy && needs_attention;
                if exited.cause == ExitCause::SessionLost {
                    self.session = None;
                }

                self.lose_agent();
            }
        }
    }

    fn stop_waiting(&mut self, prompt: PromptId) {
        self.queue.retain(|queued| queued.prompt != prompt);
        if let Some(interrupted) = &mut self.interrupted {
            interrupted.prompts.retain(|other| *other != prompt);
            if interrupted.prompts.is_empty() {
                self.interrupted = None;
            }
        }

        self.unpause_without_work();
    }

    fn unpause_without_work(&mut self) {
        if self.queue.is_empty() && self.interrupted.is_none() {
            self.paused = None;
        }
    }

    fn begin_or_join_turn(&mut self, prompt: PromptId) {
        self.stop_waiting(prompt);
        self.paused = None;
        self.failed = false;
        self.turn
            .get_or_insert_with(Turn::default)
            .prompts
            .push(prompt);
    }

    fn lose_agent(&mut self) {
        self.process = Process::Gone;
        self.open_requests.clear();
        let turn = self.turn.take();
        if let Some(turn) = turn.filter(|turn| !turn.prompts.is_empty()) {
            let interrupted = self.interrupted.get_or_insert_with(Interrupted::default);
            interrupted.prompts.extend(turn.prompts);
            interrupted
                .unfinished_tool_calls
                .extend(turn.unfinished_tool_calls);
        }
    }

    fn apply_acp(&mut self, position: Position, message: &AcpMessage) {
        match fact(message.from, &message.message) {
            Some(AcpFact::Asked { request }) => {
                if self.has_agent() || message.from == AcpSide::Runtime {
                    self.archived = false;
                    self.open_requests.push(OpenRequest { request, position });
                }
            }
            Some(AcpFact::StoppedAsking { request } | AcpFact::ClientAnswered { request }) => {
                self.open_requests.retain(|open| open.request != request)
            }
            Some(AcpFact::Titled { title }) => self.agent_title = title,
            Some(AcpFact::ToolCall { tool_call, status }) => {
                if let Some(turn) = &mut self.turn {
                    turn.apply_tool_call(position, tool_call, status);
                }
            }
            None => {}
        }
    }
}

impl Turn {
    fn apply_tool_call(&mut self, position: Position, tool_call: String, status: ToolCallStatus) {
        let was_finished = self.finished_tool_calls.contains(&tool_call);
        let is_finished = match status {
            ToolCallStatus::Finished => true,
            ToolCallStatus::Unfinished => false,
            ToolCallStatus::NotSaid => was_finished,
        };
        if is_finished {
            self.unfinished_tool_calls
                .retain(|open| open.tool_call != tool_call);
            self.finished_tool_calls.insert(tool_call);
            return;
        }

        self.finished_tool_calls.remove(&tool_call);
        let is_known = self
            .unfinished_tool_calls
            .iter()
            .any(|open| open.tool_call == tool_call);
        if !is_known {
            self.unfinished_tool_calls.push(OpenToolCall {
                tool_call,
                position,
            });
        }
    }
}

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, future, io, mem,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use runtime_access::ChatPolicy;
use runtime_harness::{
    agent::{Agent, AgentError, Batch, Deadline, Moment, StartError},
    harness::Harness,
    login::forget_account,
    session_files::{SessionFile, SessionFiles},
    spec::{Spec, Start},
    stored_sessions::remove_folder,
    summary::{NoSummary, Summary, changed_options, introduced, summary},
};
use runtime_log::{ChatState, CurrentSession, Interrupted, Log, SessionCopy};
use runtime_protocol::{
    app::OpenedBy,
    command::{ChatProgress, CommandError, ErrorReason, FollowFrom, ProgressAmount, RunningTurn},
    id::{
        ChatId, HarnessId, MachineId, Mark, Position, PromptId, RouteId, SessionId, Tag, Term,
        Timestamp,
    },
    log::{
        AcpMessage, AcpSide, AgentChoice, AgentExited, AgentStarting, ArchiveChanged, ChatFolder,
        ChatLeaving, ChatMoved, ChatNotShortened, ChatPaused, Entry, Event, ExitCause,
        GitOutOfReach, ImagesLeftOut, LimitsChanged, MoveReason, NotEnforced, PlaceChanged,
        PromptQueued, PromptWithdrawn, RepositoryChosen, RepositoryCloned, RouteChanged,
        SessionOrigin, Status, StopRequested, SummaryWritten, TagsChanged, TurnEnded, TurnOutcome,
        WithdrawnBy,
    },
    raw::RawJson,
    settings::{LimitChoices, PlaceChoice, RouteChoice, SummaryBy},
    usage::{UsageReading, UsageRefusal},
};
use runtime_router::Placement;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::{Instant, interval, sleep_until, timeout},
};

use crate::{
    approvals::{
        Allowed, Approvals, Asked, Decision, FromAgent, Question, allowed_for_chat, answer_message,
        covered_answer, is_from_runtime, withdrawal,
    },
    blocking::blocking,
    changes::Changes,
    chat_tools::{ChatTools, ToolsPort},
    chats::login_spec,
    clock::now,
    cloning::{Cloning, STOPPED, Stage, Wanted as WantedClone},
    copying::{Copied, keep_copies, send_session, send_sessions},
    copying_folders::{FolderCopying, may_be_filled},
    desktop::{DesktopAccess, RunningDesktop, Viewer},
    files::{find_on_path, write_private},
    folders::{make_private, make_private_again},
    harness_settings::cannot_start,
    held::change_on_arrival,
    logins::{IfNotMoved, KeptLogin, place_login, prepare_placeholders},
    meter::{LOOKED_AT_EVERY, Meter},
    moves::{
        is_agent_elsewhere, is_session_here, is_session_sandboxed, reason_of_move, unread_move,
    },
    network::{AppInputs, ChatChange, ChatChanged, Network, no_machines_yet},
    news::News,
    notices::{Told, goes_on_by_itself},
    notifications::{Notice, Notifications},
    refusal::{left_network, refusal, refused},
    rights::{Right, Stops},
    routing::{Next, RefusedModel, Wanted, is_started_as},
    setup::{Given, Setup},
};

/// The largest content of a message, and of all images that go along to another agent. A
/// message that is passed on has to reach a machine on a slow connection in time.
pub const LARGEST_PROMPT: usize = 16 * 1024 * 1024;
/// Providers take larger pictures only in requests with no more than this many.
const MOST_IMAGES: usize = 20;
/// In characters, once a transcript of what was said since follows it.
const LONGEST_EARLIER_SUMMARY: usize = 20_000;
const LARGEST_PAGE: usize = 500;
/// An agent holds a lot of memory. Its session is resumed when it is needed.
const IDLE_AGENT_STAYS: Duration = Duration::from_secs(30 * 60);
/// How long a provider is left alone that turned a request away and named a time
/// that is over.
const TURNED_AWAY_FOR_MS: u64 = 60 * 1000;
const MOVE_AGAIN_AFTER: Duration = Duration::from_secs(30);
const LAST_ENTRIES_WITHIN: Duration = Duration::from_secs(60);
const LOOK_FOR_COPIES_EVERY: Duration = Duration::from_millis(100);
const SECOND_COPY_WITHIN: Duration = Duration::from_secs(1);
/// How long waiting work says nothing while its policy is unknown, as when the control
/// plane is just adding the chat.
const POLICY_KNOWN_WITHIN: Duration = Duration::from_secs(10);
/// How long a message may wait before the chat says what for.
const SAYS_WHY_AFTER: Duration = Duration::from_secs(5);
/// The pauses before work is tried again whose agent could not be reached or started.
const TRIES_AGAIN_AFTER: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
const ANSWER_COMMANDS_WITHIN: Duration = Duration::from_secs(10 * 60);
const NO_BAO: &str = "This chat's group has an OpenBao tool, but the program bao is not installed on this machine. Install OpenBao in a folder of Mycelium Runtime's PATH, then start Mycelium Runtime again.";
const FOLDER_SETTINGS_LEFT_OUT: &str = "OpenCode no longer uses the settings in this chat's folder, such as its agents, commands and MCP servers. To use them, turn on \"Use harness settings in the folder\" in the settings of OpenCode.";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Change {
    SetTags(BTreeSet<Tag>),
    SetArchived(bool),
    SetLimits(LimitChoices),
    /// Only for a machine without a network. In one, the control plane is asked.
    SetPlace(PlaceChoice),
    SetRoute {
        route: Option<RouteId>,
        agent: Option<AgentChoice>,
    },
    SendPrompt(PromptQueued),
    WithdrawPrompt(PromptId),
    StopTurn(PromptId),
    CloneAgain,
    StopOwnTurn(Mark),
    SetOption {
        option: String,
        value: RawJson,
    },
    AnswerAgent {
        request: Mark,
        result: RawJson,
    },
    /// Gives the chat up to another machine.
    Move {
        /// `None` lets the router choose.
        to: Option<MachineId>,
    },
    /// Has a person asked what the sandbox of an app's command wants to know, from now on.
    HearCommands,
    /// Stops an agent of this machine and saves the last of what it wrote.
    EndAgent,
    /// Begins `term`, which the ledger gave to this machine.
    Arrive {
        term: Term,
        after: Mark,
        moved: ChatMoved,
    },
    Delete,
    /// Deletes what this machine has of a chat that the network deleted.
    Forget,
}

impl Change {
    pub fn is_deletion(&self) -> bool {
        matches!(self, Self::Delete | Self::Forget)
    }

    fn is_from_person(&self) -> bool {
        self.needs_right() || self.is_deletion()
    }

    /// Whether only the machine that runs the chat may make this change.
    pub fn needs_right(&self) -> bool {
        !matches!(
            self,
            Self::Delete | Self::Forget | Self::HearCommands | Self::EndAgent | Self::Arrive { .. }
        )
    }
}

pub enum Request {
    /// What Git needs a person for, with or without an agent.
    OfGit(FromAgent),
    Desktop {
        by: OpenedBy,
        reply: oneshot::Sender<Result<Viewer, CommandError>>,
    },
    Change {
        change: Change,
        /// The machine that passed it on, which may not get it back.
        from: Option<MachineId>,
        answer: Answer,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Asker {
    Agent,
    /// A command that an app runs in the chat, with or without an agent.
    Command,
}

/// A question that is in the log and waits for a person.
struct Asking {
    asker: Asker,
    message: AcpMessage,
    position: Position,
    question: Question,
    answer: oneshot::Sender<bool>,
}

type Recording = JoinHandle<Result<(), CommandError>>;
pub type Answer = oneshot::Sender<Result<(), CommandError>>;

/// A message for the agent that its keeper has not confirmed yet.
enum Unconfirmed {
    Answer {
        request: Position,
    },
    Option {
        option: String,
        value: Value,
    },
    /// The chat has not left yet.
    Move,
}

/// A chat that goes to another machine. Its folder goes first, and the chat takes
/// commands meanwhile.
struct Moving {
    to: MachineId,
    reason: MoveReason,
    /// Whether it goes there only because a person chose that place for it.
    follows_place: bool,
    meter: Meter,
    copying: JoinSet<Result<(), CommandError>>,
    /// The commands that asked for the move.
    asked_by: Vec<Answer>,
}

impl Moving {
    fn progress(&self, network: &Network) -> ChatProgress {
        let text = format!("Moving to {}", network.name_of(&self.to));
        progress(text, self.meter.amount())
    }

    /// Returns whether anybody had asked for the move.
    fn answer(self, result: &Result<(), CommandError>) -> bool {
        let told = self.asked_by.into_iter().map(|it| it.send(result.clone()));
        told.count() > 0
    }
}

/// Returns now and then while the folder is copied, and with what came of it at the end.
/// Never returns without a move.
async fn next_of_move(moving: &mut Option<Moving>) -> Option<Result<(), CommandError>> {
    let Some(moving) = moving else {
        return future::pending().await;
    };
    let copied = timeout(LOOKED_AT_EVERY, moving.copying.join_next()).await;
    let copied = copied.ok().flatten()?;
    Some(copied.unwrap_or_else(|error| Err(refusal(ErrorReason::Internal, error.to_string()))))
}

/// Runs one chat until it is deleted. Dropping it leaves its agent running.
pub async fn run(
    id: ChatId,
    log: Arc<Log>,
    setup: Arc<Setup>,
    network: Network,
    changes: Changes,
    notifications: Notifications,
    mut requests: mpsc::Receiver<Request>,
) {
    let reading = log.clone();
    let state = match blocking(move || reading.state(id)).await {
        Ok(state) => state,
        Err(error) => {
            if !matches!(error, runtime_log::Error::ChatNotFound(_)) {
                eprintln!("Could not open chat {id}: {error}");
            }

            return;
        }
    };
    let mut rights = network.follow_rights();
    let mut routing = network.routing().follow();
    let mut settings = network.follow_settings();
    let mut chat = Chat {
        desktop: None,
        desktop_socket: Arc::default(),
        id,
        log,
        setup,
        network,
        changes,
        is_held: false,
        held_for: None,
        again_at: None,
        tries: 0,
        waits_for_check: false,
        waiting: None,
        moving: None,
        cloning: None,
        has_just_arrived: false,
        notifications,
        told: Told::new(state.newest),
        state,
        agent: None,
        unconfirmed: Vec::new(),
        may_start: false,
        deadline: Stops::NotKnown,
        is_in_ledger: false,
        was_free: false,
        no_policy_since: None,
        recording: None,
        may_record: true,
        not_recorded: None,
        copying: JoinSet::new(),
        copied: Arc::default(),
        is_agent_elsewhere: false,
        passing_on: None,
        started: None,
        is_route_new: false,
        goes_on_at: None,
        uncounted_tokens: None,
        failed_moves: BTreeMap::new(),
        approvals: None,
        commands: None,
        login_outside: None,
        may_see_login_for_a_turn: false,
        has_outdated_tools: false,
        asking: BTreeMap::new(),
        allowed: Allowed::default(),
        allowed_in: None,
    };
    chat.is_held = chat.state.status() == Status::Failed
        && chat.state.interrupted.is_none()
        && !chat.may_try_another_model().await
        && !chat.has_message_since_failure().await;
    chat.look_whose_agent_it_is().await;
    chat.follow_right();
    chat.connect().await;
    chat.keep_copies();
    let mut idle: Option<(Mark, Instant)> = None;
    loop {
        chat.follow_right();
        if let Some(desktop) = &chat.desktop {
            let current = DesktopAccess::resolve(&chat.network, id, &chat.state);
            if current.as_ref().ok() != Some(&desktop.access) {
                chat.desktop = None;
            } else {
                desktop.worker.set_enabled(chat.network.desktop_enabled());
            }
        }

        chat.show_place().await;
        chat.advance().await;
        chat.look_at_wait();
        chat.tell_news();
        chat.tell_agent().await;
        chat.keep_asking().await;
        chat.notify().await;
        if chat.agent.is_some() || may_be_filled(&chat.state) {
            chat.keep_copies();
        }

        idle = chat.is_idle().then(|| match idle {
            Some((newest, since)) if newest == chat.state.newest => (newest, since),
            _ => (chat.state.newest, Instant::now()),
        });
        let try_again_at = chat.try_again_at();
        tokio::select! {
            request = requests.recv() => {
                let (change, from, answer) = match request {
                    Some(Request::Change { change, from, answer }) => (change, from, answer),
                    Some(Request::OfGit(news)) => {
                        chat.hear_question(Asker::Command, news).await;
                        continue;
                    }
                    Some(Request::Desktop { by, reply }) => {
                        let result = chat.open_desktop(by);
                        let _ = reply.send(result);
                        continue;
                    }
                    None => return,
                };

                let is_from_here = from.is_none() && change.is_from_person();
                if is_from_here
                    && let Err(error) = chat.network.may_open_here(id, chat.state.group)
                {
                    let _ = answer.send(Err(error));
                    continue;
                }

                if change.needs_right() && chat.recording.is_some() {
                    let recorded = is_recorded(&mut chat.recording).await;
                    chat.recording = None;
                    chat.take_recorded(recorded);
                }

                if change.needs_right() && chat.is_elsewhere() {
                    if from.is_some() {
                        let _ = answer.send(Err(refusal(
                            ErrorReason::Unavailable,
                            "The chat has just moved to another machine. Try again",
                        )));
                        continue;
                    }

                    let log = chat.log.clone();
                    let (network, before) = (chat.network.clone(), chat.passing_on.take());
                    chat.passing_on = Some(tokio::spawn(async move {
                        if let Some(before) = before {
                            let _ = before.await;
                        }

                        let on_arrival = change_on_arrival(&network, &log, id, &change).await;
                        let passed_on = match on_arrival {
                            Some(result) => result,
                            None => network.pass_on(id, &change).await,
                        };
                        let _ = answer.send(passed_on);
                    }));
                    continue;
                }

                let is_deletion = change.is_deletion();
                let is_arrival = matches!(change, Change::Arrive { .. });
                let Some((result, answer)) = chat.make_for(change, answer).await else {
                    continue;
                };
                if is_arrival && result.is_ok() {
                    for (change, answer) in chat.network.held().take(id) {
                        if let Some((result, answer)) = chat.make_for(change, answer).await {
                            let _ = answer.send(result);
                        }
                    }
                }

                let is_deleted = is_deletion && result.is_ok();
                if is_deleted {
                    requests.close();
                }

                let _ = answer.send(result);
                if is_deleted {
                    chat.network.routing().set_agent(id, None);
                    return;
                }
            }
            batch = next_batch(&mut chat.agent) => chat.take(batch).await,
            copied = next_of_move(&mut chat.moving) => {
                if let Some(copied) = copied {
                    chat.end_move(copied).await;
                }
            }
            cloned = next_of_clone(&mut chat.cloning) => {
                if let Some(cloned) = cloned {
                    chat.end_clone(cloned).await;
                }
            }
            recorded = is_recorded(&mut chat.recording) => {
                chat.recording = None;
                chat.take_recorded(recorded);
            }
            Some(asked) = next_question(&mut chat.approvals) => {
                chat.hear_question(Asker::Agent, asked).await;
            }
            Some(asked) = next_question(&mut chat.commands) => {
                chat.hear_question(Asker::Command, asked).await;
            }
            _ = rights.changed() => chat.may_record = true,
            _ = routing.changed() => {}
            _ = settings.changed() => {}
            () = wait_for(try_again_at) => {}
            () = wait_for(idle.map(|(_, since)| since + IDLE_AGENT_STAYS)) => {
                idle = None;
                if !chat.shorten(true) {
                    chat.stop_idle_agent().await;
                }
            }
        }
    }
}

fn progress(text: String, amount: Option<ProgressAmount>) -> ChatProgress {
    ChatProgress {
        text,
        amount,
        percent: None,
    }
}

/// Returns now and then during a clone, and with what came of it at the end. Never returns
/// without one.
async fn next_of_clone(cloning: &mut Option<Cloning>) -> Option<Result<(), String>> {
    match cloning {
        Some(cloning) => timeout(2 * LOOKED_AT_EVERY, cloning.ended()).await.ok(),
        None => future::pending().await,
    }
}

/// Never returns without a moment.
pub async fn wait_for(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => future::pending().await,
    }
}

async fn next_batch(agent: &mut Option<Agent>) -> Result<Batch, AgentError> {
    match agent {
        Some(agent) => agent.next().await,
        None => future::pending().await,
    }
}

async fn next_question(approvals: &mut Option<Approvals>) -> Option<FromAgent> {
    match approvals {
        Some(approvals) => approvals.next().await,
        None => future::pending().await,
    }
}

/// Returns once the ledger has the chat or refused it. Never returns if nobody
/// asked it to.
async fn is_recorded(recording: &mut Option<Recording>) -> Result<(), CommandError> {
    match recording {
        Some(recording) => recording
            .await
            .unwrap_or_else(|error| Err(refusal(ErrorReason::Internal, error.to_string()))),
        None => future::pending().await,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AgentIs {
    /// A session never goes from a chat with a policy to one without, or back.
    NotStarted { sandboxed: bool },
    /// It may have the session open.
    Running,
}

/// What becomes of a turn whose agent is ended.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    Ends,
    /// Another agent finishes it, here or on another machine, and may have the same session.
    GoesOn {
        may_resume: bool,
    },
}

/// Why the next message of a chat has not started.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitsFor {
    /// It could not be reached or started.
    AgentToWork,
    ControlPlane,
    Ledger,
    Summary,
    Agent,
    Check,
}

struct Waiting {
    waits_for: WaitsFor,
    since: Instant,
    /// For a person to read, once it has taken a while.
    text: Option<String>,
}

struct FailedMove {
    again_at: Instant,
    reason: String,
}

struct Chat {
    desktop: Option<RunningDesktop>,
    /// Held while a desktop has its socket.
    desktop_socket: Arc<tokio::sync::Mutex<()>>,
    id: ChatId,
    log: Arc<Log>,
    setup: Arc<Setup>,
    network: Network,
    changes: Changes,
    notifications: Notifications,
    /// What a person was last told about.
    told: Told,
    state: ChatState,
    agent: Option<Agent>,
    /// Something failed, so nothing starts by itself until a person writes.
    is_held: bool,
    /// What failed then, for a person to read, unless the log says it.
    held_for: Option<String>,
    /// When it is tried again by itself, and how often it was.
    again_at: Option<Instant>,
    tries: usize,
    /// Whether work waits until this machine has looked at an agent or login.
    waits_for_check: bool,
    waiting: Option<Waiting>,
    moving: Option<Moving>,
    cloning: Option<Cloning>,
    /// Whether no turn has started since the chat came from another machine.
    has_just_arrived: bool,
    /// Commands to answer once the log has what they sent.
    unconfirmed: Vec<(Unconfirmed, Answer)>,
    /// Whether an agent may start or get a prompt on this machine now.
    may_start: bool,
    /// What the agent was told last.
    deadline: Stops,
    /// Whether the ledger was seen to have the chat.
    is_in_ledger: bool,
    /// Whether this machine was in no network while it had the chat, so that nobody else can
    /// have it before the ledger does.
    was_free: bool,
    /// Since when work waits only because the control plane has not said which policy
    /// applies.
    no_policy_since: Option<Instant>,
    recording: Option<Recording>,
    /// Whether something changed since the ledger last refused the chat.
    may_record: bool,
    not_recorded: Option<CommandError>,
    /// Sends the chat to the machines that keep a copy, as long as this lives.
    copying: JoinSet<()>,
    copied: Arc<Copied>,
    /// Whether the agent that the log says is running runs on another machine.
    is_agent_elsewhere: bool,
    /// The last command that was passed on. The next one waits for its answer.
    passing_on: Option<JoinHandle<()>>,
    /// How the newest agent was started, once it was looked up.
    started: Option<AgentStarting>,
    /// Whether a person chose the route after that. Known once `started` is.
    is_route_new: bool,
    /// Where the turn goes on, because its account is nearly full. It may be here.
    goes_on_at: Option<Placement>,
    /// What agents used for turns that went on after them, to be counted at the next end of
    /// a turn.
    uncounted_tokens: Option<u64>,
    /// The moves that the router wanted and that failed. Until each is tried
    /// again, the router chooses among the other machines.
    failed_moves: BTreeMap<MachineId, FailedMove>,
    /// Set while an agent runs that may have questions for a person.
    approvals: Option<Approvals>,
    /// Set once an app ran a command in the chat under a policy.
    commands: Option<Approvals>,
    /// Set while an agent runs whose login is outside its sandbox.
    login_outside: Option<KeptLogin>,
    /// Whether the agent had to start with a login that it can see and has had no turn yet.
    /// Replacing it before that could go on for ever.
    may_see_login_for_a_turn: bool,
    /// Whether the tools changed since the newest agent started.
    has_outdated_tools: bool,
    asking: BTreeMap<String, Asking>,
    /// What a person allowed for the whole chat.
    allowed: Allowed,
    /// The term that this was read in.
    allowed_in: Option<Term>,
}

impl Chat {
    /// Holds the agent to what this machine may do with the chat. A chat that
    /// was made before the machine joined its network is recorded in the ledger,
    /// and only once its agent stops when the machine is cut off.
    fn follow_right(&mut self) {
        let right = self.network.right(self.id);
        self.may_start = self.may_write(right)
            && !matches!(
                right,
                Right::Owned {
                    may_start: false,
                    ..
                }
            );
        let is_out_of_reach = self.is_agent_out_of_reach();
        self.network.out_of_reach().set(self.id, is_out_of_reach);
        match right {
            Right::Free => {
                self.was_free = true;
                self.tell_deadline(Stops::Never);
            }
            Right::Left => {
                self.is_in_ledger = false;
                self.recording = None;
                self.copying = JoinSet::new();
            }
            Right::Owned { stops, .. } => {
                self.was_free = false;
                self.is_in_ledger = true;
                self.tell_deadline(stops);
            }
            Right::NotOwned { .. } if self.is_in_ledger => {
                let now = Moment::now();
                self.tell_deadline(Stops::At(Deadline {
                    pause_at: now,
                    stop_at: now,
                }));
            }
            Right::NotOwned { contact: None } => {}
            Right::NotOwned {
                contact: Some(contact),
            } => {
                self.tell_deadline(Stops::At(contact));
                if self.recording.is_none() && self.may_record && !is_out_of_reach {
                    self.may_record = false;
                    let (network, id) = (self.network.clone(), self.id);
                    let (group, log) = (self.state.group, self.log.clone());
                    let (folder, place) = (self.state.folder.clone(), self.state.place.clone());
                    self.recording = Some(tokio::spawn(async move {
                        let recorded = network.record(id, group, &folder, place);
                        if recorded.await? == ChatChanged::Done {
                            take_back(&network, log, id).await?;
                        }

                        network.set_handing_over(id, false);

                        Ok(())
                    }));
                }
            }
        }
    }

    /// Shows in the chat what the control plane has recorded about where it runs.
    async fn show_place(&mut self) {
        let right = self.network.right(self.id);
        if !matches!(right, Right::Owned { .. }) || !self.may_write(right) {
            return;
        }

        if let Ok(place) = self.network.chosen_place(self.id, &self.state)
            && let Err(error) = self.write_place(place).await
        {
            eprintln!("The place of chat {} is not in its log: {error}", self.id);
        }
    }

    async fn write_place(&mut self, place: PlaceChoice) -> runtime_log::Result<()> {
        if place == self.state.place {
            return Ok(());
        }

        self.append(vec![PlaceChanged { place }.into()], None).await
    }

    /// Starts copying a chat that is in use. Others are copied when opened.
    fn keep_copies(&mut self) {
        let right = self.network.right(self.id);
        if let Right::Owned { term, .. } = right
            && self.may_write(right)
            && self.copying.is_empty()
        {
            self.copying.spawn(keep_copies(
                self.network.clone(),
                self.log.clone(),
                self.id,
                self.state.group,
                term,
                self.copied.clone(),
            ));
            self.copying.spawn(self.folder_copying(term).run());
        }
    }

    /// Waits a moment for another machine to have everything up to now, if one
    /// is online that keeps a copy.
    async fn wait_for_a_copy(&self) {
        let targets = self.network.copy_targets(self.state.group);
        if !targets.iter().any(|target| self.network.is_online(target)) {
            return;
        }

        let newest = self.state.newest;
        let mut copied = self.copied.subscribe();
        let is_copied = copied.wait_for(|copied| copied.values().any(|held| held.covers(newest)));
        let _ = timeout(SECOND_COPY_WITHIN, is_copied).await;
    }

    fn take_recorded(&mut self, recorded: Result<(), CommandError>) {
        self.is_in_ledger = recorded.is_ok();
        let error = recorded.err();
        if let Some(error) = &error
            && self.not_recorded.as_ref() != Some(error)
        {
            eprintln!("Chat {} is not in the ledger: {}", self.id, error.message);
        }

        if self.is_in_ledger {
            self.keep_copies();
        }

        self.not_recorded = error;
    }

    fn tell_deadline(&mut self, stops: Stops) {
        let deadline = match stops {
            Stops::Never => None,
            Stops::At(deadline) => Some(deadline),
            Stops::NotKnown => return,
        };
        if let Some(agent) = &self.agent
            && stops != self.deadline
        {
            agent.set_deadline(deadline);
            self.deadline = stops;
        }
    }

    /// Whether an agent of this machine may be running unnoticed.
    fn is_agent_out_of_reach(&self) -> bool {
        self.agent.is_none() && self.has_agent_here()
    }

    /// Whether the log says that an agent of this machine is running.
    fn has_agent_here(&self) -> bool {
        self.state.has_agent()
            && !self.is_agent_elsewhere
            && self.setup.agent_folder(self.id).exists()
    }

    async fn look_whose_agent_it_is(&mut self) {
        self.is_agent_elsewhere = false;
        if !self.is_agent_out_of_reach() {
            return;
        }

        match self.entries(FollowFrom::Start).await {
            Ok(entries) => {
                let machine = self.network.machine();
                self.is_agent_elsewhere = is_agent_elsewhere(&entries, machine.as_ref());
            }
            Err(error) => eprintln!("Chat {} could not be read: {error}", self.id),
        }
    }

    /// Whether the ledger names another machine, or an owner after this one.
    fn is_elsewhere(&self) -> bool {
        let right = self.network.right(self.id);
        self.is_in_ledger && right != Right::Left && !self.may_write(right)
    }

    /// Whether what happens now belongs in this machine's log of the chat.
    fn may_write(&self, right: Right) -> bool {
        match right {
            Right::Free => true,
            Right::Owned { term, .. } => term == self.state.newest.term,
            Right::Left | Right::NotOwned { .. } => false,
        }
    }

    /// Returns what came of the change and whom to tell. `None` if they are told later.
    async fn make_for(
        &mut self,
        change: Change,
        answer: Answer,
    ) -> Option<(Result<(), CommandError>, Answer)> {
        match self.make(change).await {
            Ok(Some(Unconfirmed::Move)) => {
                if let Some(moving) = &mut self.moving {
                    moving.asked_by.push(answer);
                }

                None
            }
            Ok(Some(unconfirmed)) => {
                self.unconfirmed.push((unconfirmed, answer));
                None
            }
            Ok(None) => Some((Ok(()), answer)),
            Err(error) => Some((Err(error), answer)),
        }
    }

    /// Returns what has to reach the log before the change counts as made, if
    /// it is not there yet.
    async fn make(&mut self, change: Change) -> Result<Option<Unconfirmed>, CommandError> {
        let right = self.network.right(self.id);
        if change.needs_right() && right == Right::Left {
            return Err(left_network());
        }

        if change.needs_right() && !self.may_write(right) {
            return Err(match &self.not_recorded {
                Some(error) => error.clone(),
                None => refusal(
                    ErrorReason::Unavailable,
                    "This chat is still being added to the network. Try again in a moment",
                ),
            });
        }

        match change {
            Change::SetTags(tags) => {
                if tags != self.state.tags {
                    self.append(vec![TagsChanged { tags }.into()], None)
                        .await
                        .map_err(refused)?;
                }
            }
            Change::SetArchived(archived) => {
                if archived != self.state.archived {
                    self.append(vec![ArchiveChanged { archived }.into()], None)
                        .await
                        .map_err(refused)?;
                }
            }
            Change::SetLimits(limits) => {
                let (group, folder) = (self.state.group, &self.state.folder);
                let policy = self.network.chosen_policy(self.id, &self.state)?;
                self.network.may_choose(group, folder, policy, &limits)?;
                if limits != self.state.limits {
                    self.append(vec![LimitsChanged { limits }.into()], None)
                        .await
                        .map_err(refused)?;
                }
            }
            Change::SetPlace(place) => {
                if right != Right::Free {
                    return Err(refusal(
                        ErrorReason::Conflict,
                        "This machine has just joined a network. Choose again",
                    ));
                }

                if place.machine.is_some() {
                    return Err(no_machines_yet());
                }

                self.write_place(place).await.map_err(refused)?;
            }
            Change::SetRoute { route, agent } => {
                self.network
                    .may_take_route(self.state.group, route, agent.as_ref())?;
                if (route, &agent) != (self.state.route, &self.state.chosen_agent) {
                    self.append(vec![RouteChanged { route, agent }.into()], None)
                        .await
                        .map_err(refused)?;
                    self.is_route_new = true;
                    self.goes_on_at = None;
                }

                self.release();
            }
            Change::SendPrompt(prompt) => {
                let blocks: serde_json::Result<Vec<RawJson>> = prompt.content.read();
                if !blocks.is_ok_and(|blocks| !blocks.is_empty()) {
                    return Err(refusal(
                        ErrorReason::InvalidRequest,
                        "A message must be a list of at least one ACP content block",
                    ));
                }

                self.network.may_go_on(self.state.group)?;
                let (id, term) = (self.id, self.state.newest.term);
                self.write(move |log| log.queue_prompt(id, term, now(), &prompt))
                    .await
                    .map_err(refused)?;
                self.release();
                self.wait_for_a_copy().await;
            }
            Change::WithdrawPrompt(prompt) => {
                self.reach_agent().await?;
                if self.pending_prompt() == Some(prompt) {
                    let waiting = self.waiting.as_ref().filter(|it| it.text.is_some());
                    if waiting.is_some_and(|it| it.waits_for == WaitsFor::Agent) {
                        self.stop_turn(RunningTurn::Prompt(prompt)).await?;
                        return Ok(None);
                    }

                    return Err(refused(runtime_log::Error::PromptAlreadyAccepted(prompt)));
                }

                let (id, term) = (self.id, self.state.newest.term);
                self.write(move |log| log.withdraw_prompt(id, term, now(), prompt))
                    .await
                    .map_err(refused)?;
            }
            Change::StopTurn(prompt) => self.stop_turn(RunningTurn::Prompt(prompt)).await?,
            Change::CloneAgain => {
                let has_failed = self.state.paused.as_ref().is_some_and(|it| it.clone_failed);
                if let Some(repository) = self.state.repository.clone().filter(|_| has_failed) {
                    self.append(vec![RepositoryChosen { repository }.into()], None)
                        .await
                        .map_err(refused)?;
                }
            }
            Change::StopOwnTurn(started) => self.stop_turn(RunningTurn::Own(started)).await?,
            Change::SetOption { option, value } => {
                self.connect().await;
                if self.is_summing_up() {
                    return Err(refusal(
                        ErrorReason::Unavailable,
                        "The chat is being summed up. Try again in a moment",
                    ));
                }

                let agent = self.agent.as_mut().ok_or_else(|| {
                    refusal(
                        ErrorReason::Unavailable,
                        "The chat has no agent running. Send it a message first",
                    )
                })?;
                let sent = value.read().map_err(|_| {
                    refusal(
                        ErrorReason::InvalidRequest,
                        "The option's value is not JSON",
                    )
                })?;
                agent
                    .set_option(option.clone(), value)
                    .map_err(|error| refusal(ErrorReason::InvalidRequest, error.to_string()))?;
                return Ok(Some(Unconfirmed::Option {
                    option,
                    value: sent,
                }));
            }
            Change::AnswerAgent { request, result } => {
                return self.answer_agent(request, result).await;
            }
            Change::Move { to } => {
                let to = match to {
                    Some(to) => to,
                    None => {
                        let wanted = self.wanted().await.map_err(refused)?;
                        self.network.another_machine(&wanted)?
                    }
                };
                if self.network.machine().as_ref() == Some(&to) {
                    return Ok(None);
                }

                self.begin_move(to, MoveReason::Requested, false)?;
                return Ok(Some(Unconfirmed::Move));
            }
            Change::HearCommands => self.hear_commands().await.map_err(|error| {
                let problem = format!("The chat cannot hear its commands: {error:#}");
                refusal(ErrorReason::Internal, problem)
            })?,
            Change::EndAgent => {
                self.desktop = None;
                self.end_agent_here(Turn::Ends).await?;
            }
            Change::Arrive { term, after, moved } => {
                self.desktop = None;
                self.copying.shutdown().await;
                self.copied.send_replace(BTreeMap::new());
                let before = self.entry(after.position).await.map_err(refused)?;
                let before = before.and_then(|entry| entry.read().ok().flatten());
                let id = self.id;
                self.write(move |log| log.take_over(id, term, now(), after, &moved.into()))
                    .await
                    .map_err(refused)?;
                self.uncounted_tokens = match before {
                    Some(Event::ChatLeaving(leaving)) => leaving.uncounted_tokens,
                    _ => None,
                };
                self.release();
                self.started = None;
                self.has_just_arrived = true;
            }
            Change::Delete => {
                self.desktop = None;
                self.delete_from_network().await?;
                self.delete().await?;
            }
            Change::Forget => {
                self.desktop = None;
                if let Some(recording) = self.recording.take() {
                    let _ = recording.await;
                }

                self.delete().await?;
            }
        }

        Ok(None)
    }

    async fn stop_turn(&mut self, turn: RunningTurn) -> Result<(), CommandError> {
        let first = self
            .state
            .queue
            .first()
            .map(|it| RunningTurn::Prompt(it.prompt));
        if first == Some(turn) && self.cloning.is_some() {
            self.stop_clone().await?;
            return self
                .pause_clone(STOPPED.to_owned())
                .await
                .map_err(|error| refusal(ErrorReason::Internal, format!("{error:#}")));
        }

        self.reach_agent().await?;
        let state = &self.state;
        let (is_with_agent, is_interrupted) = match turn {
            RunningTurn::Prompt(prompt) => {
                let running = state.turn.as_ref();
                let is_running = running.is_some_and(|it| it.prompts.contains(&prompt));
                let interrupted = state.interrupted.as_ref();
                (
                    is_running || self.pending_prompt() == Some(prompt),
                    interrupted.is_some_and(|it| it.prompts.contains(&prompt)),
                )
            }
            RunningTurn::Own(started) => {
                let running = state.turn.as_ref();
                (running.is_some_and(|it| it.started == Some(started)), false)
            }
        };
        if !is_with_agent && !is_interrupted {
            return Ok(());
        }

        let mut events = vec![StopRequested {}.into()];
        if !is_with_agent {
            let outcome = TurnOutcome::Stopped;
            let tokens = None;
            events.push(TurnEnded { outcome, tokens }.into());
        }

        self.append(events, None).await.map_err(refused)?;
        if let Some(agent) = &mut self.agent {
            agent.stop();
        }

        Ok(())
    }

    /// Removes what is there of a clone that is being made.
    async fn stop_clone(&mut self) -> Result<(), CommandError> {
        let Some(cloning) = self.cloning.take() else {
            return Ok(());
        };
        let stopped = cloning.stop().await;
        stopped.map_err(|error| {
            let problem = format!("What was cloned could not be removed: {error}");
            refusal(ErrorReason::Internal, problem)
        })
    }

    async fn end_clone(&mut self, cloned: Result<(), String>) {
        self.cloning = None;
        if !self.may_write(self.network.right(self.id)) {
            return;
        }

        let ended = match cloned {
            Ok(()) => {
                let cloned = self.append(vec![RepositoryCloned {}.into()], None);
                cloned.await.map_err(anyhow::Error::from)
            }
            Err(reason) => self.pause_clone(reason).await,
        };
        if let Err(error) = ended {
            self.lose_contact(error).await;
        }
    }

    fn is_summing_up(&self) -> bool {
        let agent = self.agent.as_ref();
        agent.is_some_and(|agent| agent.summing_up_for().is_some())
    }

    /// An event as the log will hold it, to be read together with those that are saved.
    fn unsaved_entry(&self, event: &Event) -> Option<Entry> {
        let newest = self.state.newest;
        Some(Entry {
            position: newest.position,
            term: newest.term,
            at: now(),
            kind: event.kind().to_owned(),
            data: event.data().ok()?,
        })
    }

    /// The prompt the agent was given and has not accepted yet.
    fn pending_prompt(&self) -> Option<PromptId> {
        self.agent.as_ref().and_then(Agent::pending_prompt)
    }

    async fn answer_agent(
        &mut self,
        request: Mark,
        result: RawJson,
    ) -> Result<Option<Unconfirmed>, CommandError> {
        let entry = self.entry(request.position).await.map_err(refused)?;
        if entry.as_ref().is_some_and(|entry| entry.mark() != request) {
            return Err(refusal(
                ErrorReason::Conflict,
                "Another entry has taken the place of that request",
            ));
        }

        let Some(Event::AcpMessage(asked)) =
            entry.and_then(|entry| entry.read().ok().flatten()).filter(
                |event| matches!(event, Event::AcpMessage(asked) if asked.from != AcpSide::Client),
            )
        else {
            return Err(refusal(
                ErrorReason::InvalidRequest,
                "The agent did not ask anything there",
            ));
        };
        let is_from_runtime = asked.from == AcpSide::Runtime;
        let question = asked
            .message
            .read::<Value>()
            .ok()
            .filter(|_| is_from_runtime);
        let question = question.as_ref().and_then(|it| it["id"].as_str());
        if let Some(question) = question
            && self.asking.contains_key(question)
        {
            self.answer_question(question, &result).await?;
            return Ok(None);
        }

        let was_open = self.is_open(request.position);
        self.reach_agent().await?;
        if !self.is_open(request.position) {
            return if was_open {
                Err(no_longer_asked())
            } else {
                Ok(None)
            };
        }

        if is_from_runtime {
            return Err(unreachable_agent());
        }

        let agent = self.agent.as_mut().ok_or_else(unreachable_agent)?;
        agent.answer(&asked.message, &result);
        let request = request.position;
        Ok(Some(Unconfirmed::Answer { request }))
    }

    async fn answer_question(
        &mut self,
        request: &str,
        result: &RawJson,
    ) -> Result<(), CommandError> {
        let asking = self.asking.get(request);
        if asking.is_none_or(|asking| asking.answer.is_closed()) {
            self.withdraw(request).await.map_err(|error| {
                refusal(
                    ErrorReason::Internal,
                    format!("The question could not be withdrawn: {error}"),
                )
            })?;
            return Err(no_longer_asked());
        }

        let invalid = |_| refusal(ErrorReason::InvalidRequest, "The answer is not JSON");
        let answer = answer_message(request, result).map_err(invalid)?;
        let result = result.read().map_err(invalid)?;
        self.append(vec![answer.into()], None)
            .await
            .map_err(refused)?;
        if let Some(asking) = self.asking.remove(request) {
            let decision = Decision::read(&result, &asking.question);
            self.allowed.remember(asking.question, decision);
            let _ = asking.answer.send(decision != Decision::No);
        }

        self.allow_what_still_waits().await;
        Ok(())
    }

    /// The answer to one question can cover others that wait beside it. One whose
    /// answer cannot be written down keeps waiting.
    async fn allow_what_still_waits(&mut self) {
        let waiting = self.asking.iter().filter(|(_, asking)| {
            !asking.answer.is_closed() && self.allowed.covers(&asking.question)
        });
        let covered: Vec<_> = waiting.map(|(request, _)| request.clone()).collect();
        for request in covered {
            let answered = async {
                let answer = covered_answer(&request)?;
                anyhow::Ok(self.append(vec![answer.into()], None).await?)
            };
            if let Err(error) = answered.await {
                eprintln!(
                    "A question in chat {} still waits, although an earlier answer covers it: {error:#}",
                    self.id
                );
                continue;
            }

            if let Some(asking) = self.asking.remove(&request) {
                let _ = asking.answer.send(true);
            }
        }
    }

    /// Puts a question to a person. One that cannot be put to
    /// anybody is denied, by dropping it.
    async fn hear_question(&mut self, asker: Asker, heard: FromAgent) {
        let result = match heard {
            FromAgent::Asked(asked) => self.ask_person(asker, *asked).await,
            FromAgent::HungUp(request) => self.withdraw(&request).await,
            FromAgent::Noted(noted) => {
                let noted = self.append(vec![noted.into()], None).await;
                noted.map_err(anyhow::Error::from)
            }
            FromAgent::ToolsChanged => {
                self.has_outdated_tools = true;
                Ok(())
            }
        };
        if let Err(error) = result {
            eprintln!(
                "A question in chat {} could not be asked: {error:#}",
                self.id
            );
        }
    }

    async fn ask_person(&mut self, asker: Asker, asked: Asked) -> Result<()> {
        if asker == Asker::Command && !self.may_write(self.network.right(self.id)) {
            return Ok(());
        }

        self.renew_allowed().await?;
        if self.allowed.covers(&asked.question) {
            let _ = asked.answer.send(true);
            return Ok(());
        }

        let session = self.state.session.as_ref().map(|it| it.session.clone());
        let session = match asker {
            Asker::Agent => session.filter(|_| self.state.has_agent()),
            Asker::Command => Some(session.unwrap_or_else(|| SessionId::new(self.id.to_string()))),
        };
        let Some(session) = session else {
            return Ok(());
        };
        let message = asked.to_message(&session)?;
        self.append(vec![message.clone().into()], None).await?;
        let asking = Asking {
            asker,
            message,
            position: self.state.newest.position,
            question: asked.question,
            answer: asked.answer,
        };
        self.asking.insert(asked.request, asking);
        Ok(())
    }

    async fn withdraw(&mut self, request: &str) -> Result<()> {
        if let Some(asking) = self.asking.remove(request)
            && self.is_open(asking.position)
        {
            self.append(vec![withdrawal(request)?.into()], None).await?;
        }

        Ok(())
    }

    /// Whether a command of an app still waits for the answer to this request.
    fn is_command_waiting(&self, request: &str) -> bool {
        let asking = self.asking.get(request);
        asking.is_some_and(|it| it.asker == Asker::Command && !it.answer.is_closed())
    }

    /// Hands on what a person who is elsewhere should hear about.
    async fn notify(&mut self) {
        let newest = self.state.newest;
        if !self.told.is_new(newest) {
            return;
        }

        if self.is_elsewhere() {
            self.told.pass_over(newest);
            return;
        }

        if !self.may_write(self.network.right(self.id)) {
            return;
        }

        let status = self.state.status();
        let saying = match status {
            Status::Waiting => {
                let Some(position) = self.told.untold_request(&self.state.open_requests) else {
                    return;
                };
                let entry = self.entry(position).await;
                entry
                    .ok()
                    .flatten()
                    .and_then(|entry| self.told.question(&entry))
            }
            Status::Working | Status::Starting => return,
            Status::Idle | Status::Failed | Status::Paused => {
                let is_paused = self.state.paused.is_some();
                let goes_on = goes_on_by_itself(
                    self.has_work(),
                    is_paused,
                    self.is_held,
                    self.is_summing_up(),
                );
                if goes_on {
                    return;
                }

                let since = FollowFrom::After(self.told.since());
                let Ok(entries) = self.entries(since).await else {
                    return;
                };
                let is_failed = status == Status::Failed;
                self.told.ending(&entries, newest, is_failed, now())
            }
        };
        let Some(saying) = saying else {
            return;
        };

        self.notifications.tell(Notice {
            chat: self.id,
            group: self.state.group,
            tags: self.state.tags.clone(),
            title: self.state.title().map(str::to_owned),
            saying,
        });
    }

    /// The end of an agent closes every question in the log, so this asks again what a
    /// command still waits for. Without an agent it also withdraws what nobody waits for.
    async fn keep_asking(&mut self) {
        let right = self.network.right(self.id);
        let has_left = right == Right::Left;
        if has_left || self.is_elsewhere() {
            self.asking.retain(|_, it| it.asker == Asker::Agent);
        }

        if !has_left && !self.may_write(right) {
            return;
        }

        let closed = self
            .asking
            .iter()
            .filter(|(request, it)| self.is_command_waiting(request) && !self.is_open(it.position));
        let closed: Vec<_> = closed.map(|(request, _)| request.clone()).collect();
        let kept = async {
            for request in closed {
                let Some(message) = self.asking.get(&request).map(|it| it.message.clone()) else {
                    continue;
                };
                self.append(vec![message.into()], None).await?;
                let position = self.state.newest.position;
                if let Some(asking) = self.asking.get_mut(&request) {
                    asking.position = position;
                }
            }

            if !self.state.has_agent() {
                self.withdraw_unheard().await?;
            }

            anyhow::Ok(())
        };
        if let Err(error) = kept.await {
            eprintln!(
                "The questions of chat {} could not be kept: {error:#}",
                self.id
            );
        }
    }

    /// Withdraws what an earlier agent or server asked.
    async fn withdraw_unheard(&mut self) -> Result<()> {
        let mut withdrawn = Vec::new();
        for open in &self.state.open_requests {
            if let Some(request) = open.request.as_str()
                && is_from_runtime(request)
                && !self.is_command_waiting(request)
            {
                withdrawn.push(withdrawal(request)?.into());
            }
        }

        if !withdrawn.is_empty() {
            self.append(withdrawn, None).await?;
        }

        Ok(())
    }

    fn open_desktop(&mut self, by: OpenedBy) -> Result<Viewer, CommandError> {
        let access = DesktopAccess::resolve(&self.network, self.id, &self.state)?;
        access.authorise(&self.network, &by)?;
        self.desktop.take_if(|desktop| desktop.access != access);
        let desktop = self.desktop.get_or_insert_with(|| {
            let (network, log, setup) =
                (self.network.clone(), self.log.clone(), self.setup.clone());
            let socket = self.desktop_socket.clone();
            access.clone().start_worker(network, log, setup, socket)
        });
        desktop.worker.set_enabled(self.network.desktop_enabled());
        let session = desktop
            .worker
            .connect(by.clone())
            .map_err(|_| refusal(ErrorReason::Unavailable, "The desktop closed. Reopen it"))?;

        Ok(Viewer::Local {
            session,
            problem: desktop.worker.problem(),
            access: Box::new(access),
            network: self.network.clone(),
            log: self.log.clone(),
            by,
        })
    }

    /// Answers the sandboxes of commands that apps run in the chat.
    async fn hear_commands(&mut self) -> Result<()> {
        if self.commands.is_none() {
            let socket = self.setup.sandbox.approvals_of_commands(self.id);
            let folder = socket.parent().map(Path::to_owned);
            let folder = folder.context("the socket has no folder")?;
            blocking(move || make_private(&folder)).await?;
            let mut commands = Approvals::new();
            commands.hear_sandbox(&socket, ANSWER_COMMANDS_WITHIN)?;
            self.commands = Some(commands);
        }

        self.renew_allowed().await
    }

    /// What a person allowed for the whole chat counts no longer than its term.
    async fn renew_allowed(&mut self) -> Result<()> {
        if self.allowed_in != Some(self.state.newest.term) {
            let entries = self.entries(FollowFrom::Start).await?;
            self.read_allowed(&entries);
        }

        Ok(())
    }

    fn read_allowed(&mut self, entries: &[Entry]) {
        let newest = self.state.newest.term;
        let since = self.network.answers_since(self.id, &self.state);
        self.allowed = allowed_for_chat(entries, since.unwrap_or(Some(newest)));
        self.allowed_in = Some(newest);
    }

    /// `None` for an agent without tools.
    async fn listen_for_tools(&self, spec: &Spec) -> Result<Option<ToolsPort>> {
        if spec.mcp_servers.is_empty() {
            return Ok(None);
        }

        Ok(Some(self.setup.attach(self.id).listen().await?))
    }

    /// Answers the sandbox of the agent that runs now, and serves its tools.
    /// Whoever asked an earlier server was told no when it stopped.
    async fn listen_to_agent(
        &mut self,
        spec: &Spec,
        sandboxed: bool,
        tools: Option<ToolsPort>,
        entries: &[Entry],
    ) -> Result<()> {
        let mut approvals = Approvals::new();
        let answer_within = spec.harness.answer_within();
        if sandboxed {
            let socket = self.setup.sandbox.approvals(self.id);
            approvals.hear_sandbox(&socket, answer_within)?;
        }

        if let Some(port) = tools {
            let tools = ChatTools {
                chat: self.id,
                network: self.network.clone(),
                agent: self.state.title().unwrap_or(spec.harness.id()).to_owned(),
                tags: self.state.tags.clone(),
                answer_within,
                rereads: spec.harness.rereads_tools(),
                ran_before: self.agent.is_some(),
                read_tools: self.setup.read_tools_file(self.id),
            };
            approvals.serve_tools(port, tools);
        }

        self.approvals = Some(approvals);
        self.read_allowed(entries);
        self.withdraw_unheard().await
    }

    fn policy(&self) -> Result<Option<ChatPolicy>, CommandError> {
        self.network.policy(self.id, &self.state)
    }

    fn is_open(&self, request: Position) -> bool {
        let mut open = self.state.open_requests.iter();
        open.any(|open| open.position == request)
    }

    /// Records the deletion, so that every other machine deletes its copy.
    async fn delete_from_network(&mut self) -> Result<(), CommandError> {
        if matches!(self.network.right(self.id), Right::Free | Right::Left) {
            return Ok(());
        }

        if let Some(recording) = self.recording.take() {
            let _ = recording.await;
        }

        match self.network.change_chat(self.id, ChatChange::Delete).await {
            Err(error) if error.reason != ErrorReason::ChatNotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// Ends an agent of this machine, also one it has lost sight of.
    async fn end_agent_here(&mut self, turn: Turn) -> Result<(), CommandError> {
        if self.is_agent_out_of_reach() {
            let connected = self.try_connect().await;
            connected.map_err(|_| unreachable_agent())?;
        }

        self.end_agent(turn).await;
        if self.has_agent_here() {
            return Err(unreachable_agent());
        }

        Ok(())
    }

    /// Stops the agent, has a control plane node save everything, and only then
    /// lets the ledger name the new owner.
    async fn leave(&mut self, moving: &Moving) -> Result<(), CommandError> {
        let to = moving.to.clone();
        let reason = moving.reason;
        self.may_leave_for(&to)?;
        let meter = Meter::default();
        let already_sent = moving.meter.done();
        let saving = |finished: bool| {
            let done = meter.done();
            let amount = if done == 0 && already_sent > 0 {
                Some(ProgressAmount {
                    done: already_sent,
                    total: already_sent,
                })
            } else if finished && done > 0 {
                Some(ProgressAmount { done, total: done })
            } else {
                meter.amount()
            };
            progress("Saving the chat".to_owned(), amount)
        };
        self.tell(None, Some(saving(true)));
        self.stop_clone().await?;
        let term = self.state.newest.term;
        self.desktop = None;
        let started = self.last_start().await.map_err(refused)?;
        let harness = started.and_then(|started| Harness::from_id(&started.harness));
        let may_resume = harness.is_some_and(Harness::can_move_sessions);
        self.end_agent_here(Turn::GoesOn { may_resume }).await?;
        let was_here = self.setup.agent_folder(self.id);
        let made = blocking(move || fs::create_dir_all(was_here)).await;
        made.map_err(|error| refusal(ErrorReason::Internal, error.to_string()))?;
        self.save_session().await;
        let folder = self.folder_copying(term);
        let copying = folder.hand_over(&meter);
        tokio::pin!(copying);
        let mut report = interval(LOOKED_AT_EVERY);

        loop {
            tokio::select! {
                result = &mut copying => break result?,
                _ = report.tick() => self.tell(None, Some(saving(false))),
            }
        }

        self.tell(None, Some(saving(true)));
        let leaving = ChatLeaving {
            to: to.clone(),
            reason,
            uncounted_tokens: self.uncounted_tokens,
        };
        self.append(vec![leaving.into()], None)
            .await
            .map_err(refused)?;
        self.wait_until_saved_elsewhere().await?;
        self.send_session().await?;
        self.network.set_handing_over(self.id, true);
        self.network.give_up(self.id, term).await?;
        let going_to = to.clone();
        let change = ChatChange::Move { term, to };
        let moved = self.network.change_chat(self.id, change).await;
        self.copying.shutdown().await;
        if moved.is_err() {
            self.is_in_ledger = false;
            self.may_record = true;
        }

        moved?;
        self.tell(None, Some(moving.progress(&self.network)));
        self.network.news().hand_on(self.id, &going_to);
        self.network.set_handing_over(self.id, false);
        Ok(())
    }

    fn may_leave_for(&self, to: &MachineId) -> Result<(), CommandError> {
        self.network.may_move(self.state.group, to)?;
        if self.state.repository.is_some() {
            self.network.knows_repositories(to)?;
        }

        let only = self.network.only_machine(self.id, &self.state)?;
        if only.is_some_and(|only| only != *to) {
            return Err(refusal(
                ErrorReason::Conflict,
                "This chat runs only on the machine that was chosen for it. Choose another one for the chat first",
            ));
        }

        if !self.state.open_requests.is_empty() {
            return Err(refusal(
                ErrorReason::Conflict,
                "The agent waits for an answer. Answer it first, then move the chat",
            ));
        }

        Ok(())
    }

    /// Copies the folder to where the chat goes. The chat leaves once that is done.
    fn begin_move(
        &mut self,
        to: MachineId,
        reason: MoveReason,
        follows_place: bool,
    ) -> Result<(), CommandError> {
        self.may_leave_for(&to)?;
        if self.moving.as_ref().is_some_and(|moving| moving.to == to) {
            return Ok(());
        }

        self.stop_move(refusal(
            ErrorReason::Conflict,
            "The chat goes to another machine that was chosen since",
        ));
        let (network, meter) = (self.network.clone(), Meter::default());
        let folder = self.folder_copying(self.state.newest.term);
        let mut copying = JoinSet::new();
        let (target, counted) = (to.clone(), meter.clone());
        copying.spawn(async move {
            network.report_to(&target).await;
            folder.hand_over(&counted).await
        });
        self.moving = Some(Moving {
            to,
            reason,
            follows_place,
            meter,
            copying,
            asked_by: Vec::new(),
        });
        Ok(())
    }

    fn stop_move(&mut self, why: CommandError) {
        if let Some(moving) = self.moving.take() {
            moving.answer(&Err(why));
        }
    }

    /// Has the chat leave, or remembers why it could not.
    async fn end_move(&mut self, copied: Result<(), CommandError>) {
        let Some(moving) = self.moving.take() else {
            return;
        };
        let to = moving.to.clone();
        let moved = match copied {
            Ok(()) => self.leave(&moving).await,
            Err(error) => Err(error),
        };
        let was_asked = moving.answer(&moved);
        if let Err(error) = moved {
            if !was_asked {
                self.remember_failed_move(to, error);
            }

            self.follow_right();
        }
    }

    /// Takes the chat to the machine that a person chose for it, between two turns. One that
    /// apps may still put files into goes with its first message. Returns whether it moves.
    async fn follow_place(&mut self) -> bool {
        let only = self.network.only_machine(self.id, &self.state);
        let only = only.ok().flatten();
        if let Some(moving) = &self.moving {
            let is_wanted = only.as_ref() == Some(&moving.to);
            if is_wanted || (only.is_none() && !moving.follows_place) {
                return true;
            }

            self.stop_move(refusal(
                ErrorReason::Conflict,
                "Another place was chosen for the chat",
            ));
        }

        let is_elsewhere = only.is_some() && only != self.network.machine();
        let is_between_turns = self.state.turn.is_none()
            && !self.has_work()
            && !self.state.is_starting()
            && self.state.open_requests.is_empty()
            && self.unconfirmed.is_empty()
            && self.pending_prompt().is_none();
        if !is_elsewhere || !is_between_turns || may_be_filled(&self.state) {
            return false;
        }

        self.forget_old_failed_moves();
        let Ok(wanted) = self.wanted().await else {
            return false;
        };
        let machine = match self.network.next_turn(&wanted) {
            Ok(Next::ChosenMachine(machine)) => machine,
            Ok(Next::Elsewhere { to, .. }) => {
                let Placement { machine, choice } = to;
                let reason = MoveReason::Requested;
                if self.ask_for_summary(Some(&machine), &choice, reason).await {
                    return true;
                }

                machine
            }
            _ => return false,
        };
        if let Err(error) = self.begin_move(machine.clone(), MoveReason::Requested, true) {
            self.remember_failed_move(machine, error);
            return false;
        }

        true
    }

    /// Returns once every control plane node that is online and may have the
    /// chat has everything, and at least one does. This machine may be that one.
    async fn wait_until_saved_elsewhere(&self) -> Result<(), CommandError> {
        let saved = timeout(LAST_ENTRIES_WITHIN, async {
            let mut look_again = interval(LOOK_FOR_COPIES_EVERY);
            while !self.is_saved_elsewhere() {
                look_again.tick().await;
            }
        });
        saved.await.map_err(|_| {
            refusal(
                ErrorReason::Unavailable,
                "The chat cannot move, because a control plane node does not have its newest messages yet",
            )
        })
    }

    fn is_saved_elsewhere(&self) -> bool {
        let copied = self.copied.borrow();
        let has_all = |machine: &MachineId| {
            let held = copied.get(machine);
            held.is_some_and(|held| held.covers(self.state.newest))
        };
        let targets = self.network.copy_targets(self.state.group);
        let mut online = targets.iter().filter(|it| self.network.is_online(it));
        online.all(has_all) && (self.network.is_control_plane() || targets.iter().any(has_all))
    }

    /// Keeps the agent's own files about its session, so that it can go on
    /// elsewhere. Without them it starts from a summary there.
    async fn save_session(&self) {
        let (Some(current), Some(started)) = (&self.state.session, &self.state.agent) else {
            return;
        };
        if self.network.machine().is_none() || self.agent.is_some() || self.state.has_agent() {
            return;
        }

        let login = self.used_login(&current.harness).await;
        let read = self.read_session(current, &started.folder, login);
        let files = match read.await {
            Ok(Some(files)) => files,
            Ok(None) => return,
            Err(error) => {
                return eprintln!("The session of chat {} is not copied: {error:#}", self.id);
            }
        };
        let copy = SessionCopy {
            session: current.session.clone(),
            harness: current.harness.clone(),
            covers: self.state.newest,
            files: files
                .into_iter()
                .map(|file| runtime_log::SessionFile {
                    name: file.name,
                    content: file.content,
                })
                .collect(),
        };
        let (log, id) = (self.log.clone(), self.id);
        let saved = blocking(move || log.save_session(id, &copy)).await;
        if let Err(error) = saved {
            eprintln!("The session of chat {} is not copied: {error}", self.id);
        }
    }

    async fn send_session(&self) -> Result<(), CommandError> {
        let term = self.state.newest.term;
        let targets = self.network.copy_targets(self.state.group);
        let online = targets
            .iter()
            .filter(|machine| self.network.is_online(machine));
        let copies = online.map(|machine| {
            (
                self.network.name_of(machine),
                send_session(&self.network, &self.log, self.id, term, machine),
            )
        });
        send_sessions(copies.collect::<Vec<_>>()).await
    }

    /// Session files that came with the chat and hold all the agent knew. No
    /// agent was started since.
    async fn session_that_arrived(
        &self,
        entries: &[Entry],
    ) -> runtime_log::Result<Option<SessionCopy>> {
        let (log, id) = (self.log.clone(), self.id);
        let copy = blocking(move || log.newest_session(id)).await?;
        let Some(copy) = copy else {
            return Ok(None);
        };
        let is_current = self.state.session.as_ref().is_some_and(|current| {
            current.session == copy.session && current.harness == copy.harness
        });
        let after = entries
            .iter()
            .skip_while(|entry| entry.mark() != copy.covers)
            .skip(1);
        let went_on = after
            .filter_map(|entry| entry.read().ok()?)
            .any(|event| matches!(event, Event::SessionReady(_)) || begins_turn(&event));
        Ok((is_current && !went_on).then_some(copy))
    }

    /// Whether the agent can resume its session in `folder`.
    async fn bring_session(
        &self,
        entries: &[Entry],
        folder: &str,
        login: Option<&Path>,
        agent: AgentIs,
    ) -> Result<bool> {
        if let AgentIs::NotStarted { sandboxed } = agent
            && is_session_sandboxed(entries) != sandboxed
        {
            return Ok(false);
        }

        if is_session_here(entries, self.network.machine().as_ref()) {
            return Ok(agent == AgentIs::Running || self.change_login(folder, login).await);
        }

        let Some(copy) = self.session_that_arrived(entries).await? else {
            return Ok(false);
        };
        if agent == AgentIs::Running {
            return Ok(true);
        }

        let arrived = copy.files.into_iter().map(|file| SessionFile {
            name: file.name,
            content: file.content,
        });
        let session = CurrentSession {
            session: copy.session,
            harness: copy.harness,
        };
        let login = login.map(Path::to_owned);
        let is_placed = self.place_session(&session, folder, login, arrived.collect());
        Ok(is_placed.await)
    }

    /// Copies the session to another login of its harness on this machine, if it
    /// is not there. Without it the agent starts from a summary.
    async fn change_login(&self, folder: &str, login: Option<&Path>) -> bool {
        let Some(current) = &self.state.session else {
            return false;
        };
        let used = self.used_login(&current.harness).await;
        if used.as_deref() == login {
            return true;
        }

        let is_sandboxed = |login: Option<&Path>| login.is_some_and(Setup::is_sandboxed_login);
        if is_sandboxed(used.as_deref()) != is_sandboxed(login) {
            return false;
        }

        let read = self.read_session(current, folder, used).await;
        let login = login.map(Path::to_owned);
        match read {
            Ok(Some(files)) => self.place_session(current, folder, login, files).await,
            Ok(None) => false,
            Err(error) => {
                eprintln!("Chat {} goes on from a summary: {error:#}", self.id);
                false
            }
        }
    }

    async fn read_session(
        &self,
        session: &CurrentSession,
        folder: &str,
        login: Option<PathBuf>,
    ) -> Result<Option<Vec<SessionFile>>> {
        let files = self.session_files(&session.harness, folder, login);
        let read = files.await?.read(&session.session, Path::new(folder)).await;
        self.setup.sandbox.clean_session_files(self.id).await;
        Ok(read?)
    }

    async fn place_session(
        &self,
        session: &CurrentSession,
        folder: &str,
        login: Option<PathBuf>,
        files: Vec<SessionFile>,
    ) -> bool {
        let placing = async {
            let place = self.session_files(&session.harness, folder, login);
            let place = place.await?;
            let placed = place.place(&session.session, Path::new(folder), files);
            anyhow::Ok(placed.await?)
        };
        let placed = placing.await;
        self.setup.sandbox.clean_session_files(self.id).await;
        if let Err(error) = &placed {
            eprintln!("Chat {} goes on from a summary: {error:#}", self.id);
        }

        placed.is_ok()
    }

    /// A program that reads or writes sessions runs in a sandbox if the agents that
    /// use the login do.
    async fn session_files(
        &self,
        harness: &HarnessId,
        folder: &str,
        login: Option<PathBuf>,
    ) -> Result<SessionFiles> {
        let known = Harness::from_id(harness);
        let known = known.with_context(|| format!("there is no agent called {harness}"))?;
        let is_sandboxed = login.as_deref().is_some_and(Setup::is_sandboxed_login);
        let mut spec = login_spec(known, login, folder.to_owned());
        if is_sandboxed {
            let (chosen, policy) = (&self.state.folder, ChatPolicy::isolated());
            let unusable = self.setup.unusable_folder(self.id, chosen, &policy);
            if let Some(obstacle) = unusable.await {
                bail!(obstacle);
            }

            let sandbox = &self.setup.sandbox;
            sandbox.prepare_session_files(self.id, &mut spec).await?;
        }

        Ok(SessionFiles {
            harness: spec.harness,
            program: spec.program,
            wrapper: spec.wrapper,
            port: spec.port,
            login: spec.login,
            environment: env::vars_os().collect(),
        })
    }

    /// The login folder that the newest agent of this harness used here. `None`
    /// is the harness's own.
    async fn used_login(&self, harness: &HarnessId) -> Option<PathBuf> {
        let (setup, chat, harness) = (self.setup.clone(), self.id, harness.clone());
        blocking(move || setup.used_login(chat, &harness)).await
    }

    async fn remember_login(&self, harness: &HarnessId, login: Option<PathBuf>) -> Result<()> {
        let file = self.setup.used_login_file(self.id, harness);
        let agent_folder = self.setup.agent_folder(self.id);
        blocking(move || match login {
            Some(login) => {
                make_private(&agent_folder)?;
                write_private(&file, login.as_os_str().as_bytes())
            }
            None => match fs::remove_file(file) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            },
        })
        .await
    }

    async fn remember_given(&self, given: &Given) -> Result<()> {
        let file = self.setup.given_file(self.id);
        let agent_folder = self.setup.agent_folder(self.id);
        let given = serde_json::to_vec(given)?;
        blocking(move || {
            make_private(&agent_folder)?;
            write_private(&file, &given)
        })
        .await
    }

    fn folder_copying(&self, term: Term) -> FolderCopying {
        FolderCopying {
            network: self.network.clone(),
            log: self.log.clone(),
            setup: self.setup.clone(),
            chat: self.id,
            group: self.state.group,
            term,
        }
    }

    async fn delete(&mut self) -> Result<(), CommandError> {
        self.stop_clone().await?;
        self.end_agent_here(Turn::Ends).await?;
        self.network.out_of_reach().set(self.id, false);
        self.copying.shutdown().await;
        self.commands = None;
        self.setup.sandbox.clean_commands(self.id).await;
        let (log, id) = (self.log.clone(), self.id);
        let copies = self.setup.copies(id);
        let folders = [
            self.setup.throwaway_folder(id),
            self.setup.clone_folder(id),
            self.setup.git_folder(id),
            self.setup.moved_folders(id),
            self.setup.agent_folder(id),
            self.setup.harness_folders(id),
        ];
        let removed = blocking(move || {
            copies.delete().map_err(|error| {
                refusal(
                    ErrorReason::Internal,
                    format!("The copies of the chat's folder could not be deleted: {error}"),
                )
            })?;
            for folder in folders {
                remove_folder(&folder).map_err(|error| {
                    refusal(
                        ErrorReason::Internal,
                        format!("The chat's folder could not be deleted: {error}"),
                    )
                })?;
            }

            log.delete_chat(id).map_err(refused)
        });
        removed.await?;
        self.changes.publish(self.id);
        Ok(())
    }

    /// Lets another machine have what the agent did, too.
    async fn stop_idle_agent(&mut self) {
        self.end_agent(Turn::Ends).await;
        self.save_session().await;
        self.copying.shutdown().await;
        self.keep_copies();
    }

    /// Returns once the agent is gone, so that nothing is given to one that is
    /// about to leave.
    async fn end_agent(&mut self, turn: Turn) {
        let was_cut_short = self.state.turn.is_some() && self.is_summing_up();
        let term = self.state.newest.term;
        let mut rights = self.network.follow_rights();
        loop {
            if turn != Turn::Ends {
                self.follow_right();
            }

            let Some(agent) = &mut self.agent else {
                break;
            };
            match turn {
                Turn::Ends => agent.close(),
                Turn::GoesOn { may_resume } => agent.close_mid_turn(may_resume),
            }

            let mut batch = tokio::select! {
                batch = agent.next() => batch,
                _ = rights.changed(), if turn != Turn::Ends => continue,
            };
            if turn != Turn::Ends
                && let Ok(batch) = &mut batch
            {
                leave_ends_out(batch, is_end_by_us);
            }

            self.take(batch).await;
        }

        let is_still_ours = self.state.newest.term == term;
        if turn == Turn::Ends && was_cut_short && is_still_ours && self.state.interrupted.is_some()
        {
            let outcome = TurnOutcome::Stopped;
            let tokens = None;
            let ended = TurnEnded { outcome, tokens };
            let ended = self.append(vec![ended.into()], None).await;
            if let Err(error) = ended {
                self.lose_contact(anyhow!(error)).await;
            }
        }
    }

    /// Saves what the agent did, and only then lets its keeper forget it.
    async fn take(&mut self, batch: Result<Batch, AgentError>) {
        let is_between_turns = self.state.turn.is_none();
        let ended = batch.as_ref().ok().and_then(|batch| batch.ended);
        if ended == Some(ExitCause::ModelNotOffered) {
            self.report_refused_model().await;
        }

        let batch = match batch {
            Ok(mut batch) if ends_agent(&batch, is_between_turns) => {
                self.take_until_end(&mut batch).await.map(|()| batch)
            }
            batch => batch,
        };
        let batch = match batch {
            Ok(batch) => self.report_usage(batch).await,
            error => error,
        };
        let mut batch = match batch {
            Ok(batch) => batch,
            Err(AgentError::Disconnected(_)) => return self.let_go_of_agent(),
            Err(error) => return self.lose_contact(anyhow!(error)).await,
        };
        let summary = batch.summary.take();
        let is_shortening = summary
            .as_ref()
            .is_some_and(|summary| summary.reason == MoveReason::Compaction);
        if summary.is_some() && !is_between_turns {
            batch.events.iter_mut().for_each(ends_as_planned);
        }

        let has_finished_step = batch.events.iter().any(is_finished_tool_call);
        let mut options: Vec<(String, Value)> =
            batch.events.iter().filter_map(option_sent).collect();
        let mut events = batch.events.clone();
        let was_starting = self.state.is_starting();
        let was_at_work = !is_between_turns || was_starting;
        let may_have_failed = was_at_work || events.iter().any(is_part_of_turn);
        let was_for_summary = summary.is_some();
        if let Some(Summary { reason, text }) = summary {
            let needs_transcript =
                is_shortening && (!is_between_turns || text == Err(NoSummary::ContextFull));
            match text {
                Ok(text) => {
                    let reason = Some(reason);
                    events.push(SummaryWritten { text, reason }.into());
                }
                Err(_) if needs_transcript => {
                    let mut entries = match self.entries(FollowFrom::Start).await {
                        Ok(entries) => entries,
                        Err(error) => return self.lose_contact(anyhow!(error)).await,
                    };
                    entries.extend(events.iter().filter_map(|event| self.unsaved_entry(event)));
                    let text = newest_summary(&entries);
                    let reason = Some(reason);
                    events.push(SummaryWritten { text, reason }.into());
                }
                Err(why) if is_shortening => {
                    let detail = why.to_string();
                    events.push(ChatNotShortened { detail }.into());
                }
                Err(_) => {}
            }
        }

        events.extend(images_left_out(batch.images_left_out));

        let saved = self.append(events, Some(batch.bookmark.clone())).await;
        match saved {
            Ok(()) => {}
            Err(runtime_log::Error::OlderTerm { .. }) => {
                if let Err(error) = self.take_late(batch).await {
                    self.lose_contact(error).await;
                }

                return;
            }
            Err(error) => return self.lose_contact(anyhow!(error)).await,
        }

        self.uncounted_tokens = add_tokens(self.uncounted_tokens, batch.unreported_tokens);
        if let Some(agent) = &mut self.agent
            && let Err(error) = agent.confirm(&batch.bookmark)
        {
            return self.lose_contact(anyhow!(error)).await;
        }

        for (unconfirmed, answer) in mem::take(&mut self.unconfirmed) {
            let is_confirmed = match &unconfirmed {
                Unconfirmed::Answer { request } => !self.is_open(*request),
                Unconfirmed::Move => false,
                Unconfirmed::Option { option, value } => {
                    let sent = options
                        .iter()
                        .position(|sent| sent.0 == *option && sent.1 == *value);
                    sent.map(|sent| options.remove(sent)).is_some()
                }
            };
            if is_confirmed {
                let _ = answer.send(Ok(()));
            } else {
                self.unconfirmed.push((unconfirmed, answer));
            }
        }

        if batch.ended.is_some() {
            self.let_go_of_agent();
            self.stop_listening().await;
        }

        let is_turned_away = batch.refusal.is_some() && !was_for_summary;
        let has_failed = may_have_failed
            && self.state.status() == Status::Failed
            && !self.may_try_another_model().await;
        let is_route_untried = batch.ended.is_some() && self.is_route_new;
        self.is_held = !is_route_untried && (self.is_held || is_turned_away || has_failed);
        if self.is_held && was_starting && batch.ended == Some(ExitCause::Crashed) {
            let mut exits = batch.events.iter().filter_map(|event| match event {
                Event::AgentExited(exited) => Some(exited.detail.trim_end_matches('.')),
                _ => None,
            });
            let reason = exits.next().unwrap_or("It ended before it was ready");
            self.hold(reason, true).await;
        }

        if has_finished_step {
            self.forget_old_failed_moves();
            self.look_at_limits().await;
        }
    }

    /// Saves what the agent still did after another machine took the chat over,
    /// beside the chat, and ends it.
    async fn take_late(&mut self, mut batch: Batch) -> Result<()> {
        self.take_until_end(&mut batch).await?;
        self.append_late(batch.events, Some(batch.bookmark.clone()))
            .await?;
        if let Some(agent) = &mut self.agent {
            agent.confirm(&batch.bookmark)?;
        }

        self.let_go_of_agent();
        self.stop_listening().await;
        Ok(())
    }

    /// Ends the agent and adds everything until it is gone to `batch`.
    async fn take_until_end(&mut self, batch: &mut Batch) -> Result<(), AgentError> {
        while let Some(agent) = &mut self.agent
            && batch.ended.is_none()
        {
            agent.close();
            let next = agent.next().await?;
            batch.events.extend(next.events);
            batch.bookmark = next.bookmark;
            batch.refusal = batch.refusal.take().or(next.refusal);
            batch.summary = batch.summary.take().or(next.summary);
            batch.images_left_out += next.images_left_out;
            batch.unreported_tokens = add_tokens(batch.unreported_tokens, next.unreported_tokens);
            batch.ended = next.ended;
        }

        Ok(())
    }

    /// Tells the router what the provider said. A turn that it turned away goes
    /// on elsewhere or later if the chat has a route: its end is left out, and
    /// everything until the agent is gone is returned as one batch. A server
    /// that stops before that is saved gets the same batch again.
    async fn report_usage(&mut self, mut batch: Batch) -> Result<Batch, AgentError> {
        let account = match self.last_start().await {
            Ok(started) => started.and_then(|started| started.account),
            Err(error) => {
                eprintln!("The account of chat {} is not known: {error}", self.id);
                None
            }
        };
        let Some(account) = account else {
            return Ok(batch);
        };
        let network = self.network.clone();
        let routing = network.routing();
        let at = now();
        if let Some(windows) = batch.usage.take() {
            let reading = UsageReading {
                account,
                at,
                windows,
            };
            routing.record_reading(reading).await;
        }

        let Some(refused) = batch.refusal.take() else {
            return Ok(batch);
        };
        let until = refused.until.map(|until| match until > at {
            true => until,
            false => Timestamp(at.0 + TURNED_AWAY_FOR_MS),
        });
        let refusal = UsageRefusal {
            account,
            model: refused.model,
            at,
            reason: refused.reason,
            until,
        };
        routing.record_refusal(refusal).await;
        self.take_until_end(&mut batch).await?;
        if !self.has_only_own_turn(&batch) {
            let is_end = |event: &Event| is_end_without_usage(event) || is_end_by_us(event);
            leave_ends_out(&mut batch, is_end);
        }

        Ok(batch)
    }

    /// Whether the agent started the turn of `batch` by itself and no prompt waits, so that
    /// nothing goes on elsewhere.
    fn has_only_own_turn(&self, batch: &Batch) -> bool {
        let is_own = match &self.state.turn {
            Some(turn) => turn.prompts.is_empty(),
            None => {
                let mut events = batch.events.iter();
                events.any(|event| matches!(event, Event::TurnStarted(_)))
            }
        };
        is_own && self.state.queue.is_empty() && self.state.interrupted.is_none()
    }

    /// Has the router choose something else for the chats that would use the same login.
    async fn report_refused_model(&mut self) {
        let Ok(Some(started)) = self.last_start().await else {
            return;
        };
        let (Some(account), Some(model)) = (started.account, started.model) else {
            return;
        };
        let refused = RefusedModel {
            harness: started.harness,
            account,
            sandboxed: started.sandboxed,
            model,
            at: now(),
        };
        let network = self.network.clone();
        network.routing().record_refused_model(refused).await;
    }

    /// Whether the newest agent only failed because it did not offer the model of a route,
    /// which can have others.
    async fn may_try_another_model(&self) -> bool {
        let Ok(entries) = self.entries(FollowFrom::Start).await else {
            return false;
        };
        let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
        let mut events =
            events.filter(|event| matches!(event, Event::AgentExited(_) | Event::AgentStarting(_)));
        matches!(
            (events.next(), events.next()),
            (
                Some(Event::AgentExited(AgentExited {
                    cause: ExitCause::ModelNotOffered,
                    ..
                })),
                Some(Event::AgentStarting(AgentStarting {
                    account: Some(_),
                    model: Some(_),
                    ..
                })),
            )
        )
    }

    /// Whether a person wrote after the failure that the chat shows, and it has not failed
    /// again since.
    async fn has_message_since_failure(&self) -> bool {
        let Some(newest) = self.state.queue.last() else {
            return false;
        };
        let Ok(entries) = self.entries(FollowFrom::Start).await else {
            return false;
        };
        let later = entries.iter().filter(|it| it.position > newest.position);
        let mut events = later.filter_map(|entry| entry.read().ok()?);
        !events.any(|event| match event {
            Event::TurnEnded(_) => true,
            Event::AgentExited(exited) => !matches!(
                exited.cause,
                ExitCause::Stopped | ExitCause::Interrupted | ExitCause::SessionLost
            ),
            _ => false,
        })
    }

    /// Has a turn go on elsewhere after a step if its account is nearly full, or in a new
    /// session if its context is. A turn without a prompt cannot go on in another agent.
    async fn look_at_limits(&mut self) {
        let is_between_steps = self.state.open_requests.is_empty()
            && self.state.turn.as_ref().is_some_and(|turn| {
                !turn.prompts.is_empty() && turn.unfinished_tool_calls.is_empty()
            });
        if !is_between_steps || self.is_summing_up() {
            return;
        }

        let wanted = match self.wanted().await {
            Ok(wanted) => wanted,
            Err(error) => {
                eprintln!("The route of chat {} is not known: {error}", self.id);
                return;
            }
        };
        self.goes_on_at = self.network.after_this_step(&wanted);
        if self.goes_on_at.is_none()
            && self.network.may_use_route(&wanted)
            && let Some(agent) = &mut self.agent
            && agent.is_turn_nearly_full()
        {
            agent.hand_over(MoveReason::Compaction);
        }
    }

    async fn tell_agent(&mut self) {
        let started = match self.has_agent_here() {
            true => self.last_start().await.ok().flatten(),
            false => None,
        };
        let agent = started.as_ref().map(|started| (&self.state, started));
        self.network.routing().set_agent(self.id, agent);
    }

    /// How the newest agent was started, on whichever machine.
    async fn last_start(&mut self) -> runtime_log::Result<Option<AgentStarting>> {
        if self.started.is_none() && self.state.agent.is_some() {
            let entries = self.entries(FollowFrom::Start).await?;
            let newest = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
            self.is_route_new = false;
            for event in newest {
                match event {
                    Event::AgentStarting(starting) => {
                        self.started = Some(starting);
                        break;
                    }
                    Event::RouteChanged(_) => self.is_route_new = true,
                    _ => {}
                }
            }
        }

        Ok(self.started.clone())
    }

    async fn wanted(&mut self) -> runtime_log::Result<Wanted> {
        let only = self.network.only_machine(self.id, &self.state);
        Ok(Wanted {
            started: self.last_start().await?,
            is_running_here: self.agent.is_some(),
            is_route_new: self.is_route_new,
            not_to: self.failed_moves.keys().cloned().collect(),
            chat: self.id,
            group: self.state.group,
            route: self.state.route,
            agent: self.state.chosen_agent.clone(),
            only: only.ok().flatten(),
            has_policy: matches!(self.policy(), Ok(Some(_))),
            last_active: self.state.last_active,
        })
    }

    /// Does the next thing that needs no person: reaching the agent, starting
    /// one, or giving it a prompt.
    async fn advance(&mut self) {
        self.waits_for_check = false;
        if self.is_elsewhere() || self.network.right(self.id) == Right::Left {
            self.cloning = None;
        }

        if self.state.turn.is_some() {
            self.tries = 0;
            self.has_just_arrived = false;
        }

        if self.again_at.is_some_and(|at| at <= Instant::now()) {
            self.again_at = None;
            self.is_held = false;
        }

        if self.network.right(self.id) == Right::Left {
            if self.state.has_agent()
                && let Err(error) = self.end_agent_here(Turn::Ends).await
            {
                eprintln!("Chat {} still has an agent: {}", self.id, error.message);
            }

            return;
        }

        let is_held = self.is_held;
        if self.is_agent_out_of_reach() && self.network.machine().is_some() {
            self.connect().await;
            self.is_held |= is_held;
        }

        if self.is_held {
            return;
        }

        self.connect().await;
        while let Some(next) = self.goes_on_at.take() {
            let Placement { machine, choice } = next;
            let term = self.state.newest.term;
            let is_here = self.network.machine().as_ref() == Some(&machine);
            if !is_here && let Err(error) = self.folder_copying(term).check().await {
                self.remember_failed_move(machine, error);
                self.look_at_limits().await;
                continue;
            }

            let reason = MoveReason::UsageLimit;
            if self.ask_for_summary(Some(&machine), &choice, reason).await {
                return;
            }

            let may_resume = self.may_resume(Some(&machine), &choice).await;
            self.end_agent(Turn::GoesOn { may_resume }).await;
            self.goes_on_at = None;
        }

        if self.is_summing_up() {
            return;
        }

        if self.has_outdated_agent().await {
            self.stop_idle_agent().await;
        }

        let policy = self.policy();
        if policy.is_ok() || !self.has_work() {
            self.no_policy_since = None;
        }

        let is_being_added = self.was_free
            && !self.is_in_ledger
            && matches!(self.network.right(self.id), Right::NotOwned { .. });
        let is_taken = self.state.is_starting() || self.pending_prompt().is_some();
        let waits_for_policy = !self.is_held && is_being_added && self.has_work() && !is_taken;
        if waits_for_policy && let Err(error) = policy {
            if let Err(error) = self.wait_for_policy(error).await {
                self.lose_contact(error).await;
            }

            return;
        }

        if self.is_held || !self.may_start || self.follow_place().await {
            return;
        }

        if self.shorten(false) || !self.has_work() {
            return;
        }

        if let Err(error) = self.begin_work().await {
            self.lose_contact(error).await;
        }
    }

    async fn begin_work(&mut self) -> Result<()> {
        let is_cloning = self.cloning.is_some();
        if self.state.is_starting() || self.pending_prompt().is_some() || is_cloning {
            return Ok(());
        }

        if self.is_stop_due().await? {
            let stopped: Event = match (&self.state.interrupted, self.state.queue.first()) {
                (None, Some(first)) => PromptWithdrawn {
                    prompt: first.prompt,
                    by: WithdrawnBy::Person,
                }
                .into(),
                _ => TurnEnded {
                    outcome: TurnOutcome::Stopped,
                    tokens: None,
                }
                .into(),
            };
            self.append(vec![stopped], None).await?;
            if !self.has_work() {
                return Ok(());
            }
        }

        if let Err(error) = self.policy() {
            return self.wait_for_policy(error).await;
        }

        if self.state.route.is_none()
            && let Some(route) = self.network.default_route(self.state.group)
        {
            self.last_start().await?;
            let kept = RouteChanged {
                route: Some(route),
                agent: self.state.chosen_agent.clone(),
            };
            self.append(vec![kept.into()], None).await?;
        }

        self.forget_old_failed_moves();
        let (choice, moved) = loop {
            let wanted = self.wanted().await?;
            let next = self.network.next_turn(&wanted);
            let next = next.unwrap_or_else(|error| Next::Nowhere {
                until: None,
                detail: error.message,
            });
            match next {
                Next::NotKnown => {
                    self.waits_for_check = true;
                    return Ok(());
                }
                Next::OwnLogin => break (None, None),
                Next::Here { choice, moved } => break (Some(choice), moved),
                Next::Nowhere { until, detail } => {
                    let failed = self.failed_moves.values();
                    let mut reasons: Vec<_> = failed.map(|it| format!("{}.", it.reason)).collect();
                    reasons.sort();
                    reasons.dedup();
                    reasons.push(detail);
                    return self.pause(until, reasons.join(" ")).await;
                }
                Next::ChosenMachine(machine) => {
                    let reason = MoveReason::Requested;
                    if self.moves_if_it_may(machine, reason) {
                        return Ok(());
                    }
                }
                Next::Elsewhere { to, reason } => {
                    let Placement { machine, choice } = to;
                    if self.ask_for_summary(Some(&machine), &choice, reason).await {
                        return Ok(());
                    }

                    if self.moves_if_it_may(machine, reason) {
                        return Ok(());
                    }
                }
            }
        };
        let policy = match self.policy() {
            Ok(policy) => policy,
            Err(error) => return self.wait_for_policy(error).await,
        };
        if let Some(policy) = &policy {
            let folder = &self.state.folder;
            let unusable = self.setup.unusable_policy(self.id, folder, policy);
            if let Some(detail) = unusable.await {
                return self.pause(None, detail).await;
            }
        }

        let repository = self.state.repository.clone();
        if let Some(repository) = repository.filter(|_| !self.state.is_cloned) {
            return match self.network.may_clone(self.state.group, &repository) {
                Ok(name) => match self.setup.git_for_clone(&self.network, self.id).await {
                    Ok((git, pass)) => {
                        self.cloning = Some(Cloning::begin(WantedClone {
                            name,
                            address: repository.address,
                            environment: git.environment,
                            pass,
                            folder: self.setup.throwaway_folder(self.id),
                            workshop: self.setup.clone_folder(self.id),
                        }));
                        Ok(())
                    }
                    Err(error) => {
                        let detail = format!("Git could not clone {name}. {error:#}.");
                        self.pause_clone(detail).await
                    }
                },
                Err(error) => self.pause_clone(error.message).await,
            };
        }

        if let ChatFolder::Chosen(folder) = self.state.folder.clone() {
            let looked_at = PathBuf::from(&folder);
            let is_there = blocking(move || looked_at.is_dir()).await;
            if !is_there {
                self.end_agent(Turn::Ends).await;
                if self.state.has_agent() || self.is_held {
                    return Ok(());
                }

                let detail = format!(
                    "The folder {folder} no longer exists. Restore it, then send any message to continue."
                );
                return self.pause(None, detail).await;
            }
        }

        let app_inputs = match &self.state.inputs {
            Some(given) => {
                let term = self.state.newest.term;
                self.network.app_inputs(self.id, term, given).await
            }
            None => Ok(AppInputs::default()),
        };
        if self.agent.is_some() {
            let is_right_agent = match (&choice, &self.last_start().await?) {
                (Some(choice), Some(started)) => is_started_as(started, choice),
                (None, Some(started)) => {
                    let wanted = self.choice();
                    started.account.is_none()
                        && started.harness == wanted.harness
                        && started.model == wanted.model
                }
                (_, None) => false,
            };
            let lacks_tools = self.wants_tools() && !self.has_tools();
            let has_newest_inputs = match &app_inputs {
                Ok(newest) => newest.digest()? == self.setup.given(self.id).await?.app_inputs,
                Err(_) => true,
            };
            if is_right_agent && !lacks_tools && has_newest_inputs {
                return self.prompt_agent().await;
            }

            let here = self.network.machine();
            if let Some(choice) = &choice
                && self
                    .ask_for_summary(
                        here.as_ref(),
                        choice,
                        moved.unwrap_or(MoveReason::Requested),
                    )
                    .await
            {
                return Ok(());
            }

            self.end_agent(Turn::Ends).await;
            if self.state.has_agent() || self.is_held {
                return Ok(());
            }
        }

        let harness = match &choice {
            Some(choice) => choice.harness.clone(),
            None => self.choice().harness,
        };
        let settings = self.network.settings().unwrap_or_default();
        let harness = Harness::from_id(&harness);
        if let Some(sentences) = harness.and_then(|harness| cannot_start(&settings, harness)) {
            let detail = format!("This chat's agent cannot start here. {sentences}.");
            return self.pause(None, detail).await;
        }

        match app_inputs {
            Ok(app_inputs) => self.start_agent(choice, moved, policy, app_inputs).await,
            Err(error) => {
                let detail = format!(
                    "What an app gives this chat's agent cannot be read. {}. Send any message to try again.",
                    error.message.trim_end_matches('.')
                );
                self.pause(None, detail).await
            }
        }
    }

    /// Begins to move the chat, or remembers why it may not.
    fn moves_if_it_may(&mut self, machine: MachineId, reason: MoveReason) -> bool {
        let begun = self.begin_move(machine.clone(), reason, false);
        if let Err(error) = begun {
            self.remember_failed_move(machine, error);
            return false;
        }

        true
    }

    /// Whether the next agent can have the session of the newest one. Also `true` if it is not
    /// known how that one was started.
    async fn may_resume(&mut self, machine: Option<&MachineId>, next: &RouteChoice) -> bool {
        let Ok(Some(started)) = self.last_start().await else {
            return true;
        };
        let stays = started.machine.as_ref() == machine && started.account == Some(next.account);
        let can_move = Harness::from_id(&next.harness).is_some_and(Harness::can_move_sessions);
        started.harness == next.harness && (stays || can_move)
    }

    /// Has the running agent sum the chat up if the next one cannot resume its session. A
    /// turn is cut short and goes on there. It ends once a batch says what came of the
    /// summary.
    async fn ask_for_summary(
        &mut self,
        machine: Option<&MachineId>,
        next: &RouteChoice,
        reason: MoveReason,
    ) -> bool {
        let may_resume = self.may_resume(machine, next).await;
        let Some(agent) = self.agent.as_mut().filter(|_| !may_resume) else {
            return false;
        };
        if self.network.summary_by() == SummaryBy::NextModel {
            return false;
        }

        if self.state.turn.is_some() {
            agent.hand_over(reason);
        } else {
            agent.summarise(reason);
        }

        true
    }

    /// Has the agent of a chat that became too long sum it up, so that it goes on in a new
    /// session. Only between two turns, while nobody waits for the agent.
    fn shorten(&mut self, is_left_idle: bool) -> bool {
        let is_between_turns = self.state.turn.is_none()
            && self.state.interrupted.is_none()
            && self.state.paused.is_none()
            && self.state.open_requests.is_empty()
            && self.unconfirmed.is_empty()
            && self.pending_prompt().is_none();
        let Some(agent) = self.agent.as_mut().filter(|_| is_between_turns) else {
            return false;
        };
        if !agent.is_shortening_due(is_left_idle) {
            return false;
        }

        agent.summarise(MoveReason::Compaction);
        true
    }

    /// Says why the chat has no policy to run with. One that is only not known yet gets a
    /// moment first.
    async fn wait_for_policy(&mut self, error: CommandError) -> Result<()> {
        if error.reason != ErrorReason::Unavailable {
            return self.pause(None, error.message).await;
        }

        let since = *self.no_policy_since.get_or_insert_with(Instant::now);
        if since.elapsed() < POLICY_KNOWN_WITHIN {
            return Ok(());
        }

        let reason = self.not_recorded.clone().unwrap_or(error);
        self.pause(None, reason.message).await
    }

    /// Says why waiting work cannot run, unless the log says so already.
    async fn pause(&mut self, until: Option<Timestamp>, detail: String) -> Result<()> {
        let paused = ChatPaused {
            until,
            detail,
            clone_failed: false,
        };
        if self.state.paused.as_ref() != Some(&paused) {
            self.append(vec![paused.into()], None).await?;
        }

        Ok(())
    }

    /// Has the messages wait until a person has the repository cloned again.
    async fn pause_clone(&mut self, detail: String) -> Result<()> {
        let paused = ChatPaused {
            until: None,
            detail,
            clone_failed: true,
        };
        self.append(vec![paused.into()], None).await?;
        Ok(())
    }

    /// What the next message waits for, if neither the log nor the status says so.
    fn waits_for(&self) -> Option<WaitsFor> {
        let right = self.network.right(self.id);
        let is_tried_again = self.is_held && self.again_at.is_some();
        let has_ended_badly = matches!(self.state.status(), Status::Paused | Status::Failed);
        let is_said =
            (has_ended_badly && !is_tried_again) || right == Right::Left || self.is_elsewhere();
        if is_said || !self.has_work() {
            None
        } else if self.is_held {
            Some(WaitsFor::AgentToWork)
        } else if !self.may_start && matches!(right, Right::Owned { .. }) {
            Some(WaitsFor::ControlPlane)
        } else if !self.may_start {
            Some(WaitsFor::Ledger)
        } else if self.is_summing_up() {
            Some(WaitsFor::Summary)
        } else if self.pending_prompt().is_some() {
            Some(WaitsFor::Agent)
        } else {
            self.waits_for_check.then_some(WaitsFor::Check)
        }
    }

    /// Finds out why the next message has not started, once that has taken a while.
    fn look_at_wait(&mut self) {
        let waiting = self.waiting.take();
        self.waiting = self.waits_for().map(|waits_for| {
            let same = waiting.filter(|it| it.waits_for == waits_for);
            same.unwrap_or_else(|| Waiting {
                waits_for,
                since: Instant::now(),
                text: None,
            })
        });
        let untold = self.waiting.as_ref().filter(|it| it.text.is_none());
        let due = untold.filter(|it| it.since.elapsed() >= SAYS_WHY_AFTER);
        let Some(waits_for) = due.map(|it| it.waits_for) else {
            return;
        };
        let (cause, text) = self.describe_wait(waits_for);
        eprintln!("Chat {} has a message that waits: {cause}", self.id);
        if let Some(waiting) = &mut self.waiting {
            waiting.text = Some(text);
        }
    }

    /// Tells those who follow the chat, on every machine, what its log does not say.
    fn tell_news(&self) {
        let right = self.network.right(self.id);
        if self.may_write(right) || right == Right::Left {
            let progress = self.progress();
            let waits_for = self.waiting.as_ref().and_then(|it| it.text.clone());
            let waits_for = waits_for.or_else(|| self.why_not_moved());
            self.tell(waits_for.filter(|_| progress.is_none()), progress);
        }
    }

    fn tell(&self, waits_for: Option<String>, progress: Option<ChatProgress>) {
        let news = News {
            term: self.state.newest.term,
            waits_for,
            progress,
        };
        self.network.news().tell(self.id, news);
    }

    fn progress(&self) -> Option<ChatProgress> {
        if let Some(moving) = &self.moving {
            return Some(moving.progress(&self.network));
        }

        if let Some(cloning) = &self.cloning {
            let (does, percent) = match cloning.stage() {
                Stage::Receiving(percent) => ("Cloning", percent),
                Stage::Unpacking => ("Unpacking", None),
            };
            return Some(ChatProgress {
                percent,
                ..progress(format!("{does} {}", cloning.name()), None)
            });
        }

        let summing_up_for = self.agent.as_ref().and_then(Agent::summing_up_for);
        if let Some(reason) = summing_up_for {
            let text = match reason {
                MoveReason::Compaction => "Shortening the chat".to_owned(),
                _ => {
                    let agent = self.state.agent.as_ref();
                    let harness = agent.and_then(|agent| Harness::from_id(&agent.harness));
                    let name = harness.map_or("The agent", Harness::name);
                    format!("{name} is summing up the chat")
                }
            };
            return Some(progress(text, None));
        }

        let is_starting = self.has_just_arrived && self.may_start && !self.is_held;
        let is_paused = matches!(self.state.status(), Status::Paused | Status::Failed);
        if !is_starting || is_paused || !self.has_work() {
            return None;
        }

        let agent = self.state.agent.as_ref().filter(|_| self.state.has_agent());
        let harness = agent.and_then(|agent| Harness::from_id(&agent.harness));
        let name = harness.map_or("the agent", Harness::name);
        Some(progress(format!("Starting {name}"), None))
    }

    /// Why a chat without a message is not on the machine that a person chose for it.
    fn why_not_moved(&self) -> Option<String> {
        let only = self.network.only_machine(self.id, &self.state).ok()?;
        let to = only.filter(|_| !self.has_work())?;
        let failed = self.failed_moves.get(&to)?;
        Some(format!(
            "This chat has not moved to {}. {}. It is tried again by itself.",
            self.network.name_of(&to),
            failed.reason.trim_end_matches('.')
        ))
    }

    /// For the server's log, and for a person to read.
    fn describe_wait(&self, waits_for: WaitsFor) -> (&'static str, String) {
        match waits_for {
            WaitsFor::AgentToWork => (
                "its agent failed",
                self.held_for.clone().unwrap_or_else(|| {
                    "This chat's agent could not go on. Send any message to try again.".to_owned()
                }),
            ),
            WaitsFor::ControlPlane => (
                "the control plane does not answer",
                "This machine cannot reach the network's control plane, so it may not start this chat's agent. The chat goes on by itself once the control plane is back.".to_owned(),
            ),
            WaitsFor::Ledger => (
                "the control plane has not recorded it",
                match &self.not_recorded {
                    Some(error) => error.message.clone(),
                    None => "This chat is still being added to the network. It goes on by itself once the control plane answers.".to_owned(),
                },
            ),
            WaitsFor::Summary => (
                "its agent sums it up",
                "The agent is summing this chat up first. The message starts by itself after that.".to_owned(),
            ),
            WaitsFor::Agent => (
                "its agent has not accepted it",
                "The agent has the message and does not answer. Take the message back to stop the agent, then send it again.".to_owned(),
            ),
            WaitsFor::Check => (
                "an agent or login of its route is being checked",
                "Mycelium Runtime is checking an agent or login of this chat's route. The message starts by itself after that, within 2 minutes.".to_owned(),
            ),
        }
    }

    /// When a chat that cannot run may go on by itself, or has to say why it does not.
    fn try_again_at(&self) -> Option<Instant> {
        let paused_until = self.state.paused.as_ref().and_then(|it| it.until);
        let left = paused_until.and_then(|until| until.0.checked_sub(now().0));
        let usage_is_back = left.map(|left| Instant::now() + Duration::from_millis(left));
        let moves = self.failed_moves.values().map(|failed| failed.again_at);
        let policy_is_late = self
            .no_policy_since
            .map(|since| since + POLICY_KNOWN_WITHIN);
        let desktop = self.desktop.as_ref();
        let desktop_ends = desktop.and_then(|desktop| desktop.access.ends_at(&self.network));
        let untold = self.waiting.as_ref().filter(|it| it.text.is_none());
        let wait_is_due = untold.map(|it| it.since + SAYS_WHY_AFTER);
        let again_at = self.again_at.filter(|_| self.is_held);
        let once = [
            usage_is_back,
            policy_is_late,
            desktop_ends,
            wait_is_due,
            again_at,
        ];
        let ahead = once.into_iter().flatten().chain(moves);
        ahead.filter(|moment| *moment > Instant::now()).min()
    }

    fn remember_failed_move(&mut self, machine: MachineId, error: CommandError) {
        let failed = FailedMove {
            again_at: Instant::now() + MOVE_AGAIN_AFTER,
            reason: error.message,
        };
        self.failed_moves.insert(machine, failed);
    }

    fn forget_old_failed_moves(&mut self) {
        let now = Instant::now();
        self.failed_moves.retain(|_, failed| failed.again_at > now);
    }

    /// Whether an agent that has no turn runs with another policy than the chat has or
    /// without what this machine can enforce now, for a route that the chat may no longer
    /// use, with tools that changed and that it does not read again, or without the proxy for
    /// Git servers, or on a machine that the group stopped allowing. While the control plane has not said which policy applies, the agent stays.
    async fn has_outdated_agent(&mut self) -> bool {
        let is_starting = self.state.is_starting();
        let is_busy = is_starting || self.state.turn.is_some() || self.pending_prompt().is_some();
        if self.agent.is_none() || is_busy {
            return false;
        }

        if self.network.is_unticked(self.state.group) {
            return true;
        }

        if let Ok(wanted) = self.wanted().await
            && !self.network.may_use_route(&wanted)
        {
            return true;
        }

        if !self.may_see_login_for_a_turn && self.sees_its_login().await {
            return true;
        }

        if self.has_outdated_tools && !self.rereads_tools().await {
            return true;
        }

        if self.setup.misses_git_proxy(&self.network, self.id).await {
            return true;
        }

        let (network, group) = (&self.network, self.state.group);
        if self.setup.misses_bao(network, self.id, group).await {
            return true;
        }

        let policy = match self.policy() {
            Ok(policy) => policy,
            Err(error) => return error.reason != ErrorReason::Unavailable,
        };
        if policy.is_none()
            && let Ok(given) = self.setup.given(self.id).await
            && given.web_search != self.may_search_web(None)
        {
            return true;
        }

        let sandbox = &self.setup.sandbox;
        sandbox.has_other_policy(self.id, policy.as_ref()).await
    }

    async fn rereads_tools(&mut self) -> bool {
        let Ok(Some(started)) = self.last_start().await else {
            return true;
        };
        let harness = Harness::from_id(&started.harness);
        harness.is_none_or(Harness::rereads_tools)
    }

    /// A chat without a sandbox can still turn web search off, because the harness does it.
    fn may_search_web(&self, policy: Option<&ChatPolicy>) -> bool {
        match policy {
            Some(policy) => policy.web_search,
            None => self.state.limits.web_search != Some(false),
        }
    }

    /// Whether an earlier version started the agent in a folder with its account's login and
    /// the sessions of other chats.
    async fn sees_its_login(&mut self) -> bool {
        let Ok(Some(started)) = self.last_start().await else {
            return false;
        };
        let (harness, account) = (&started.harness, started.account);
        let earlier = self.setup.earlier_login_folder(harness, account);
        started.sandboxed
            && earlier != self.setup.sandboxed_login_folder(harness, account)
            && self.used_login(harness).await == Some(earlier)
    }

    /// Whether the agent runs with nothing to do and nobody to wait for.
    fn is_idle(&self) -> bool {
        self.agent.is_some()
            && match self.state.status() {
                Status::Idle | Status::Failed => !self.has_work(),
                Status::Paused => true,
                _ => false,
            }
            && self.unconfirmed.is_empty()
    }

    /// Messages that wait for a person to have the repository cloned again are no work yet.
    fn has_work(&self) -> bool {
        let has_next = self.state.interrupted.is_some() || !self.state.queue.is_empty();
        let has_no_clone = self.state.paused.as_ref().is_some_and(|it| it.clone_failed);
        self.state.turn.is_none() && has_next && !has_no_clone
    }

    /// Fails while the log says an agent is running that cannot be reached: what
    /// it did in the meantime is not known.
    async fn reach_agent(&mut self) -> Result<(), CommandError> {
        self.connect().await;
        if self.agent.is_none() && self.state.has_agent() {
            return Err(unreachable_agent());
        }

        Ok(())
    }

    /// Reaches the agent the log says is running, or records that it is gone.
    async fn connect(&mut self) {
        let right = self.network.right(self.id);
        let is_older_than_place = matches!(right, Right::NotOwned { .. })
            && !self.is_in_ledger
            && self.is_agent_out_of_reach();
        let runs_here = self.may_write(right) || is_older_than_place;
        if self.agent.is_some() || !self.state.has_agent() || !runs_here {
            return;
        }

        if let Err(error) = self.try_connect().await {
            self.lose_contact(error).await;
        }
    }

    async fn try_connect(&mut self) -> Result<()> {
        let started = self
            .state
            .agent
            .clone()
            .context("the log has no agent to reconnect to")?;
        let choice = AgentChoice {
            harness: started.harness,
            model: started.model,
        };
        let wanted = self.wanted().await?;
        let effort = self.network.choice_of(&wanted).and_then(|it| it.effort);
        let login = self.used_login(&choice.harness).await;
        let mut entries = self.entries(FollowFrom::Start).await?;
        let start = entries
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, entry)| match entry.read() {
                Ok(Some(Event::AgentStarting(starting))) => Some((at, starting.account)),
                _ => None,
            });
        let (start, account) = start.context("the log does not say how the agent was started")?;
        entries.truncate(start);
        let given = self.setup.given(self.id).await?;
        let mut spec = self
            .spec(
                choice,
                effort,
                login,
                started.folder,
                &entries,
                AgentIs::Running,
                given.instructions,
            )
            .await?;
        let environment = self.setup.sandbox.environment_in_use(self.id).await;
        spec.environment = match (environment, &self.state.inputs) {
            (Some(environment), _) => environment,
            (None, Some(inputs)) => {
                let term = self.state.newest.term;
                let inputs = self.network.app_inputs(self.id, term, inputs).await;
                inputs.unwrap_or_default().environment
            }
            (None, None) => BTreeMap::new(),
        };

        spec.provider = self.setup.provider(self.id).await?;
        spec.only_free_models = account.is_some_and(|it| self.network.is_free(it));
        let policy = self.setup.sandbox.policy_in_use(self.id).await;
        let sandboxed = policy.is_some();
        spec.web_search = policy.map_or(given.web_search, |policy| policy.allows_web_search());
        let (log, id) = (self.log.clone(), self.id);
        let bookmark = blocking(move || log.bookmark(id)).await?;
        self.agent = self
            .setup
            .agents
            .reconnect(self.id, spec.clone(), bookmark.as_ref())
            .await?;
        self.deadline = Stops::NotKnown;
        self.follow_right();
        if self.agent.is_some() {
            let (setup, id, harness) = (self.setup.clone(), self.id, spec.harness);
            let login =
                blocking(move || setup.login_outside(id, &HarnessId::new(harness.id()), account));
            let login = login.await.filter(|_| harness.can_hide_login());
            self.login_outside =
                login.map(|login| KeptLogin::new(self.setup.clone(), harness, login));
            let entries = self.entries(FollowFrom::Start).await?;
            let mut tools = self.listen_for_tools(&spec).await?;
            if sandboxed && tools.as_ref().is_some_and(|port| port.is_new) {
                eprintln!(
                    "The agent of chat {} gets its tools back when it starts again, because another program took their port",
                    self.id
                );
                tools = None;
                self.forget_tools().await;
            }

            self.listen_to_agent(&spec, sandboxed, tools, &entries)
                .await?;
        }

        let is_stopping = self.is_stop_due().await?;
        match &mut self.agent {
            Some(agent) if is_stopping => agent.stop(),
            Some(_) => {}
            None => {
                let gone = AgentExited {
                    cause: ExitCause::Interrupted,
                    detail: "The agent was gone when Mycelium Runtime looked for it".to_owned(),
                };
                self.stop_listening().await;
                match self.append(vec![gone.clone().into()], None).await {
                    Err(runtime_log::Error::OlderTerm { .. }) => {
                        self.append_late(vec![gone.into()], None).await?;
                    }
                    saved => saved?,
                }
            }
        }

        Ok(())
    }

    /// `routed` is what the router chose, and `moved` why it differs from the
    /// last turn's. Without it the harness uses the login it has.
    async fn start_agent(
        &mut self,
        routed: Option<RouteChoice>,
        moved: Option<MoveReason>,
        policy: Option<ChatPolicy>,
        app_inputs: AppInputs,
    ) -> Result<()> {
        let may_run = self.network.may_run(
            self.state.group,
            self.state.route,
            self.state.chosen_agent.as_ref(),
        );
        may_run.map_err(|error| anyhow!(error.message))?;
        let only = self.network.only_machine(self.id, &self.state);
        let only = only.map_err(|error| anyhow!(error.message))?;
        if only.is_some() && only != self.network.machine() {
            bail!("another machine was chosen for this chat");
        }

        let (choice, account, effort) = match routed {
            Some(routed) => {
                let choice = AgentChoice {
                    harness: routed.harness,
                    model: Some(routed.model),
                };
                (choice, Some(routed.account), routed.effort)
            }
            None => (self.choice(), None, None),
        };
        let folder = match &self.state.folder {
            ChatFolder::Chosen(folder) => folder.clone(),
            ChatFolder::Throwaway => self
                .setup
                .throwaway_folder(self.id)
                .into_os_string()
                .into_string()
                .map_err(|_| anyhow!("the data folder's path is not valid text"))?,
        };
        let entries = self.entries(FollowFrom::Start).await?;
        let routing = self.network.routing();
        let sandboxed = policy.is_some();
        let only_free_models = account.is_some_and(|it| self.network.is_free(it));
        let api_account =
            account.and_then(|account| Some((account, self.network.api_formats(account)?)));
        let needs_no_login = only_free_models || api_account.is_some();
        let mut hidden_login = None;
        let mut shared_login = None;
        let mut place = None;
        let mut is_login_in_reach = false;
        let login = if sandboxed {
            let of_account = self.setup.sandboxed_login_folder(&choice.harness, account);
            let harness = Harness::from_id(&choice.harness);
            if let Some(harness) = harness.filter(|_| !needs_no_login) {
                let (log, me) = (self.log.clone(), self.network.machine());
                let again = IfNotMoved::TryAgain;
                let placed = place_login(&self.setup, log, me, harness, account, again);
                match placed.await {
                    Ok(found) => place = Some(found),
                    Err(error) => {
                        let detail = format!(
                            "The login of this chat's account could not be taken over from an earlier version of Mycelium Runtime: {error:#}. Send any message to try again."
                        );
                        return self.pause(None, detail).await;
                    }
                }
            }

            is_login_in_reach = place.as_ref().is_some_and(|it| it.folder != of_account);
            let harness = harness.filter(|_| !is_login_in_reach);
            let can_hide_login = harness.is_some_and(Harness::can_hide_login);
            shared_login = harness.and_then(|it| Setup::shared_login(it, &of_account));
            shared_login = shared_login.filter(|_| !needs_no_login);
            let login = if needs_no_login || can_hide_login || shared_login.is_some() {
                hidden_login = (!needs_no_login && can_hide_login).then_some(of_account);
                self.setup
                    .own_harness_folder(self.id, &choice.harness, only_free_models)
            } else {
                place.as_ref().map_or(of_account, |it| it.folder.clone())
            };
            let (own, shared) = (login.clone(), shared_login.clone());
            blocking(move || {
                make_private(&own)?;
                if let Some(shared) = shared {
                    make_private_again(&shared)?;
                    forget_account(&own)?;
                }

                anyhow::Ok(())
            })
            .await?;
            Some(login)
        } else {
            account
                .filter(|account| {
                    only_free_models || routing.has_login_folder(&choice.harness, *account)
                })
                .map(|account| self.setup.login_folder(account))
        };
        let provider = self
            .setup
            .choose_provider(self.id, &choice.harness, api_account);
        let provider = provider.await?;
        let instructions = self.network.instructions(self.state.group);
        let instructions = instructions.map_err(|error| anyhow!(error.message))?;
        let all = instructions
            .into_iter()
            .chain(app_inputs.instructions.clone());
        let all: Vec<_> = all.collect();
        let earlier = self.setup.given(self.id).await.unwrap_or_default();
        let is_opencode = Harness::from_id(&choice.harness) == Some(Harness::OpenCode);
        let given = Given {
            instructions: (!all.is_empty()).then(|| all.join("\n\n")),
            app_inputs: app_inputs.digest()?,
            web_search: self.may_search_web(policy.as_ref()),
            sandboxed: policy.is_some(),
            folder: Some(folder.clone()),
            knows_folder_settings: earlier.knows_folder_settings || is_opencode,
        };
        let mut spec = self
            .spec(
                choice.clone(),
                effort,
                login.clone(),
                folder.clone(),
                &entries,
                AgentIs::NotStarted { sandboxed },
                given.instructions.clone(),
            )
            .await?;
        spec.provider = provider;
        spec.web_search = given.web_search;
        spec.environment = app_inputs.environment;
        spec.only_free_models = only_free_models;
        spec.hidden_login = hidden_login.clone();
        spec.shared_login = shared_login;
        let harness = spec.harness;
        let was_shortened = self.is_shortened().await?;
        let shortened = was_shortened.then_some(MoveReason::Compaction);
        let starting = AgentStarting {
            machine: self.network.machine(),
            account,
            moved: reason_of_move(&entries).or(moved).or(shortened),
            harness: choice.harness.clone(),
            model: choice.model,
            folder,
            sandboxed,
        };
        self.remember_login(&choice.harness, login).await?;
        self.remember_given(&given).await?;
        let mut events = vec![starting.clone().into()];
        if matches!(spec.start, Start::Summarised { .. }) {
            events.extend(images_left_out(earlier_images(&entries).left_out));
        }

        let mut missing = Vec::new();
        if let Some(policy) = &policy {
            let closed = self.setup.closed_git_folder(&self.state.folder, policy);
            let closed = closed.await;
            events.extend(closed.and_then(|git| git_out_of_reach(&git, &entries)));
            let refusals = self.setup.sandbox.check_machine().await;
            missing = refusals.of(policy).into_sentences();
            if is_login_in_reach {
                missing.push(login_in_reach(harness).to_owned());
            }

            let routing = self.network.routing();
            routing.tell_sandbox_gaps(refusals.into_sentences());
        }

        let had_opencode = || {
            let mut events = entries.iter().filter_map(|entry| entry.read().ok()?);
            events.any(
                |event| matches!(event, Event::AgentStarting(it) if it.harness == starting.harness),
            )
        };
        if is_opencode && !earlier.knows_folder_settings && had_opencode() {
            let spec = spec.clone();
            let leaves_out = blocking(move || spec.ignores_folder_settings()).await;
            if leaves_out {
                let detail = FOLDER_SETTINGS_LEFT_OUT.to_owned();
                events.push(NotEnforced { detail }.into());
            }
        }

        let left_out = self.network.harness_settings(harness).left_out;
        missing.extend(left_out.into_iter().map(|sentence| format!("{sentence}.")));
        if self.network.default_bao(self.state.group).is_some() && find_on_path("bao").is_none() {
            missing.push(NO_BAO.to_owned());
        }

        events.extend(not_enforced(&missing, &entries));
        self.append(events, None).await?;
        drop(place);
        self.started = Some(starting);
        self.may_see_login_for_a_turn = is_login_in_reach;
        self.is_route_new = false;
        self.is_agent_elsewhere = false;
        let error = match self.launch(spec, policy, &entries).await {
            Ok(agent) => {
                self.agent = Some(agent);
                self.has_outdated_tools = false;
                self.login_outside =
                    hidden_login.map(|login| KeptLogin::new(self.setup.clone(), harness, login));
                return Ok(());
            }
            Err(error) => error,
        };
        self.follow_right();
        let lost_right = !self.may_start;
        let cause = match error.downcast_ref() {
            Some(StartError::Attach(_) | StartError::Disconnected(_)) => return Err(error),
            _ if lost_right => ExitCause::Interrupted,
            Some(StartError::ProgramMissing(_)) => ExitCause::NotInstalled,
            _ => ExitCause::Crashed,
        };
        let detail = format!("{error:#}");
        self.stop_listening().await;
        self.append(vec![AgentExited { cause, detail }.into()], None)
            .await?;
        if lost_right {
            return Ok(());
        }

        Err(error)
    }

    /// Starts an agent, or picks up one that a failed start left unread.
    async fn launch(
        &mut self,
        mut spec: Spec,
        policy: Option<ChatPolicy>,
        entries: &[Entry],
    ) -> Result<Agent> {
        let (log, id) = (self.log.clone(), self.id);
        let throwaway_folder = match self.state.folder {
            ChatFolder::Throwaway => Some(self.setup.throwaway_folder(id)),
            ChatFolder::Chosen(_) => None,
        };
        let bookmark = blocking(move || {
            if let Some(folder) = throwaway_folder {
                fs::create_dir_all(folder).context("the chat's folder could not be created")?;
            }

            anyhow::Ok(log.bookmark(id)?)
        })
        .await?;
        if bookmark.is_some() {
            let agents = &self.setup.agents;
            let earlier = agents.reconnect(id, spec.clone(), bookmark.as_ref());
            if let Some(unread) = earlier.await? {
                return Ok(unread);
            }
        }

        let git = self
            .setup
            .git_for_agent(&self.network, id, self.state.group, policy.is_none());
        let git = git.await?;
        spec.git = git.environment;
        let tools = self.listen_for_tools(&spec).await?;
        let sandboxed = policy.is_some();
        if let Some(policy) = policy {
            let needs_proxy = spec.provider.is_some()
                || !self.network.git_servers().is_empty()
                || spec.git.contains_key("BAO_ADDR");
            let proxy = match needs_proxy {
                true => Some(self.setup.proxy.port().await?),
                false => None,
            };
            let sandbox = &self.setup.sandbox;
            let opened = tools.as_ref().map(|it| (self.setup.attach(id), it.number));
            let prepared = sandbox.prepare(id, &mut spec, &policy, proxy, opened, git.folder);
            prepared.await?;
            prepare_placeholders(&self.setup, &spec).await?;
        } else {
            self.setup.sandbox.clean(id).await;
        }

        let mut hidden = spec.environment.clone();
        hidden.extend(spec.git.clone());
        self.setup.sandbox.keep_environment(id, &hidden).await?;

        self.listen_to_agent(&spec, sandboxed, tools, entries)
            .await?;

        self.follow_right();
        let (stops, deadline) = match self.network.right(id) {
            _ if !self.may_start => bail!("this machine may not run the chat at the moment"),
            Right::Owned {
                stops: Stops::At(deadline),
                ..
            } => (Stops::At(deadline), Some(deadline)),
            _ => (Stops::Never, None),
        };
        self.deadline = stops;
        Ok(self.setup.agents.start(id, spec, deadline).await?)
    }

    async fn prompt_agent(&mut self) -> Result<()> {
        self.may_see_login_for_a_turn = false;
        if let Some(interrupted) = self.state.interrupted.clone() {
            return self.continue_turn(interrupted).await;
        }

        let Some(first) = self.state.queue.first().cloned() else {
            return Ok(());
        };
        let entry = self.entry(first.position).await?;
        let Some(Event::PromptQueued(queued)) =
            entry.map(|entry| entry.read()).transpose()?.flatten()
        else {
            return Err(anyhow!("prompt {} is missing from the log", first.prompt));
        };
        self.setup.provider(self.id).await?;
        if let Some(agent) = &mut self.agent {
            agent.prompt(queued.prompt, &queued.content);
        }

        Ok(())
    }

    /// Has a new agent process finish a turn that an earlier one began.
    async fn continue_turn(&mut self, interrupted: Interrupted) -> Result<()> {
        let prompt = interrupted.prompts.last().copied();
        let prompt = prompt.context("a turn began without a prompt")?;
        let mut tool_calls = Vec::new();
        for unfinished in &interrupted.unfinished_tool_calls {
            tool_calls.extend(self.entry(unfinished.position).await?);
        }

        if let Some(agent) = &mut self.agent {
            agent.continue_prompt(prompt, &tool_calls);
        }

        Ok(())
    }

    /// What a chat without a route is started with: the agent it had, unless a person
    /// chose another one since.
    fn choice(&self) -> AgentChoice {
        let chosen = self.state.chosen_agent.as_ref();
        let earlier = self.state.agent.as_ref().filter(|agent| {
            chosen.is_none_or(|chosen| {
                let is_same_model = chosen.model.is_none() || chosen.model == agent.model;
                chosen.harness == agent.harness && is_same_model
            })
        });
        match (earlier, chosen) {
            (Some(agent), _) => AgentChoice {
                harness: agent.harness.clone(),
                model: agent.model.clone(),
            },
            (None, Some(chosen)) => chosen.clone(),
            (None, None) => AgentChoice {
                harness: self.setup.default_harness.clone(),
                model: None,
            },
        }
    }

    /// What an agent is started with after `entries`, all that the log held then.
    #[allow(
        clippy::too_many_arguments,
        reason = "both callers know each of these before the agent starts"
    )]
    async fn spec(
        &self,
        choice: AgentChoice,
        effort: Option<String>,
        login: Option<PathBuf>,
        folder: String,
        entries: &[Entry],
        agent: AgentIs,
        instructions: Option<String>,
    ) -> Result<Spec> {
        let harness = Harness::from_id(&choice.harness)
            .with_context(|| format!("there is no agent called {}", choice.harness))?;
        let start = match &self.state.session {
            Some(current)
                if current.harness == choice.harness
                    && !self.is_summary_due().await?
                    && !waits_for_person(entries, harness)
                    && self
                        .bring_session(entries, &folder, login.as_deref(), agent)
                        .await? =>
            {
                Start::Resume(current.session.clone())
            }
            _ => {
                let had_a_turn = entries
                    .iter()
                    .any(|entry| matches!(entry.read(), Ok(Some(Event::PromptAccepted(_)))));
                if had_a_turn {
                    Start::Summarised {
                        text: introduced(&newest_summary(entries)),
                        images: earlier_images(entries).go_along,
                    }
                } else {
                    Start::New
                }
            }
        };
        let usable = self.network.harness_settings(harness);
        let has_tools = match agent {
            AgentIs::NotStarted { .. } => self.wants_tools(),
            AgentIs::Running => self.has_tools(),
        };
        let mcp_servers = has_tools.then(|| self.setup.attach(self.id).server());
        Ok(Spec {
            harness,
            program: None,
            login,
            hidden_login: None,
            shared_login: None,
            only_free_models: false,
            wrapper: Vec::new(),
            port: None,
            provider: None,
            web_search: true,
            model: choice.model,
            effort,
            shared_settings: usable.shared,
            settings: usable.settings,
            instructions,
            environment: BTreeMap::new(),
            git: BTreeMap::new(),
            options: changed_options(entries),
            folder,
            start,
            mcp_servers: mcp_servers.into_iter().collect(),
            moved: unread_move(entries),
        })
    }

    fn wants_tools(&self) -> bool {
        self.setup.mcp.is_file() && self.network.has_tools(self.state.group)
    }

    /// Whether the agent that runs now was started with tools.
    fn has_tools(&self) -> bool {
        self.setup.attach(self.id).file.exists()
    }

    /// Whether the chat was shortened and no session has begun since.
    async fn is_shortened(&self) -> runtime_log::Result<bool> {
        let events = self.recent_events().await?;
        let summary = unused_summary(&events);
        Ok(summary.is_some_and(|it| it.reason == Some(MoveReason::Compaction)))
    }

    /// Whether the next session has to begin with a summary: one was written for it, or the
    /// session was made to get one and has not got it yet.
    async fn is_summary_due(&self) -> runtime_log::Result<bool> {
        let events = self.recent_events().await?;
        if unused_summary(&events).is_some() {
            return Ok(true);
        }

        let newest = events.iter().rev().find_map(|event| match event {
            Event::SessionReady(ready) => Some(ready.origin == SessionOrigin::Summarised),
            Event::PromptAccepted(_) => Some(false),
            _ => None,
        });
        Ok(newest.unwrap_or(false))
    }

    /// Whether a person stopped a turn whose end is not in the log yet.
    async fn is_stop_due(&self) -> runtime_log::Result<bool> {
        let events = self.recent_events().await?;
        let newest = events.iter().rev().find_map(|event| match event {
            Event::StopRequested(_) => Some(true),
            Event::TurnEnded(_) | Event::PromptWithdrawn(_) => Some(false),
            _ => None,
        });
        Ok(newest.unwrap_or(false))
    }

    async fn recent_events(&self) -> runtime_log::Result<Vec<Event>> {
        let newest = FollowFrom::Newest(LARGEST_PAGE as u32);
        let entries = self.entries(newest).await?;
        let events = entries.iter().filter_map(|entry| entry.read().ok()?);
        Ok(events.collect())
    }

    async fn entries(&self, from: FollowFrom) -> runtime_log::Result<Vec<Entry>> {
        let (log, id) = (self.log.clone(), self.id);
        blocking(move || read_entries(&log, id, from)).await
    }

    async fn entry(&self, position: Position) -> runtime_log::Result<Option<Entry>> {
        let (log, id) = (self.log.clone(), self.id);
        blocking(move || log.entry(id, position)).await
    }

    async fn append(
        &mut self,
        mut events: Vec<Event>,
        bookmark: Option<RawJson>,
    ) -> runtime_log::Result<()> {
        let (id, term) = (self.id, self.state.newest.term);
        let end = events.iter_mut().find_map(|event| match event {
            Event::TurnEnded(ended) => Some(ended),
            _ => None,
        });
        let ends_turn = end.is_some();
        if let Some(ended) = end {
            ended.tokens = add_tokens(ended.tokens, self.uncounted_tokens);
        }

        self.write(move |log| log.append(id, term, now(), &events, bookmark.as_ref()))
            .await?;
        if ends_turn {
            self.uncounted_tokens = None;
        }

        Ok(())
    }

    /// Keeps what an agent of this machine did in a term that is over beside the
    /// chat, and goes on with the chat as its new owner left it.
    async fn append_late(
        &mut self,
        events: Vec<Event>,
        bookmark: Option<RawJson>,
    ) -> runtime_log::Result<()> {
        let (id, term) = (self.id, self.state.newest.term);
        self.write(move |log| log.append_late(id, term, now(), &events, bookmark.as_ref()))
            .await?;
        self.started = None;
        self.look_whose_agent_it_is().await;
        Ok(())
    }

    async fn write<T: Send + 'static>(
        &mut self,
        change: impl FnOnce(&Log) -> runtime_log::Result<T> + Send + 'static,
    ) -> runtime_log::Result<T> {
        let (log, id) = (self.log.clone(), self.id);
        let (written, state) = blocking(move || {
            let written = change(&log)?;
            runtime_log::Result::Ok((written, log.state(id)?))
        })
        .await?;
        self.state = state;
        self.changes.publish(id);
        self.keep_copies();
        Ok(written)
    }

    /// Lets go of the agent, which its keeper keeps running and recording. The
    /// next command that needs it connects again and reads what was missed.
    async fn lose_contact(&mut self, error: anyhow::Error) {
        eprintln!(
            "Chat {} is waiting for its next command: {error:#}",
            self.id
        );
        let may_have_message = self.pending_prompt().is_some();
        let is_missing = matches!(error.downcast_ref(), Some(StartError::ProgramMissing(_)));
        self.let_go_of_agent();
        let mut reason = format!("{error:#}").trim_end_matches('.').to_owned();
        if may_have_message {
            reason.push_str(
                ". It may already have your message, so Mycelium Runtime does not send that again by itself",
            );
        }

        self.hold(&reason, !may_have_message && !is_missing).await;
    }

    /// Starts nothing until a person writes, or for a while if work waits and it `may_try_again`.
    /// Says why if the log does not.
    async fn hold(&mut self, reason: &str, may_try_again: bool) {
        self.is_held = true;
        let pause = TRIES_AGAIN_AFTER.get(self.tries);
        let pause = pause.filter(|_| may_try_again && self.has_work());
        self.again_at = pause.map(|pause| Instant::now() + *pause);
        let reason = format!("This chat's agent could not go on: {reason}");
        if self.again_at.is_some() {
            self.tries += 1;
            self.held_for = Some(format!("{reason}. Mycelium Runtime tries again by itself."));
            return;
        }

        let detail = format!("{reason}. Send any message to try again.");
        self.held_for = Some(detail.clone());
        let is_silent = match self.state.status() {
            Status::Idle | Status::Paused => true,
            Status::Failed => self.tries > 0,
            _ => false,
        };
        let may_write = self.may_write(self.network.right(self.id));
        if is_silent
            && may_write
            && self.has_work()
            && let Err(error) = self.pause(None, detail).await
        {
            eprintln!("Chat {} could not save why it waits: {error:#}", self.id);
        }
    }

    /// Lets work start again, as after something new from a person.
    fn release(&mut self) {
        self.is_held = false;
        self.again_at = None;
        self.tries = 0;
    }

    /// Denies what an agent that has ended still asked, and deletes what its
    /// sandbox and tools needed.
    async fn stop_listening(&mut self) {
        self.asking.retain(|_, it| it.asker == Asker::Command);
        self.approvals = None;
        self.login_outside = None;
        self.forget_tools().await;
        self.setup.sandbox.clean(self.id).await;
    }

    async fn forget_tools(&self) {
        let file = self.setup.attach(self.id).file;
        let removed = blocking(move || fs::remove_file(file)).await;
        if let Err(error) = removed
            && error.kind() != io::ErrorKind::NotFound
        {
            eprintln!(
                "How chat {} reached its tools could not be deleted: {error}",
                self.id
            );
        }
    }

    fn let_go_of_agent(&mut self) {
        self.agent = None;
        for (_, answer) in self.unconfirmed.drain(..) {
            let _ = answer.send(Err(unreachable_agent()));
        }
    }
}

/// The newest summary, if no session has begun since it was written.
fn unused_summary(events: &[Event]) -> Option<&SummaryWritten> {
    let is_either =
        |event: &&Event| matches!(event, Event::SummaryWritten(_) | Event::SessionReady(_));
    match events.iter().rev().find(is_either)? {
        Event::SummaryWritten(summary) => Some(summary),
        _ => None,
    }
}

/// An agent that could not shorten its chat between two turns is kept, unless its session
/// has no room left.
fn ends_agent(batch: &Batch, is_between_turns: bool) -> bool {
    batch.summary.as_ref().is_some_and(|summary| {
        let can_stay = is_between_turns && summary.reason == MoveReason::Compaction;
        match &summary.text {
            Ok(_) | Err(NoSummary::ContextFull) => true,
            Err(_) => !can_stay,
        }
    })
}

/// An agent whose turn was cut short was about to be ended, so its crash needs nobody.
fn ends_as_planned(event: &mut Event) {
    if let Event::AgentExited(exited) = event
        && exited.cause == ExitCause::Crashed
    {
        exited.cause = ExitCause::Stopped;
    }
}

fn begins_turn(event: &Event) -> bool {
    matches!(event, Event::PromptAccepted(_) | Event::TurnStarted(_))
}

fn is_part_of_turn(event: &Event) -> bool {
    begins_turn(event) || matches!(event, Event::TurnEnded(_))
}

fn no_longer_asked() -> CommandError {
    refusal(
        ErrorReason::Conflict,
        "Nobody waits for this answer any more, so it was not given",
    )
}

/// The images that a person sent in a chat, for an agent that did not see them.
struct EarlierImages {
    /// The newest ones, in the order they were sent.
    go_along: Vec<RawJson>,
    /// How many are too much for one message.
    left_out: usize,
}

/// Leaves out what the agent before did not accept either.
fn earlier_images(entries: &[Entry]) -> EarlierImages {
    #[derive(Deserialize)]
    struct Block {
        r#type: String,
    }

    let mut queued = BTreeMap::new();
    let mut images: Vec<RawJson> = Vec::new();
    for event in entries.iter().filter_map(|entry| entry.read().ok()?) {
        match event {
            Event::PromptQueued(prompt) => {
                queued.insert(prompt.prompt, prompt.content);
            }
            Event::PromptAccepted(accepted) => {
                let content = queued.remove(&accepted.prompt);
                let blocks = content.and_then(|content| content.read::<Vec<RawJson>>().ok());
                let is_image = |block: &RawJson| {
                    let block = block.read::<Block>();
                    block.is_ok_and(|block| block.r#type == "image")
                };
                images.extend(blocks.into_iter().flatten().filter(is_image));
            }
            _ => {}
        }
    }

    let mut bytes = 0;
    let fitting = images.iter().rev().take(MOST_IMAGES).take_while(|image| {
        bytes += image.as_str().len();
        bytes <= LARGEST_PROMPT
    });
    let left_out = images.len() - fitting.count();
    EarlierImages {
        go_along: images.split_off(left_out),
        left_out,
    }
}

fn images_left_out(count: usize) -> Option<Event> {
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    (count > 0).then(|| ImagesLeftOut { count }.into())
}

/// Until every agent that an earlier version started has stopped.
fn login_in_reach(harness: Harness) -> &'static str {
    if harness.can_share_login() {
        return "This chat's agent can read other chats of its account and change the settings that they load, because another agent still works where an earlier version of Mycelium Runtime kept them together. Each such agent stops 30 minutes after its last turn at the latest. Once the last one has stopped, this chat's next agent gets a folder of its own. Until then, do not open files or sites in this chat that you do not trust.";
    }

    "This chat's agent can read the login of its account and could pass it on, because another agent still uses that login where an earlier version of Mycelium Runtime kept it. Each such agent stops 30 minutes after its last turn at the latest. Once the last one has stopped, the login is kept from this chat's next agent. Until then, do not open files or sites in this chat that you do not trust."
}

/// Nothing if the chat has said so before.
fn git_out_of_reach(git: &Path, entries: &[Entry]) -> Option<Event> {
    let detail = format!(
        "Git does not work in this chat, because its folder is a worktree and the chat’s policy does not open the repository in {}. Choose another policy, or start a chat in the main checkout",
        git.display()
    );
    let notice = Event::from(GitOutOfReach { detail });
    let mut said = entries.iter().filter_map(|entry| entry.read().ok()?);
    let is_new = said.all(|event| event != notice);
    is_new.then_some(notice)
}

/// Says what a chat's policy or settings lack here, unless that was the last thing said
/// about it. The notice about folder settings does not count.
fn not_enforced(missing: &[String], entries: &[Entry]) -> Option<Event> {
    let detail = missing.join(" ");
    let mut said = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let newest = said.find_map(|event| match event {
        Event::NotEnforced(missing) if missing.detail != FOLDER_SETTINGS_LEFT_OUT => {
            Some(missing.detail)
        }
        _ => None,
    });
    let is_new = !detail.is_empty() && newest.as_ref() != Some(&detail);
    is_new.then(|| NotEnforced { detail }.into())
}

/// Whether the newest session was told to leave a turn that goes on elsewhere, and would now
/// have its agent wait for the person.
fn waits_for_person(entries: &[Entry], harness: Harness) -> bool {
    let events = entries.iter().rev().filter_map(|entry| entry.read().ok()?);
    let mut of_newest_session = events.take_while(|event| !matches!(event, Event::SessionReady(_)));
    of_newest_session.any(|event| match event {
        Event::AcpMessage(sent) if sent.from == AcpSide::Client => {
            harness.waits_after(&sent.message)
        }
        _ => false,
    })
}

/// What an agent wrote about the chat, with what was said since. Without that it is
/// a shortened transcript.
fn newest_summary(entries: &[Entry]) -> String {
    let events: Vec<Option<Event>> = entries.iter().map(|it| it.read().ok().flatten()).collect();
    let written = events
        .iter()
        .enumerate()
        .rev()
        .find_map(|(at, event)| match event {
            Some(Event::SummaryWritten(written)) => Some((at, &written.text)),
            _ => None,
        });
    let Some((at, text)) = written else {
        return summary(entries);
    };

    let accepted: BTreeSet<PromptId> = events[at..]
        .iter()
        .filter_map(|event| match event {
            Some(Event::PromptAccepted(accepted)) => Some(accepted.prompt),
            _ => None,
        })
        .collect();
    if accepted.is_empty() {
        return text.clone();
    }

    let is_waiting = |event: &Option<Event>| matches!(event, Some(Event::PromptQueued(it)) if accepted.contains(&it.prompt));
    let waiting = entries.iter().zip(&events).take(at);
    let waiting = waiting.filter(|(_, event)| is_waiting(event));
    let mut later: Vec<Entry> = waiting.map(|(entry, _)| entry.clone()).collect();
    later.extend_from_slice(&entries[at + 1..]);
    format!("{}\n\n{}", without_middle(text), summary(&later))
}

/// A summary ends with what is in progress, so a long one loses its middle.
fn without_middle(text: &str) -> String {
    let length = text.chars().count();
    if length <= LONGEST_EARLIER_SUMMARY {
        return text.to_owned();
    }

    let half = LONGEST_EARLIER_SUMMARY / 2;
    let start: String = text.chars().take(half).collect();
    let end: String = text.chars().skip(length - half).collect();
    format!("{start} … {end}")
}

fn is_finished_tool_call(event: &Event) -> bool {
    let Event::AcpMessage(message) = event else {
        return false;
    };
    let Ok(message) = message.message.read::<Value>() else {
        return false;
    };
    let update = &message["params"]["update"];
    let is_tool_call = matches!(
        update["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    );
    let has_result = matches!(
        update["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    );
    is_tool_call && has_result
}

/// The end of a turn that a provider turned away.
fn is_end_without_usage(event: &Event) -> bool {
    let Event::TurnEnded(ended) = event else {
        return false;
    };
    matches!(
        ended.outcome,
        TurnOutcome::OutOfUsage { .. } | TurnOutcome::Failed { .. }
    )
}

/// The end of a turn whose agent was stopped. A person who stopped it left a
/// request to do so in the log, which ends the turn later.
fn is_end_by_us(event: &Event) -> bool {
    matches!(event, Event::TurnEnded(ended) if ended.outcome == TurnOutcome::Stopped)
}

/// Leaves out the ends of turns that go on elsewhere, but not what those turns used.
fn leave_ends_out(batch: &mut Batch, is_left_out: impl Fn(&Event) -> bool) {
    let mut tokens = batch.unreported_tokens;
    batch.events.retain(|event| {
        if !is_left_out(event) {
            return true;
        }

        if let Event::TurnEnded(ended) = event {
            tokens = add_tokens(tokens, ended.tokens);
        }

        false
    });
    batch.unreported_tokens = tokens;
}

/// `None` only if neither was reported.
fn add_tokens(some: Option<u64>, more: Option<u64>) -> Option<u64> {
    let reported = some.into_iter().chain(more);
    reported.reduce(u64::saturating_add)
}

/// Every entry from `from` to the newest.
pub fn read_entries(
    log: &Log,
    chat: ChatId,
    mut from: FollowFrom,
) -> runtime_log::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    loop {
        let page = log.read(chat, from, LARGEST_PAGE)?;
        let end = page.end();
        entries.extend(page.entries);
        match end {
            Some(mark) if mark != page.newest => from = FollowFrom::After(mark),
            _ => return Ok(entries),
        }
    }
}

/// Makes this machine the owner again if it gave the chat up and no other
/// machine got it.
async fn take_back(
    network: &Network,
    log: Arc<Log>,
    chat: ChatId,
) -> Result<ChatChanged, CommandError> {
    let read = blocking(move || {
        let newest = log.state(chat)?.newest;
        runtime_log::Result::Ok((newest, log.entry(chat, newest.position)?))
    });
    let (newest, entry) = read.await.map_err(refused)?;
    let last = entry.and_then(|entry| entry.read().ok().flatten());
    let (Some(Event::ChatLeaving(_)), Some(to)) = (last, network.machine()) else {
        return Ok(ChatChanged::Done);
    };
    let term = newest.term;
    match network
        .change_chat(chat, ChatChange::Move { term, to })
        .await
    {
        Err(error) if error.reason != ErrorReason::Unavailable => Ok(ChatChanged::Done),
        taken_back => taken_back,
    }
}

/// The option that a message to the agent changes.
fn option_sent(event: &Event) -> Option<(String, Value)> {
    let Event::AcpMessage(sent) = event else {
        return None;
    };
    if sent.from != AcpSide::Client {
        return None;
    }

    let message: Value = sent.message.read().ok()?;
    let is_change = message["method"] == "session/set_config_option";
    let option = message["params"]["configId"].as_str()?;
    is_change.then(|| (option.to_owned(), message["params"]["value"].clone()))
}

fn unreachable_agent() -> CommandError {
    refusal(
        ErrorReason::Unavailable,
        "The chat's agent could not be reached. Try again",
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::log::{ChatCreated, PromptAccepted};
    use serde_json::json;

    use super::*;

    const AT: Timestamp = Timestamp(0);

    fn image(data: &str) -> Value {
        json!({ "type": "image", "mimeType": "image/png", "data": data })
    }

    fn started_chat(log: &Log) -> ChatId {
        let chat = ChatId::generate();
        let created = ChatCreated {
            group: None,
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            agent: None,
        };
        log.create_chat(chat, Term::FIRST, AT, &created).unwrap();
        chat
    }

    /// The earlier images of a chat with one image in each prompt, accepted or not.
    fn images_after(prompts: &[(&str, bool)]) -> EarlierImages {
        let folder = tempfile::tempdir().unwrap();
        let log = Log::open(folder.path().join("log.db")).unwrap();
        let chat = started_chat(&log);
        for (data, is_accepted) in prompts {
            let prompt = PromptId::generate();
            let text = json!({ "type": "text", "text": "Look" });
            let content = RawJson::of(&json!([text, image(data)])).unwrap();
            let queued = PromptQueued { prompt, content };
            log.queue_prompt(chat, Term::FIRST, AT, &queued).unwrap();
            if *is_accepted {
                let message_id = "m1".to_owned();
                let accepted = [PromptAccepted { prompt, message_id }.into()];
                log.append(chat, Term::FIRST, AT, &accepted, None).unwrap();
            }
        }

        earlier_images(&read_entries(&log, chat, FollowFrom::Start).unwrap())
    }

    #[test]
    fn the_newest_accepted_images_that_fit_go_along() {
        let large = "a".repeat(LARGEST_PROMPT - 100);
        let images = images_after(&[
            ("one", true),
            (&large, true),
            ("three", true),
            ("four", true),
            ("five", false),
        ]);

        let sent: Vec<Value> = images
            .go_along
            .iter()
            .map(|it| it.read().unwrap())
            .collect();
        assert_eq!(sent, [image("three"), image("four")]);
        assert_eq!(images.left_out, 2);
    }

    #[test]
    fn a_long_summary_that_is_passed_on_keeps_its_end() {
        let short = "a".repeat(LONGEST_EARLIER_SUMMARY);
        assert_eq!(without_middle(&short), short);

        let passed_on = without_middle(&format!("Begin {short}{short} next step"));
        assert!(passed_on.starts_with("Begin a"));
        assert!(passed_on.contains(" … "));
        assert!(passed_on.ends_with("a next step"));
        assert_eq!(passed_on.chars().count(), LONGEST_EARLIER_SUMMARY + 3);
    }

    #[test]
    fn a_prompt_that_waited_while_a_summary_was_written_is_in_the_next_one() {
        let folder = tempfile::tempdir().unwrap();
        let log = Log::open(folder.path().join("log.db")).unwrap();
        let chat = started_chat(&log);
        let prompt = PromptId::generate();
        let content = RawJson::of(&json!([{ "type": "text", "text": "Count herons" }])).unwrap();
        let queued = PromptQueued { prompt, content };
        log.queue_prompt(chat, Term::FIRST, AT, &queued).unwrap();
        let written = SummaryWritten {
            text: "We counted sheep.".to_owned(),
            reason: Some(MoveReason::Compaction),
        };
        let message_id = "m1".to_owned();
        let events = [written.into(), PromptAccepted { prompt, message_id }.into()];
        log.append(chat, Term::FIRST, AT, &events, None).unwrap();

        let entries = read_entries(&log, chat, FollowFrom::Start).unwrap();
        let summary = newest_summary(&entries);

        assert!(summary.starts_with("We counted sheep."), "{summary}");
        assert_eq!(summary.matches("Count herons").count(), 1, "{summary}");
    }

    #[test]
    fn no_more_images_go_along_than_a_provider_takes() {
        let images = images_after(&[("small", true); MOST_IMAGES + 3]);
        assert_eq!((images.go_along.len(), images.left_out), (MOST_IMAGES, 3));
    }
}

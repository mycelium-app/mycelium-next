//! The records in the store. Each belongs to a group, and is in its scope.

use std::{collections::BTreeMap, fmt, str::FromStr};

use runtime_protocol::{
    app::{Address, Scope},
    id::{ChatId, GroupId, HarnessId, MachineId, PromptId, RouteId, Timestamp},
    raw::RawJson,
    variables::is_refused_for_any,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(Uuid);

        impl $name {
            pub fn generate() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(formatter)
            }
        }

        impl FromStr for $name {
            type Err = uuid::Error;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                text.parse().map(Self)
            }
        }
    )+};
}

ids!(AssistantId, ScheduleId, WorkflowId, ProjectId);

impl AssistantId {
    /// The chat of the assistant until that was deleted, the same on every machine and
    /// also before it was started. See [`Assistant::chat`].
    pub fn first_chat(self) -> ChatId {
        let chat = self.to_string().parse();
        chat.expect("the ID of an assistant is always a UUID")
    }
}

/// Names a record inside its group.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Key {
    Workspace(ChatId),
    Todos(ChatId),
    Goal(ChatId),
    Flag(ChatId),
    Walkthrough(ChatId),
    Assistant(AssistantId),
    Instructions(AssistantId),
    Environment(AssistantId),
    Secret(AssistantId, String),
    Schedule(AssistantId, ScheduleId),
    /// One run of a schedule, by the time it was due.
    Run(ScheduleId, Timestamp),
    Workflow(WorkflowId),
    Project(ProjectId),
    /// In No Group. `true` says that this machine had a sign-in to Artefacts of its
    /// own. Any other value is such a sign-in from an older version.
    Artefacts(MachineId),
}

impl Key {
    pub fn address(&self, group: Option<GroupId>) -> Address {
        Address {
            scope: Scope::Group(group),
            key: self.to_string(),
        }
    }

    /// `None` for a key that a newer version wrote.
    pub fn parse(key: &str) -> Option<Self> {
        let parts: Vec<&str> = key.split('/').collect();
        Some(match parts[..] {
            ["workspaces", chat] => Self::Workspace(chat.parse().ok()?),
            ["todos", chat] => Self::Todos(chat.parse().ok()?),
            ["goals", chat] => Self::Goal(chat.parse().ok()?),
            ["flags", chat] => Self::Flag(chat.parse().ok()?),
            ["walkthroughs", chat] => Self::Walkthrough(chat.parse().ok()?),
            ["assistants", assistant] => Self::Assistant(assistant.parse().ok()?),
            ["instructions", assistant] => Self::Instructions(assistant.parse().ok()?),
            ["environments", assistant] => Self::Environment(assistant.parse().ok()?),
            ["secrets", assistant, name] => Self::Secret(assistant.parse().ok()?, name.to_owned()),
            ["schedules", assistant, schedule] => {
                Self::Schedule(assistant.parse().ok()?, schedule.parse().ok()?)
            }
            ["runs", schedule, at] => {
                Self::Run(schedule.parse().ok()?, Timestamp(at.parse().ok()?))
            }
            ["workflows", workflow] => Self::Workflow(workflow.parse().ok()?),
            ["projects", project] => Self::Project(project.parse().ok()?),
            ["artefacts", _, ..] => Self::Artefacts(MachineId::new(parts[1..].join("/"))),
            _ => return None,
        })
    }
}

impl Key {
    /// Everything that is kept about a chat.
    pub fn of_chat(chat: ChatId) -> [Self; 5] {
        [
            Self::Workspace(chat),
            Self::Todos(chat),
            Self::Goal(chat),
            Self::Flag(chat),
            Self::Walkthrough(chat),
        ]
    }

    /// Whether it is kept about this assistant or its chat.
    pub fn is_of_assistant(&self, assistant: AssistantId, its_chat: ChatId) -> bool {
        match self {
            Self::Assistant(of)
            | Self::Instructions(of)
            | Self::Environment(of)
            | Self::Secret(of, _)
            | Self::Schedule(of, _) => *of == assistant,
            Self::Workspace(chat)
            | Self::Todos(chat)
            | Self::Goal(chat)
            | Self::Flag(chat)
            | Self::Walkthrough(chat) => *chat == its_chat,
            Self::Run(..) | Self::Workflow(_) | Self::Project(_) | Self::Artefacts(_) => false,
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace(chat) => write!(formatter, "workspaces/{chat}"),
            Self::Todos(chat) => write!(formatter, "todos/{chat}"),
            Self::Goal(chat) => write!(formatter, "goals/{chat}"),
            Self::Flag(chat) => write!(formatter, "flags/{chat}"),
            Self::Walkthrough(chat) => write!(formatter, "walkthroughs/{chat}"),
            Self::Assistant(assistant) => write!(formatter, "assistants/{assistant}"),
            Self::Instructions(assistant) => write!(formatter, "instructions/{assistant}"),
            Self::Environment(assistant) => write!(formatter, "environments/{assistant}"),
            Self::Secret(assistant, name) => write!(formatter, "secrets/{assistant}/{name}"),
            Self::Schedule(assistant, schedule) => {
                write!(formatter, "schedules/{assistant}/{schedule}")
            }
            Self::Run(schedule, at) => write!(formatter, "runs/{schedule}/{}", at.0),
            Self::Workflow(workflow) => write!(formatter, "workflows/{workflow}"),
            Self::Project(project) => write!(formatter, "projects/{project}"),
            Self::Artefacts(machine) => write!(formatter, "artefacts/{machine}"),
        }
    }
}

/// A record that a window may see. The value of a secret and an old sign-in to
/// Artefacts are not among them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(
    clippy::large_enum_variant,
    reason = "most of them are kept as they are, so a box would save nothing"
)]
pub enum Item {
    Workspace(Workspace),
    Todos(Vec<Todo>),
    Goal(Goal),
    Flag(Flag),
    Walkthrough(Walkthrough),
    Assistant(Assistant),
    Instructions(String),
    Secret(Secret),
    Schedule(Schedule),
    Workflow(Workflow),
    Project(Project),
    HadArtefactsSignIn,
}

impl Item {
    /// `None` for what a window does not get. An error is a record of a newer
    /// version, to leave alone.
    pub fn read(key: &Key, value: &RawJson) -> serde_json::Result<Option<Self>> {
        Ok(Some(match key {
            Key::Workspace(_) => Self::Workspace(value.read()?),
            Key::Todos(_) => Self::Todos(value.read()?),
            Key::Goal(_) => Self::Goal(value.read()?),
            Key::Flag(_) => Self::Flag(value.read()?),
            Key::Walkthrough(_) => Self::Walkthrough(value.read()?),
            Key::Assistant(_) => Self::Assistant(value.read()?),
            Key::Instructions(_) => Self::Instructions(value.read()?),
            Key::Secret(..) => Self::Secret(value.read()?),
            Key::Schedule(..) => Self::Schedule(value.read()?),
            Key::Workflow(_) => Self::Workflow(value.read()?),
            Key::Project(_) => Self::Project(value.read()?),
            Key::Artefacts(_) => {
                let is_mark = value.read::<bool>().is_ok_and(|mark| mark);
                return Ok(is_mark.then_some(Self::HadArtefactsSignIn));
            }
            Key::Environment(_) | Key::Run(..) => return Ok(None),
        }))
    }
}

/// What a workspace has besides its chat.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    /// `None` shows the title of the chat.
    pub name: Option<String>,
    /// When a person last looked at it. Work that ended later is ready to review.
    pub seen_at: Option<Timestamp>,
    /// The chat whose agent started it.
    pub started_by: Option<ChatId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub text: String,
    pub state: TodoState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoState {
    Open,
    Current,
    Done,
}

/// What an agent works on, turn after turn, until it is met.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    pub text: String,
    #[serde(default)]
    pub limits: GoalLimits,
    pub state: GoalState,
    /// How long its turns took together, without the one that runs.
    #[serde(default)]
    pub worked_ms: u64,
    /// Since when a turn runs for it.
    #[serde(default)]
    pub working_since: Option<Timestamp>,
    /// The message that the turn answers. `None` for one of a person.
    #[serde(default)]
    pub prompt: Option<PromptId>,
    /// `None` until an agent has reported some.
    #[serde(default)]
    pub tokens: Option<u64>,
    /// Whether a turn ended without its tokens. Its limit on tokens cannot be checked then.
    #[serde(default)]
    pub has_unknown_tokens: bool,
    /// Whether the usage of the short window could not be read when the goal was
    /// last about to go on. Its limit on that window cannot be checked then.
    #[serde(default)]
    pub has_unknown_short_window: bool,
    /// Whether the usage of the weekly window could not be read when the goal was
    /// last about to go on. Its limit on that window cannot be checked then.
    #[serde(default)]
    pub has_unknown_weekly_window: bool,
    /// How many messages the goal has sent.
    #[serde(default)]
    pub turns: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalLimits {
    pub time_ms: Option<u64>,
    pub tokens: Option<u64>,
    /// Of the account's window of a few hours, in percent.
    pub short_window: Option<u8>,
    /// Of the account's weekly window, in percent.
    pub weekly_window: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalState {
    Active,
    /// A person paused it.
    Paused,
    /// The text says which limit it reached.
    LimitReached(String),
    /// The agent says that it is met, and how.
    Done(String),
    /// The agent cannot go on without a person, and says why.
    Blocked(String),
}

/// An agent asks a person to look at its chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flag {
    pub message: String,
    pub at: Timestamp,
}

/// A change, told in the order to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Walkthrough {
    pub scope: WalkthroughScope,
    pub sections: Vec<WalkthroughSection>,
    pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WalkthroughScope {
    /// Everything since the last commit.
    Uncommitted,
    Staged,
    Commit(String),
    /// What the current branch adds to this one.
    Branch(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughSection {
    pub title: String,
    pub steps: Vec<WalkthroughStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughStep {
    pub title: String,
    pub text: String,
    #[serde(default)]
    pub is_key: bool,
    pub changes: Vec<WalkthroughChange>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WalkthroughChange {
    pub path: String,
    /// The places of its hunks in the file's diff, from 0. Empty is all of them.
    #[serde(default)]
    pub hunks: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Assistant {
    pub name: String,
    /// One of the icons and colours that groups have.
    pub icon: String,
    pub colour: String,
    pub route: Option<RouteId>,
    /// `None` lets Runtime choose.
    pub machine: Option<MachineId>,
    pub created_at: Timestamp,
    /// Once the chat it had before was deleted.
    #[serde(skip)]
    pub new_chat: Option<ChatId>,
}

impl Assistant {
    /// Its one chat, also before that was started.
    pub fn chat(&self, id: AssistantId) -> ChatId {
        self.new_chat.unwrap_or_else(|| id.first_chat())
    }
}

/// How an assistant is saved. A version that knows only the first form cannot read the
/// other one, so it never uses or saves an assistant without its new chat.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedAssistant {
    WithNewChat {
        #[serde(with = "Assistant")]
        assistant: Assistant,
        chat: ChatId,
    },
    WithFirstChat(#[serde(with = "Assistant")] Assistant),
}

impl Serialize for Assistant {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let assistant = self.clone();
        let saved = match self.new_chat {
            Some(chat) => SavedAssistant::WithNewChat { assistant, chat },
            None => SavedAssistant::WithFirstChat(assistant),
        };
        saved.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Assistant {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = SavedAssistant::deserialize(deserializer)?;
        Ok(match saved {
            SavedAssistant::WithNewChat { assistant, chat } => Self {
                new_chat: Some(chat),
                ..assistant
            },
            SavedAssistant::WithFirstChat(assistant) => assistant,
        })
    }
}

/// The environment of an assistant, by name. Runtime gives it to the agent.
pub type Environment = BTreeMap<String, String>;

/// Why this cannot be the name of a secret, for a person to read. A name that any agent
/// refuses cannot be one, because the chat of an assistant can move to another agent.
pub fn secret_name_problem(name: &str) -> Option<String> {
    let mut letters = name.chars();
    let is_letter = |letter: char| letter.is_ascii_uppercase() || letter == '_';
    let is_name = letters.next().is_some_and(is_letter)
        && letters.all(|letter| is_letter(letter) || letter.is_ascii_digit())
        && name.len() <= 100;
    if !is_name {
        let how = "Use capital letters, digits and _ for the name, such as SITE_TOKEN";
        return Some(how.to_owned());
    }

    is_refused_for_any(name)
        .then(|| format!("{name} already has a meaning for programs. Choose another name"))
}

/// Everything about a secret but its value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Secret {
    Saved {
        at: Timestamp,
    },
    /// The assistant asked for it, and says what for.
    Wanted {
        reason: String,
        at: Timestamp,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(remote = "Self")]
pub struct Schedule {
    pub name: String,
    pub message: String,
    pub repeats: Repeats,
    /// Minutes since midnight, UTC.
    pub minute: u16,
    /// Runs due before it do not happen.
    pub since: Timestamp,
    /// It does not run until a person starts it.
    #[serde(skip)]
    pub is_paused: bool,
}

/// How a schedule is saved. A version that knows only the second form cannot read a
/// paused one, so it never runs or saves it.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SavedSchedule {
    Paused {
        #[serde(with = "Schedule")]
        paused: Schedule,
    },
    Running(#[serde(with = "Schedule")] Schedule),
}

impl Serialize for Schedule {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let schedule = self.clone();
        let saved = if self.is_paused {
            SavedSchedule::Paused { paused: schedule }
        } else {
            SavedSchedule::Running(schedule)
        };
        saved.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Schedule {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let saved = SavedSchedule::deserialize(deserializer)?;
        Ok(match saved {
            SavedSchedule::Paused { paused } => Self {
                is_paused: true,
                ..paused
            },
            SavedSchedule::Running(schedule) => schedule,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Repeats {
    Hourly,
    Daily,
    Weekdays,
    /// From 0, Monday, to 6, Sunday.
    Weekly(u8),
    /// From 1. A month that is shorter runs it on its last day.
    Monthly(u8),
    /// On this day only, as the milliseconds of its midnight in UTC.
    Once(u64),
}

/// The machine that does a run, so that no other does it too.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Run {
    pub machine: MachineId,
    /// Another machine may take over then.
    pub until: Timestamp,
    /// The message it sends, so that a repeat does not send a second one.
    pub prompt: PromptId,
    pub is_done: bool,
}

/// A folder that a person works in, on each machine that has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    /// Absolute paths.
    pub folders: BTreeMap<MachineId, String>,
}

/// Several agents that work after each other or at the same time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workflow {
    pub title: String,
    /// The chat whose agent proposed it.
    pub proposed_by: ChatId,
    pub state: WorkflowState,
    pub steps: Vec<Step>,
    pub at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowState {
    /// It waits for a person to start it.
    Proposed,
    Running,
    Done,
    Declined,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// Unique in the workflow, for the steps after it and for `{{key}}`.
    pub key: String,
    pub title: String,
    pub work: Work,
    /// The keys of the steps that have to be done first.
    #[serde(default)]
    pub after: Vec<String>,
    #[serde(default)]
    pub state: StepState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Work {
    Agent {
        /// `{{key}}` stands for what the step with this key answered.
        prompt: String,
        /// `None` is the folder of the chat that proposed it.
        #[serde(default)]
        folder: Option<String>,
        #[serde(default)]
        harness: Option<HarnessId>,
    },
    /// A person has to approve before it goes on.
    Approval,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepState {
    #[default]
    Waiting,
    Running {
        /// `None` for an approval.
        chat: Option<ChatId>,
        since: Timestamp,
    },
    Done {
        chat: Option<ChatId>,
        took_ms: u64,
    },
    /// The text says why.
    Failed {
        chat: Option<ChatId>,
        reason: String,
    },
    Declined,
}

impl Step {
    /// Whether it waits for a person to approve it.
    pub fn is_asking(&self) -> bool {
        matches!(self.state, StepState::Running { chat: None, .. })
    }
}

impl Workflow {
    /// The approval that it waits for.
    pub fn asks(&self) -> Option<&Step> {
        let mut steps = self.steps.iter();
        let is_running = self.state == WorkflowState::Running;
        steps.find(|step| is_running && step.is_asking())
    }

    /// The steps that can start now, by their place.
    pub fn ready(&self) -> Vec<usize> {
        let done = |key: &String| {
            let mut steps = self.steps.iter();
            steps.any(|step| step.key == *key && matches!(step.state, StepState::Done { .. }))
        };
        let steps = self.steps.iter().enumerate();
        steps
            .filter(|(_, step)| step.state == StepState::Waiting && step.after.iter().all(done))
            .map(|(index, _)| index)
            .collect()
    }

    /// How many steps come before it at the least, for each step. Steps with the
    /// same number run at the same time.
    pub fn levels(&self) -> Vec<usize> {
        let mut levels = vec![0; self.steps.len()];
        for _ in &self.steps {
            for (index, step) in self.steps.iter().enumerate() {
                let before = step.after.iter().filter_map(|key| {
                    let place = self.steps.iter().position(|step| step.key == *key)?;
                    Some(levels[place] + 1)
                });
                levels[index] = before.max().unwrap_or(0).min(self.steps.len());
            }
        }

        levels
    }

    /// Why it cannot run, for the agent that proposed it.
    pub fn problem(&self) -> Option<String> {
        if self.steps.is_empty() {
            return Some("Give at least one step".to_owned());
        }

        for (index, step) in self.steps.iter().enumerate() {
            let is_double = self.steps[..index]
                .iter()
                .any(|other| other.key == step.key);
            if is_double {
                return Some(format!("Two steps have the key {}", step.key));
            }

            for key in &step.after {
                if !self.steps[..index].iter().any(|other| other.key == *key) {
                    return Some(format!(
                        "{} comes after {key}, so list {key} before it",
                        step.key
                    ));
                }
            }
        }

        None
    }
}

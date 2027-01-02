use std::collections::{BTreeMap, BTreeSet};

use runtime_protocol::id::{ChatId, MachineId, Mark, PromptId, RouteId, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{
    history::Outcome,
    id::{AgentId, MessageId, TalkId, WakeUpId},
    time::day,
    timer::Timer,
};

const MOST_WAITING: usize = 50;

/// An agent with a duty. It belongs to the group in whose scope it is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    /// Its rounds are the turns of this chat.
    pub chat: ChatId,
    /// The machine that has the chat. `None` until the chat has started.
    #[serde(default)]
    pub chat_on: Option<MachineId>,
    /// Its chats before it changed machine, folder or group.
    #[serde(default)]
    pub old_chats: Vec<ChatId>,
    /// The route its chat was told to use. Another one in the duty is still to
    /// be passed on.
    #[serde(default)]
    pub chat_route: Option<RouteId>,
    pub duty: Duty,
    /// `None` if a person or a chat without a duty started it.
    pub started_by: Option<AgentId>,
    /// The chat without a duty that started it. To an older version, a person did.
    #[serde(default)]
    pub started_by_chat: Option<ChatId>,
    pub started_at: Timestamp,
    #[serde(default)]
    pub paused: bool,
    /// A person paused it, so no agent may let it go on.
    #[serde(default)]
    pub held: bool,
    /// Its turn is to be stopped. It goes once the chat is still.
    #[serde(default)]
    pub stopping: bool,
    /// When its timer starts the next round.
    #[serde(default)]
    pub next_at: Option<Timestamp>,
    /// Why it gets a round as soon as it can have one.
    #[serde(default)]
    pub waiting: Vec<Wake>,
    /// The last round that a person asked for, so a repeat is recognised.
    #[serde(default)]
    pub asked: Option<WakeUpId>,
    #[serde(default)]
    pub wake_ups: Vec<WakeUp>,
    /// It gets a round when one of these agents ends one.
    #[serde(default)]
    pub watching: BTreeSet<AgentId>,
    /// The round that a machine has taken on.
    #[serde(default)]
    pub claim: Option<Claim>,
    /// What it said about the round it is in.
    #[serde(default)]
    pub report: Option<Report>,
    #[serde(default)]
    pub used: Used,
    /// The turns up to here are in the history.
    #[serde(default)]
    pub accounted: Option<Mark>,
    /// The branches its duty waits for, with their newest commits. `None` until
    /// they were first looked at.
    #[serde(default)]
    pub heads: Option<Heads>,
    /// See [`Agent::is_archived`].
    #[serde(default)]
    pub archived: Option<Archived>,
}

/// An older version does not know this. To it, a person paused the agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archived {
    pub at: Timestamp,
    pub by_person: bool,
    /// What [`Agent::paused`] was before.
    pub was_paused: bool,
    /// What [`Agent::held`] was before.
    pub was_held: bool,
    /// What [`Agent::waiting`] was before.
    pub waiting: Vec<Wake>,
}

pub type Heads = BTreeMap<String, String>;

impl Agent {
    /// Whether it is out of the way until somebody restores it. It starts no round
    /// for any reason and gets no messages. One that a person resumed with an older
    /// version is not archived any more.
    pub fn is_archived(&self) -> bool {
        self.paused && self.archived.is_some()
    }

    /// Gives it a round for this, unless it is archived. If too much waits already,
    /// the oldest round of another agent is left out.
    pub fn wake(&mut self, wake: Wake) {
        let known = self.waiting.iter().any(|waiting| waiting.covers(&wake));
        if known || self.is_archived() {
            return;
        }

        self.waiting.push(wake);
        if self.waiting.len() > MOST_WAITING {
            let mut waiting = self.waiting.iter();
            let ended = waiting.position(|wake| matches!(wake, Wake::Ended { .. }));
            self.waiting.remove(ended.unwrap_or(0));
        }
    }

    /// Whether there may be something to stop: a round that was claimed, or
    /// whatever its chat does.
    pub fn has_begun(&self) -> bool {
        self.claim.is_some() || self.chat_on.is_some()
    }

    /// Whether its chat is on a machine that its duty leaves out.
    pub fn has_to_leave(&self) -> bool {
        let on = self.chat_on.as_ref();
        on.is_some_and(|on| !self.duty.may_run_on(on))
    }

    /// Where its round is or the next one can start: where its chat is, or any
    /// machine of its duty if the chat has to leave. Empty if the duty names none.
    pub fn next_on(&self) -> BTreeSet<&MachineId> {
        let machines = self.duty.machines();
        match &self.chat_on {
            Some(on) if self.claim.is_some() || machines.contains(on) => BTreeSet::from([on]),
            _ => machines,
        }
    }

    pub fn used_on(&self, now: Timestamp) -> u64 {
        self.used.on(now)
    }

    pub fn may_use_more(&self, now: Timestamp) -> bool {
        self.used_on(now) < self.duty.tokens_a_day
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Duty {
    pub text: String,
    /// `None` if only an event starts a round.
    pub timer: Option<Timer>,
    /// A pushed branch that starts with this starts a round.
    #[serde(default)]
    pub pushed: Option<String>,
    /// The first folder is where it works. It is told about the others.
    #[serde(default)]
    pub works_on: Vec<Place>,
    /// How many agents it may have started at one time.
    #[serde(default)]
    pub may_start: u32,
    /// `None` is the group's default route.
    #[serde(default)]
    pub route: Option<RouteId>,
    pub tokens_a_day: u64,
}

impl Duty {
    /// The machine and folder its chat starts in. `None` if it has no folder.
    pub fn folder(&self) -> Option<(&MachineId, &str)> {
        self.works_on
            .iter()
            .find_map(|place| Some((&place.machine, place.folder.as_deref()?)))
    }

    /// The machines its rounds may run on: the one with its folder, or else each
    /// that it names. Empty if it names none, and then every machine may.
    pub fn machines(&self) -> BTreeSet<&MachineId> {
        match self.folder() {
            Some((machine, _)) => BTreeSet::from([machine]),
            None => self.works_on.iter().map(|place| &place.machine).collect(),
        }
    }

    pub fn may_run_on(&self, machine: &MachineId) -> bool {
        let machines = self.machines();
        machines.is_empty() || machines.contains(machine)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub machine: MachineId,
    /// An absolute path. `None` is the machine itself.
    pub folder: Option<String>,
}

/// Why a round starts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wake {
    Started,
    Timer,
    /// A person asked for a round now.
    RunNow,
    Resumed,
    /// A person wrote in its chat.
    Prompt,
    /// Something was said in a talk, first in this message. `None` is its start.
    Talk {
        talk: TalkId,
        since: Option<MessageId>,
    },
    /// A wake-up it set, with its note.
    Note(String),
    /// An agent it watches ended this round.
    Ended {
        agent: AgentId,
        round: PromptId,
        outcome: Outcome,
    },
    Pushed {
        branch: String,
    },
}

impl Wake {
    /// Whether a round for this one is also a round for the other.
    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Talk { talk, .. }, Self::Talk { talk: other, .. }) => talk == other,
            _ => self == other,
        }
    }

    /// A person asked for the round, so it starts although the agent is paused or
    /// rests.
    pub fn is_asked_for(&self) -> bool {
        matches!(self, Self::RunNow)
    }

    /// The agent does its duty in the round, and does not only react to something.
    pub fn is_for_the_duty(&self) -> bool {
        matches!(
            self,
            Self::Started | Self::Timer | Self::RunNow | Self::Resumed
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeUp {
    pub id: WakeUpId,
    pub at: Timestamp,
    pub note: String,
}

/// One machine starts this round, and no other.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub prompt: PromptId,
    pub machine: MachineId,
    pub at: Timestamp,
    /// Another machine may take the round on after this, if it has not begun.
    pub until: Timestamp,
    pub wakes: Vec<Wake>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub summary: String,
    #[serde(default)]
    pub nothing_to_do: bool,
}

/// Tokens used on one day in UTC.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub day: u64,
    pub tokens: u64,
}

impl Used {
    pub fn on(self, now: Timestamp) -> u64 {
        if self.day == day(now) { self.tokens } else { 0 }
    }

    /// Tokens of an earlier day change nothing.
    #[must_use]
    pub fn with(self, tokens: u64, now: Timestamp) -> Self {
        if day(now) < self.day {
            return self;
        }

        Self {
            day: day(now),
            tokens: self.on(now).saturating_add(tokens),
        }
    }
}

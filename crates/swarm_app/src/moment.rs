//! What the agents did on a day, and how they were at one moment of it.

use std::collections::BTreeSet;

use runtime_protocol::{
    app::Scope,
    id::{ChatId, GroupId, Timestamp},
};
use swarm_protocol::{
    agent::Wake,
    book::Book,
    history::{Outcome, Round, What},
    id::{AgentId, TalkId},
    time::{DAY, MINUTE},
};

/// How many parts of a day the activity is counted for.
pub const PARTS: usize = 96;
pub const PART: u64 = DAY / PARTS as u64;
/// How long a message shows on the map after it was said.
const SAID_FOR: u64 = 5 * MINUTE;

/// Which groups show. `None` is all of them.
pub type Filter = Option<Option<GroupId>>;

pub fn shows(filter: Filter, scope: Scope) -> bool {
    match (filter, scope) {
        (None, _) | (_, Scope::Network) => true,
        (Some(only), Scope::Group(group)) => only == group,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Happening {
    pub at: Timestamp,
    /// `None` is a person, or a chat without a duty.
    pub agent: Option<AgentId>,
    pub what: Happened,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Person,
    Agent(AgentId),
    /// A chat without a duty.
    Chat,
}

impl By {
    fn of(agent: Option<AgentId>, chat: Option<ChatId>) -> Self {
        match (agent, chat) {
            (Some(agent), _) => Self::Agent(agent),
            (None, Some(_)) => Self::Chat,
            (None, None) => Self::Person,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Happened {
    Started {
        by: By,
    },
    Round {
        outcome: Outcome,
        summary: String,
    },
    Changed {
        by: By,
        what: What,
    },
    Said {
        by: By,
        talk: TalkId,
        to: BTreeSet<AgentId>,
        text: String,
    },
    Deleted,
}

/// Everything on the day that begins at `start`, newest first.
pub fn happenings(book: &Book, start: Timestamp, filter: Filter) -> Vec<Happening> {
    let mut found = Vec::new();
    for (agent, kept) in &book.agents {
        if shows(filter, kept.scope) {
            let by = By::of(kept.value.started_by, kept.value.started_by_chat);
            found.push(started(*agent, by, kept.value.started_at));
        }
    }

    for (agent, kept) in &book.gone {
        if shows(filter, kept.scope) {
            let by = By::of(kept.value.started_by, kept.value.started_by_chat);
            found.push(started(*agent, by, kept.value.started_at));
            found.push(Happening {
                at: kept.value.at,
                agent: Some(*agent),
                what: Happened::Deleted,
            });
        }
    }

    for (agent, rounds) in &book.rounds {
        for kept in rounds.values() {
            if shows(filter, kept.scope) {
                found.push(Happening {
                    at: kept.value.ended_at,
                    agent: Some(*agent),
                    what: Happened::Round {
                        outcome: kept.value.outcome,
                        summary: kept.value.summary.clone(),
                    },
                });
            }
        }
    }

    for kept in book.events.values() {
        if shows(filter, kept.scope) {
            found.push(Happening {
                at: kept.value.at,
                agent: Some(kept.value.agent),
                what: Happened::Changed {
                    by: By::of(kept.value.by, kept.value.by_chat),
                    what: kept.value.what,
                },
            });
        }
    }

    for (talk, messages) in &book.messages {
        let Some(members) = book.talk(*talk).map(|talk| &talk.members) else {
            continue;
        };

        for kept in messages.values() {
            if shows(filter, kept.scope) {
                let from = kept.value.from;
                let to = members.iter().filter(|member| Some(**member) != from);
                found.push(Happening {
                    at: kept.value.at,
                    agent: from,
                    what: Happened::Said {
                        by: By::of(from, kept.value.from_chat),
                        talk: *talk,
                        to: to.copied().collect(),
                        text: kept.value.text.clone(),
                    },
                });
            }
        }
    }

    let day = start.0..start.0 + DAY;
    found.retain(|happening| day.contains(&happening.at.0));
    found.sort_by_key(|happening| std::cmp::Reverse(happening.at));
    found
}

fn started(agent: AgentId, by: By, at: Timestamp) -> Happening {
    Happening {
        at,
        agent: Some(agent),
        what: Happened::Started { by },
    }
}

/// How much went on in each part of the day: rounds that ran, and what else
/// happened.
pub fn activity(book: &Book, start: Timestamp, filter: Filter) -> [u32; PARTS] {
    let mut parts = [0; PARTS];
    let rounds = book.rounds.values().flat_map(|rounds| rounds.values());
    for round in rounds.filter(|round| shows(filter, round.scope)) {
        for (at, count) in (start.0..).step_by(PART as usize).zip(&mut parts) {
            if round.value.started_at.0 < at + PART && round.value.ended_at.0 >= at {
                *count += 1;
            }
        }
    }

    for happening in happenings(book, start, filter) {
        if !matches!(happening.what, Happened::Round { .. }) {
            parts[((happening.at.0 - start.0) / PART) as usize] += 1;
        }
    }

    parts
}

/// An agent as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub agent: AgentId,
    pub name: String,
    pub group: Option<GroupId>,
    pub started_by: Option<AgentId>,
    pub doing: Doing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    ReadingAMessage,
    CheckingTheTimer,
    Working,
    RoundFailed,
    Paused,
    Waiting,
}

impl Doing {
    pub fn words(self) -> &'static str {
        match self {
            Self::ReadingAMessage => "Reading a message",
            Self::CheckingTheTimer => "Checking the timer",
            Self::Working => "Working",
            Self::RoundFailed => "Round failed",
            Self::Paused => "Paused",
            Self::Waiting => "Waiting",
        }
    }
}

/// The agents there were at a moment, oldest first.
pub fn agents_at(book: &Book, moment: Timestamp, filter: Filter) -> Vec<Seen> {
    let there = book
        .agents
        .iter()
        .filter(|(_, kept)| {
            let agent = &kept.value;
            let archived = agent.archived.as_ref().filter(|_| agent.is_archived());
            let was_archived = archived.is_some_and(|archived| archived.at <= moment);
            shows(filter, kept.scope) && agent.started_at <= moment && !was_archived
        })
        .map(|(id, kept)| {
            let agent = &kept.value;
            (*id, agent.name.clone(), kept.group(), agent.started_by)
        });
    let gone = book
        .gone
        .iter()
        .filter(|(_, kept)| {
            let was_there = kept.value.started_at <= moment && moment < kept.value.at;
            shows(filter, kept.scope) && was_there
        })
        .map(|(id, kept)| {
            let agent = &kept.value;
            (*id, agent.name.clone(), kept.group(), agent.started_by)
        });
    let mut seen: Vec<Seen> = there
        .chain(gone)
        .map(|(agent, name, group, started_by)| Seen {
            agent,
            name,
            group,
            started_by,
            doing: doing(book, agent, moment),
        })
        .collect();
    seen.sort_by_key(|seen| seen.agent);
    seen
}

fn doing(book: &Book, agent: AgentId, moment: Timestamp) -> Doing {
    let rounds = book.rounds.get(&agent);
    let rounds = rounds.into_iter().flat_map(|rounds| rounds.values());
    let last = rounds
        .map(|kept| &kept.value)
        .filter(|round| round.started_at <= moment)
        .max_by_key(|round| round.started_at);
    if let Some(round) = last.filter(|round| moment < round.ended_at) {
        return why(round);
    }

    let events = book.events.values().map(|kept| &kept.value);
    let switched = events
        .filter(|event| event.agent == agent && event.at <= moment)
        .filter(|event| !matches!(event.what, What::DutyChanged | What::RouteChanged { .. }))
        .max_by_key(|event| event.at);
    if switched.is_some_and(|event| event.what != What::Resumed) {
        return Doing::Paused;
    }

    if last.is_some_and(|round| round.outcome == Outcome::Failed) {
        Doing::RoundFailed
    } else {
        Doing::Waiting
    }
}

fn why(round: &Round) -> Doing {
    match round.wakes.first() {
        Some(Wake::Talk { .. } | Wake::Prompt) => Doing::ReadingAMessage,
        Some(Wake::Timer) => Doing::CheckingTheTimer,
        _ => Doing::Working,
    }
}

/// Two agents that talk, and what one of them said last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said {
    pub talk: TalkId,
    pub from: AgentId,
    pub to: AgentId,
    pub text: String,
}

/// What was said in each talk shortly before a moment.
pub fn said_at(book: &Book, moment: Timestamp, filter: Filter) -> Vec<Said> {
    let since = moment.0.saturating_sub(SAID_FOR);
    let mut found = Vec::new();
    for (id, messages) in &book.messages {
        let Some(talk) = book.talks.get(id).filter(|kept| shows(filter, kept.scope)) else {
            continue;
        };

        let mut newest: Vec<_> = messages.values().rev().map(|kept| &kept.value).collect();
        newest.retain(|message| message.at <= moment && message.at.0 > since);
        newest.sort_by_key(|message| std::cmp::Reverse(message.at));
        let mut by_agents = newest
            .iter()
            .filter_map(|message| message.from.map(|from| (from, message)));
        let Some((from, last)) = by_agents.next() else {
            continue;
        };

        let other = by_agents.map(|(from, _)| from).find(|other| *other != from);
        let mut members = talk.value.members.iter().copied();
        let to = other.or_else(|| members.find(|member| *member != from));
        if let Some(to) = to {
            found.push(Said {
                talk: *id,
                from,
                to,
                text: last.text.clone(),
            });
        }
    }

    found
}

/// As [`said_at`], only for talks that go on.
pub fn said_now(book: &Book, now: Timestamp, filter: Filter) -> Vec<Said> {
    let mut said = said_at(book, now, filter);
    said.retain(|said| {
        let talk = book.talk(said.talk);
        talk.is_some_and(|talk| talk.ended.is_none())
    });
    said
}

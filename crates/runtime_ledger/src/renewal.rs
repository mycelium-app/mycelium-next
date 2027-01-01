//! The right to run chats, as the machine that runs them keeps it.
//!
//! Every moment is a time since some fixed point on this machine. Use a clock
//! that counts time asleep, such as `CLOCK_BOOTTIME`, or a machine that wakes
//! up believes it may still run.

use std::{collections::BTreeMap, time::Duration};

use runtime_protocol::{
    id::{ChatId, GroupId, Term},
    settings::PlaceChoice,
};
use serde::{Deserialize, Serialize};

use crate::facts::{Chat, WhenCutOff};

pub const RENEW_EVERY: Duration = Duration::from_secs(10);
pub const PAUSE_AFTER: Duration = Duration::from_secs(20);
pub const STOP_AFTER: Duration = Duration::from_secs(30);

/// Asks for the right to go on running this machine's chats.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RenewalRequest {
    /// The last state of the ledger this machine acts on.
    pub seen: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renewal {
    /// The state of the ledger this was read from.
    pub at: u64,
    /// Every chat this machine owns. `None` if nothing changed since `seen`.
    pub chats: Option<Vec<OwnedChat>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnedChat {
    pub chat: ChatId,
    pub term: Term,
    /// `None` from a control plane node with an older version.
    #[serde(default)]
    pub kind: Option<ChatKind>,
    /// What a person chose for it.
    #[serde(default)]
    pub place: PlaceChoice,
    /// See [`Chat::answers_since`].
    #[serde(default)]
    pub answers_since: Option<Term>,
    pub stops_when_cut_off: bool,
}

/// What a chat was created as. With the settings it decides the policy, so the chat's log
/// has to say the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatKind {
    pub group: Option<GroupId>,
    /// See [`Chat::has_folder`].
    pub has_folder: Option<bool>,
}

impl OwnedChat {
    pub fn new(id: ChatId, chat: &Chat) -> Self {
        Self {
            chat: id,
            term: chat.term,
            kind: Some(ChatKind {
                group: chat.group,
                has_folder: chat.has_folder,
            }),
            place: chat.place.clone(),
            answers_since: chat.answers_since,
            stops_when_cut_off: chat.when_cut_off != WhenCutOff::KeepsRunning,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MayRun {
    Yes,
    /// Pause the agent and its commands. They may go on if contact returns.
    Pause,
    /// Stop the agent. Another machine may have the chat.
    No,
}

/// When a renewal was asked for. Pass it back with the answer.
#[derive(Clone, Copy, Debug)]
pub struct Asked {
    number: u64,
    at: Duration,
}

/// What this machine may run. Store the serialised form after each change, so
/// that chats which keep working offline survive a restart without contact.
/// Discard it when this machine joins a network or starts one over: it only
/// makes sense in the network it came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RightToRun {
    seen: Option<u64>,
    chats: Vec<OwnedChat>,
    given_up: BTreeMap<ChatId, Term>,
    #[serde(skip)]
    asked: u64,
    #[serde(skip)]
    answered: u64,
    #[serde(skip)]
    renewed_at: Option<Duration>,
}

impl RightToRun {
    pub fn ask(&mut self, now: Duration) -> (Asked, RenewalRequest) {
        self.asked += 1;
        let asked = Asked {
            number: self.asked,
            at: now,
        };
        (asked, RenewalRequest { seen: self.seen })
    }

    /// Takes an answer in. One that arrives after the answer to a later
    /// question, or that tells an older state of the ledger, is ignored.
    pub fn renewed(&mut self, asked: Asked, renewal: Renewal) {
        if asked.number <= self.answered || Some(renewal.at) < self.seen {
            return;
        }

        self.answered = asked.number;
        self.renewed_at = Some(asked.at);
        self.seen = Some(renewal.at);
        if let Some(chats) = renewal.chats {
            self.given_up.retain(|chat, given_up| {
                let is_owned = chats.iter().any(|now| now.chat == *chat);
                let was_owned = self
                    .chats
                    .iter()
                    .any(|before| before.chat == *chat && before.term >= *given_up);
                is_owned || !was_owned
            });
            self.chats = chats;
        }
    }

    /// This machine has stopped the chat for good, so another can have it. Call
    /// it before telling anyone that the chat can move. To run the chat again,
    /// this machine has to become its owner in a later term. Giving up an
    /// earlier term afterwards changes nothing, and a renewal does not have to
    /// name the chat first.
    pub fn give_up(&mut self, chat: ChatId, term: Term) {
        let given_up = self.given_up.entry(chat).or_insert(term);
        *given_up = term.max(*given_up);
    }

    /// The [`Facts::at`](crate::Facts::at) that names every chat of this machine in its term.
    pub fn seen(&self) -> Option<u64> {
        self.seen
    }

    /// The chats this machine owns and has not given up.
    pub fn chats(&self) -> impl Iterator<Item = &OwnedChat> {
        self.chats.iter().filter(|owned| {
            self.given_up
                .get(&owned.chat)
                .is_none_or(|given_up| owned.term > *given_up)
        })
    }

    pub fn may_run(&self, chat: ChatId, term: Term, now: Duration) -> MayRun {
        let owned = self
            .chats()
            .find(|owned| owned.chat == chat && owned.term == term);
        match owned {
            None => MayRun::No,
            Some(owned) if !owned.stops_when_cut_off => MayRun::Yes,
            Some(_) => self.contact(now),
        }
    }

    /// The first moment at which [`RightToRun::may_run`] can change by itself.
    pub fn pauses_at(&self) -> Option<Duration> {
        self.renewed_at.map(|at| at + PAUSE_AFTER)
    }

    fn contact(&self, now: Duration) -> MayRun {
        let Some(renewed_at) = self.renewed_at else {
            return MayRun::No;
        };
        match now.saturating_sub(renewed_at) {
            age if age < PAUSE_AFTER => MayRun::Yes,
            age if age < STOP_AFTER => MayRun::Pause,
            _ => MayRun::No,
        }
    }
}

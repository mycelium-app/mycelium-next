use std::{cmp::Reverse, collections::BTreeMap};

use runtime_protocol::{
    account::ChoiceState,
    id::{HarnessId, MachineId, Timestamp},
    settings::{Handover, Percent, RouteChoice, RouteStep},
};

use crate::{Network, Usage, usage::Standing};

const STAY_MS: u64 = 60 * 60 * 1000;
const SHORT_RATE_LIMIT_MS: u64 = 5 * 60 * 1000;
const USABLE_FIRST: [ChoiceState; 5] = [
    ChoiceState::Available,
    ChoiceState::NearLimit,
    ChoiceState::UsedUp,
    ChoiceState::NoLongerOffered,
    ChoiceState::SignedOut,
];

/// Where a chat runs, and as what.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Placement {
    pub machine: MachineId,
    pub choice: RouteChoice,
}

/// Where a chat runs now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    pub placement: Placement,
    pub last_active: Timestamp,
    /// The agent waits for a person's answer, so the chat cannot move.
    pub waiting_for_answer: bool,
}

/// What a chat may use, already limited to what its group allows.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    pub steps: &'a [RouteStep],
    pub machines: &'a [MachineId],
    /// Why a harness cannot start for this chat on a machine: its policy cannot be
    /// enforced there, or a setting keeps it off. For a person to read.
    pub cannot_enforce: &'a BTreeMap<(MachineId, HarnessId), String>,
    pub now: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Obstacle {
    #[error("The machine is offline")]
    MachineOffline,
    #[error("The harness is not installed on this machine")]
    HarnessMissing,
    #[error("The account no longer exists")]
    AccountMissing,
    #[error("The harness cannot use this account")]
    AccountNotAccepted,
    #[error("The account is signed out on this machine")]
    SignedOut,
    #[error("The provider refused the API key of this account")]
    KeyRefused,
    #[error("The account does not offer this model")]
    ModelNotOffered,
    #[error("The agent cannot start here: {0}")]
    CannotEnforce(String),
    #[error("The provider is limiting requests")]
    RateLimited { until: Timestamp },
    #[error("The account has no usage left")]
    UsedUp { until: Timestamp },
}

/// Nothing fits at the moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    /// When to ask again. `None` until something other than usage changes.
    pub until: Option<Timestamp>,
    pub obstacles: Vec<(Placement, Obstacle)>,
}

/// What a chat with a turn in progress does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    CarryOn,
    HandOver { to: Placement, when: When },
    Pause(Wait),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    AfterThisStep,
    Now,
}

#[derive(Debug)]
pub struct Router<'a> {
    pub network: &'a Network,
    pub usage: &'a Usage,
    pub handover: Handover,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Room {
    Enough,
    NearLimit,
}

type Fit = Result<(Room, Percent), Obstacle>;

struct Candidate {
    placement: Placement,
    step: usize,
    fit: Fit,
}

impl Router<'_> {
    /// Where a chat runs its next turn. `current` is where it ran the last one.
    pub fn choose(
        &self,
        request: &Request<'_>,
        current: Option<&Current>,
    ) -> Result<Placement, Wait> {
        let candidates = self.candidates(request);
        let here = current.map(|current| &current.placement);
        let fit_here = here.and_then(|here| fit_of(&candidates, here));
        if let (Some(current), Some(fit)) = (current, fit_here) {
            let cache_may_help = request.now.0 < current.last_active.0.saturating_add(STAY_MS);
            let has_room = matches!(fit, Ok((Room::Enough, _)));
            if has_room && cache_may_help {
                return Ok(current.placement.clone());
            }

            if is_short_rate_limit(fit, request.now) {
                return Err(wait(candidates, here));
            }
        }

        let better = with_more_left(&candidates, fit_here);
        if let Some(best) = self.best(better, Room::Enough, here) {
            return Ok(best);
        }

        if let (Some(here), Some(Ok(_))) = (here, fit_here) {
            return Ok(here.clone());
        }

        self.best(candidates.iter(), Room::NearLimit, here)
            .ok_or_else(|| wait(candidates, None))
    }

    /// Whether a chat may go on where it is.
    pub fn review(&self, request: &Request<'_>, current: &Current) -> Verdict {
        if current.waiting_for_answer {
            return Verdict::CarryOn;
        }

        let candidates = self.candidates(request);
        let here = &current.placement;
        let fit_here = fit_of(&candidates, here);
        match fit_here {
            Some(Ok((Room::Enough, _))) => return Verdict::CarryOn,
            Some(Ok((Room::NearLimit, _))) => {
                let better = with_more_left(&candidates, fit_here);
                return match self.best(better, Room::Enough, Some(here)) {
                    Some(to) => Verdict::HandOver {
                        to,
                        when: When::AfterThisStep,
                    },
                    None => Verdict::CarryOn,
                };
            }
            Some(fit) if is_short_rate_limit(fit, request.now) => {
                return Verdict::Pause(wait(candidates, Some(here)));
            }
            _ => {}
        }

        let to = self
            .best(candidates.iter(), Room::Enough, Some(here))
            .or_else(|| self.best(candidates.iter(), Room::NearLimit, Some(here)));
        match to {
            Some(to) => Verdict::HandOver {
                to,
                when: When::Now,
            },
            None => Verdict::Pause(wait(candidates, None)),
        }
    }

    /// The best state of a choice on any of `machines`, whatever a chat's policy
    /// says. Never [`ChoiceState::InUse`].
    pub fn state_of(
        &self,
        choice: &RouteChoice,
        machines: &[MachineId],
        now: Timestamp,
    ) -> ChoiceState {
        let request = Request {
            steps: &[],
            machines,
            cannot_enforce: &BTreeMap::new(),
            now,
        };
        let states: Vec<ChoiceState> = machines
            .iter()
            .map(|machine| {
                let placement = Placement {
                    machine: machine.clone(),
                    choice: choice.clone(),
                };
                state_of_fit(&self.fit(&placement, &request))
            })
            .collect();
        USABLE_FIRST
            .into_iter()
            .find(|state| states.contains(state))
            .unwrap_or(ChoiceState::NoMachine)
    }

    fn candidates(&self, request: &Request<'_>) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        for (step, choices) in request.steps.iter().enumerate() {
            for choice in &choices.choices {
                for machine in request.machines {
                    let placement = Placement {
                        machine: machine.clone(),
                        choice: choice.clone(),
                    };
                    let fit = self.fit(&placement, request);
                    candidates.push(Candidate {
                        placement,
                        step,
                        fit,
                    });
                }
            }
        }

        candidates
    }

    fn fit(&self, placement: &Placement, request: &Request<'_>) -> Fit {
        self.network.check(placement)?;
        let choice = &placement.choice;
        let place = (placement.machine.clone(), choice.harness.clone());
        if let Some(rule) = request.cannot_enforce.get(&place) {
            return Err(Obstacle::CannotEnforce(rule.clone()));
        }

        let standing =
            self.usage
                .standing(choice.account, &choice.model, &self.handover, request.now);
        match standing {
            Standing::Room { left } => Ok((Room::Enough, left)),
            Standing::NearLimit { left } => Ok((Room::NearLimit, left)),
            Standing::RateLimited { until } => Err(Obstacle::RateLimited { until }),
            Standing::UsedUp { until } => Err(Obstacle::UsedUp { until }),
        }
    }

    fn best<'a>(
        &self,
        candidates: impl Iterator<Item = &'a Candidate>,
        room: Room,
        here: Option<&Placement>,
    ) -> Option<Placement> {
        let fitting = candidates.filter_map(|candidate| {
            let (candidate_room, left) = candidate.fit.as_ref().ok()?;
            (*candidate_room == room).then_some((candidate, left))
        });
        let best = fitting.min_by_key(|(candidate, left)| {
            let Placement { machine, choice } = &candidate.placement;
            let moves_machine = here.is_some_and(|here| here.machine != *machine);
            let chats_after = self.network.chats_on_account(choice.account) + 1;
            let left_for_each_chat = left.0 as usize / chats_after;
            (
                candidate.step,
                moves_machine,
                Reverse(left_for_each_chat),
                self.network.chats_on_machine(machine),
                &candidate.placement,
            )
        });
        best.map(|(candidate, _)| candidate.placement.clone())
    }
}

/// Those with more left than an account near its limit, so that a chat
/// only leaves one for a better one.
fn with_more_left<'a>(
    candidates: &'a [Candidate],
    here: Option<&Fit>,
) -> impl Iterator<Item = &'a Candidate> {
    let left_here = match here {
        Some(Ok((Room::NearLimit, left))) => Some(*left),
        _ => None,
    };
    candidates.iter().filter(move |candidate| {
        left_here
            .is_none_or(|left_here| matches!(&candidate.fit, Ok((_, left)) if *left > left_here))
    })
}

fn fit_of<'a>(candidates: &'a [Candidate], placement: &Placement) -> Option<&'a Fit> {
    candidates
        .iter()
        .find(|candidate| candidate.placement == *placement)
        .map(|candidate| &candidate.fit)
}

fn state_of_fit(fit: &Fit) -> ChoiceState {
    match fit {
        Ok((Room::Enough, _)) => ChoiceState::Available,
        Ok((Room::NearLimit, _)) => ChoiceState::NearLimit,
        Err(Obstacle::UsedUp { .. } | Obstacle::RateLimited { .. }) => ChoiceState::UsedUp,
        Err(Obstacle::ModelNotOffered | Obstacle::AccountMissing) => ChoiceState::NoLongerOffered,
        Err(Obstacle::SignedOut | Obstacle::KeyRefused) => ChoiceState::SignedOut,
        Err(
            Obstacle::MachineOffline
            | Obstacle::HarnessMissing
            | Obstacle::AccountNotAccepted
            | Obstacle::CannotEnforce(_),
        ) => ChoiceState::NoMachine,
    }
}

fn is_short_rate_limit(fit: &Fit, now: Timestamp) -> bool {
    matches!(fit, Err(Obstacle::RateLimited { until }) if until.0 <= now.0.saturating_add(SHORT_RATE_LIMIT_MS))
}

/// Waits for `only`, or for whichever option is free first.
fn wait(candidates: Vec<Candidate>, only: Option<&Placement>) -> Wait {
    let obstacles: Vec<(Placement, Obstacle)> = candidates
        .into_iter()
        .filter(|candidate| only.is_none_or(|only| candidate.placement == *only))
        .filter_map(|candidate| Some((candidate.placement, candidate.fit.err()?)))
        .collect();
    let until = obstacles
        .iter()
        .filter_map(|(_, obstacle)| match obstacle {
            Obstacle::RateLimited { until } | Obstacle::UsedUp { until } => Some(*until),
            _ => None,
        })
        .min();
    Wait { until, obstacles }
}

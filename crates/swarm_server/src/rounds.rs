//! When a round starts and what is kept of it.

use std::collections::BTreeSet;

use runtime_protocol::{
    app::Change,
    id::{ChatId, MachineId, Mark, PromptId, Timestamp},
};
use swarm_protocol::{
    agent::{Agent, Claim, Heads, Wake},
    book::{Book, Kept},
    draft::Draft,
    history::{Outcome, Round},
    id::AgentId,
    key::Key,
    time::{DAY, MINUTE},
};

use crate::turns::{Ending, Turn};

/// How long a machine has to start a round it claimed.
const TIME_TO_START: u64 = 2 * MINUTE;
const KEPT_FOR: u64 = 30 * DAY;
const MOST_ROUNDS_OF_AN_AGENT: usize = 200;
const MOST_MESSAGES_OF_A_TALK: usize = 500;
/// A message can arrive before the talk it starts.
const TIME_TO_ARRIVE: u64 = 5 * MINUTE;
const LONGEST_SUMMARY: usize = 200;
/// What the store takes in one write.
const MOST_CHANGES: usize = 100;

/// Why the agent should start a round now. Empty if it should not.
///
/// `is_still` says that its chat has no turn.
pub fn due(book: &Book, id: AgentId, is_still: bool, now: Timestamp) -> Vec<Wake> {
    let Some(kept) = book.agents.get(&id) else {
        return Vec::new();
    };

    let agent = &kept.value;
    let is_free = is_still && agent.claim.is_none() && !agent.stopping && !agent.is_archived();
    let is_held_back = agent.paused || book.rests_until(id, now).is_some();
    let is_allowed = book.choices(kept.group()).on
        && agent.may_use_more(now)
        && book.may_use_more(now)
        && (!is_held_back || agent.waiting.iter().any(Wake::is_asked_for));
    if !is_free || !is_allowed {
        return Vec::new();
    }

    let mut wakes = agent.waiting.clone();
    let notes = agent.wake_ups.iter().filter(|wake_up| wake_up.at <= now);
    wakes.extend(notes.map(|wake_up| Wake::Note(wake_up.note.clone())));
    if agent.next_at.is_some_and(|at| at <= now) {
        wakes.push(Wake::Timer);
    }

    wakes
}

/// Takes the round on for this machine. Only one machine can write this, and none
/// that the duty leaves out.
pub fn claim(
    book: &Book,
    id: AgentId,
    wakes: Vec<Wake>,
    prompt: PromptId,
    machine: &MachineId,
    now: Timestamp,
) -> Vec<Change> {
    let mut draft = Draft::new(book);
    let agent = draft.agent(id);
    if let Some(agent) = agent.filter(|agent| agent.duty.may_run_on(machine)) {
        agent.waiting.clear();
        agent.wake_ups.retain(|wake_up| wake_up.at > now);
        agent.report = None;
        if agent.next_at.is_some_and(|at| at <= now) {
            agent.next_at = agent.duty.timer.map(|timer| timer.next_after(now));
        }

        agent.claim = Some(Claim {
            prompt,
            machine: machine.clone(),
            at: now,
            until: Timestamp(now.0 + TIME_TO_START),
            wakes,
        });
    }

    draft.finish()
}

/// Whether this machine is to send the prompt of a claimed round that is not in
/// the chat. Another machine has its time first.
pub fn may_start(claim: &Claim, machine: &MachineId, now: Timestamp) -> bool {
    claim.machine == *machine || claim.until <= now
}

/// Takes a round on that another machine claimed and did not start in time.
pub fn take_over(book: &Book, id: AgentId, machine: &MachineId, now: Timestamp) -> Vec<Change> {
    let mut draft = Draft::new(book);
    let agent = draft.agent(id);
    let agent = agent.filter(|agent| agent.duty.may_run_on(machine));
    if let Some(claim) = agent.and_then(|agent| agent.claim.as_mut())
        && claim.until <= now
    {
        claim.machine = machine.clone();
        claim.until = Timestamp(now.0 + TIME_TO_START);
    }

    draft.finish()
}

/// Keeps the turns that ended in the history, up to `mark` in the agent's chat.
/// It is `None` if more of them follow. Whoever watches the agent gets a round.
pub fn account(
    book: &Book,
    id: AgentId,
    turns: &[Turn],
    mark: Option<Mark>,
    now: Timestamp,
) -> Vec<Change> {
    let Some(kept) = book.agents.get(&id) else {
        return Vec::new();
    };

    let mut draft = Draft::new(book);
    let mut previous = newest_round(book, id).cloned();
    let mut did_its_duty = false;
    for turn in turns {
        let is_kept = book
            .rounds
            .get(&id)
            .is_some_and(|rounds| rounds.contains_key(&turn.prompt()));
        let Some(agent) = draft.agent(id).filter(|_| !is_kept) else {
            continue;
        };

        let claimed = agent
            .claim
            .take_if(|claim| turn.prompts.contains(&claim.prompt));
        if claimed.is_none() && turn.ending == Ending::Withdrawn {
            continue;
        }

        let round = round(agent, turn, claimed);
        did_its_duty |= round.wakes.iter().any(Wake::is_for_the_duty);
        if let Some(tokens) = round.tokens {
            agent.used = agent.used.with(tokens, turn.ended_at);
        }

        draft.put(kept.scope, Key::Round(id, turn.prompt()), &round);
        if is_news(&round, previous.as_ref()) {
            tell_watchers(&mut draft, kept, id, turn.prompt(), round.outcome);
        }

        previous = Some(round);
    }

    if let Some(agent) = draft.agent(id) {
        agent.accounted = mark.or(agent.accounted);
        agent.stopping = false;
        if did_its_duty && agent.next_at.is_some_and(|at| at <= now) {
            agent.next_at = agent.duty.timer.map(|timer| timer.next_after(now));
        }
    }

    draft.finish()
}

/// Ends a round that did not begin.
pub fn give_up(
    book: &Book,
    id: AgentId,
    outcome: Outcome,
    reason: &str,
    now: Timestamp,
) -> Vec<Change> {
    let Some(kept) = book.agents.get(&id) else {
        return Vec::new();
    };

    let mut draft = Draft::new(book);
    let Some(claim) = draft.agent(id).and_then(|agent| {
        agent.stopping = false;
        agent.claim.take()
    }) else {
        return Vec::new();
    };

    let round = Round {
        started_at: claim.at,
        ended_at: now,
        chat: kept.value.chat,
        wakes: claim.wakes,
        outcome,
        summary: first_line(reason),
        tokens: None,
    };
    let previous = newest_round(book, id);
    draft.put(kept.scope, Key::Round(id, claim.prompt), &round);
    if is_news(&round, previous) {
        tell_watchers(&mut draft, kept, id, claim.prompt, round.outcome);
    }

    draft.finish()
}

/// Notes that nothing is left to stop.
pub fn has_stopped(book: &Book, id: AgentId) -> Vec<Change> {
    let mut draft = Draft::new(book);
    if let Some(agent) = draft.agent(id) {
        agent.stopping = false;
    }

    draft.finish()
}

/// Notes which machine has the chat.
pub fn has_chat(book: &Book, id: AgentId, chat: ChatId, machine: &MachineId) -> Vec<Change> {
    let mut draft = Draft::new(book);
    if let Some(agent) = draft.agent(id).filter(|agent| agent.chat == chat) {
        agent.chat_on = Some(machine.clone());
    }

    draft.finish()
}

/// Gives the agent another chat, because its chat is on a machine that the duty
/// leaves out.
pub fn leave_machine(book: &Book, id: AgentId, old: ChatId, new: ChatId) -> Vec<Change> {
    let has_to_leave = book.agent(id).is_some_and(Agent::has_to_leave);
    if has_to_leave {
        new_chat(book, id, old, new)
    } else {
        Vec::new()
    }
}

/// Ends the round of an agent that has to leave a machine, because that one has been
/// offline for long. It may have begun, so no other machine starts it again.
pub fn give_up_on_machine(
    book: &Book,
    id: AgentId,
    claimed: PromptId,
    now: Timestamp,
) -> Vec<Change> {
    let is_left = book.agent(id).is_some_and(|agent| {
        let claim = agent.claim.as_ref();
        agent.has_to_leave() && claim.is_some_and(|claim| claim.prompt == claimed)
    });
    if is_left {
        let reason = "Its machine went offline, and its duty does not name it any more.";
        give_up(book, id, Outcome::Failed, reason, now)
    } else {
        Vec::new()
    }
}

/// Gives the agent another chat in place of this one. A round that was claimed starts
/// there.
pub fn new_chat(book: &Book, id: AgentId, old: ChatId, new: ChatId) -> Vec<Change> {
    let mut draft = Draft::new(book);
    if let Some(agent) = draft.agent(id).filter(|agent| agent.chat == old) {
        agent.old_chats.push(old);
        agent.chat = new;
        agent.chat_on = None;
        agent.chat_route = agent.duty.route;
        agent.accounted = None;
        agent.stopping = false;
    }

    draft.finish()
}

/// Notes that the chat was told the route of the duty.
pub fn has_route(book: &Book, id: AgentId) -> Vec<Change> {
    let mut draft = Draft::new(book);
    if let Some(agent) = draft.agent(id) {
        agent.chat_route = agent.duty.route;
    }

    draft.finish()
}

/// Notes the newest commits of the branches a duty waits for. A new one starts a
/// round, but not those that were there when it first looked.
pub fn see_heads(book: &Book, id: AgentId, heads: Heads) -> Vec<Change> {
    let mut draft = Draft::new(book);
    if let Some(agent) = draft.agent(id) {
        let seen = agent.heads.replace(heads.clone());
        for (branch, commit) in heads {
            let is_new = seen
                .as_ref()
                .is_some_and(|seen| seen.get(&branch) != Some(&commit));
            if is_new {
                agent.wake(Wake::Pushed { branch });
            }
        }
    }

    draft.finish()
}

fn round(agent: &mut Agent, turn: &Turn, claimed: Option<Claim>) -> Round {
    let report = agent.report.take();
    let nothing_to_do = report.as_ref().is_some_and(|report| report.nothing_to_do);
    let answer = first_line(&turn.answer);
    let said = report.map_or(answer, |report| first_line(&report.summary));
    let or = |otherwise: &str| {
        if said.is_empty() {
            otherwise.to_owned()
        } else {
            said.clone()
        }
    };
    let (outcome, summary) = match &turn.ending {
        Ending::Finished if nothing_to_do => (Outcome::NothingToDo, or("Nothing to do.")),
        Ending::Finished => (Outcome::Done, or("Ended without saying what it did.")),
        Ending::Stopped | Ending::Withdrawn => {
            (Outcome::Stopped, "Stopped before it was done.".to_owned())
        }
        Ending::Failed(reason) => (Outcome::Failed, first_line(reason)),
    };
    Round {
        started_at: turn.started_at,
        ended_at: turn.ended_at,
        chat: agent.chat,
        wakes: claimed.map_or_else(|| vec![Wake::Prompt], |claim| claim.wakes),
        outcome,
        summary,
        tokens: turn.tokens,
    }
}

fn newest_round(book: &Book, id: AgentId) -> Option<&Round> {
    let rounds = book.rounds.get(&id)?.values().map(|kept| &kept.value);
    rounds.max_by_key(|round| round.ended_at)
}

/// Watchers hear of a round once. They do not hear that a regular round found
/// nothing to do, or that the last failure happened again.
fn is_news(round: &Round, previous: Option<&Round>) -> bool {
    let is_routine = round.outcome == Outcome::NothingToDo
        && round.wakes.iter().all(|wake| *wake == Wake::Timer);
    let is_the_same_failure = round.outcome == Outcome::Failed
        && previous.is_some_and(|previous| {
            previous.outcome == Outcome::Failed && previous.summary == round.summary
        });
    !round.only_took_note() && !is_routine && !is_the_same_failure
}

fn tell_watchers(
    draft: &mut Draft<'_>,
    ended: &Kept<Agent>,
    id: AgentId,
    round: PromptId,
    outcome: Outcome,
) {
    let watchers: Vec<AgentId> = draft
        .book()
        .agents
        .iter()
        .filter(|(_, kept)| kept.scope == ended.scope && kept.value.watching.contains(&id))
        .map(|(watcher, _)| *watcher)
        .collect();
    for watcher in watchers {
        if let Some(watcher) = draft.agent(watcher) {
            watcher.wake(Wake::Ended {
                agent: id,
                round,
                outcome,
            });
        }
    }
}

/// Clears away what is too old to show. At most as much as one write takes, so
/// call it until it has nothing left.
pub fn tidy(book: &Book, now: Timestamp) -> Vec<Change> {
    let is_old = |at: Timestamp| at.0 + KEPT_FOR <= now.0;
    let mut draft = Draft::new(book);
    for (id, kept) in &book.gone {
        if is_old(kept.value.at) {
            draft.remove(kept.scope, Key::Gone(*id));
        }
    }

    for (id, kept) in &book.events {
        if is_old(kept.value.at) {
            draft.remove(kept.scope, Key::Event(*id));
        }
    }

    for (agent, rounds) in &book.rounds {
        let mut newest_first: Vec<_> = rounds.iter().collect();
        newest_first.sort_by_key(|(_, kept)| std::cmp::Reverse(kept.value.ended_at));
        for (position, (prompt, kept)) in newest_first.into_iter().enumerate() {
            let is_too_many = position >= MOST_ROUNDS_OF_AN_AGENT;
            if is_too_many || is_old(kept.value.ended_at) {
                draft.remove(kept.scope, Key::Round(*agent, *prompt));
            }
        }
    }

    let mut silent = BTreeSet::new();
    for (talk, kept) in &book.talks {
        if is_old(kept.value.last_at) {
            silent.insert(*talk);
            draft.remove(kept.scope, Key::Talk(*talk));
        }
    }

    for (talk, messages) in &book.messages {
        let is_gone = book.talk(*talk).is_none() && !book.is_unreadable(Key::Talk(*talk));
        for (position, (message, kept)) in messages.iter().rev().enumerate() {
            let is_left_over = is_gone && kept.value.at.0 + TIME_TO_ARRIVE <= now.0;
            let is_too_many = position >= MOST_MESSAGES_OF_A_TALK;
            if silent.contains(talk) || is_left_over || is_too_many {
                draft.remove(kept.scope, Key::Message(*talk, *message));
            }
        }
    }

    let mut changes = draft.finish();
    changes.truncate(MOST_CHANGES);
    changes
}

fn first_line(text: &str) -> String {
    let line = text
        .lines()
        .map(|line| line.trim_start_matches(['#', '*', '-', ' ']).trim())
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .trim_end_matches('*');
    let mut characters = line.chars();
    let start: String = characters.by_ref().take(LONGEST_SUMMARY).collect();
    if characters.next().is_some() {
        format!("{}…", start.trim_end())
    } else {
        start
    }
}

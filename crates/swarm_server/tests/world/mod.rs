#![allow(dead_code)]

use runtime_protocol::{
    app::Change,
    id::{ChatId, GroupId, MachineId, Mark, Position, PromptId, Term, Timestamp},
};
use swarm_protocol::{
    action::{Action, Actor, Start, act},
    agent::{Agent, Duty, Wake},
    book::Book,
    id::AgentId,
    time::{DAY, HOUR},
};
use swarm_server::{
    rounds::{account, claim, due},
    turns::{Ending, Turn},
};

/// Monday 28 December 2026, 14:00 UTC.
pub const NOW: Timestamp = Timestamp(20_815 * DAY + 14 * HOUR);

pub fn after(milliseconds: u64) -> Timestamp {
    Timestamp(NOW.0 + milliseconds)
}

pub fn mark(position: u64) -> Mark {
    Mark {
        position: Position(position),
        term: Term::FIRST,
    }
}

pub fn duty() -> Duty {
    Duty {
        text: "Keep every machine below 80% full.".into(),
        timer: None,
        pushed: None,
        works_on: Vec::new(),
        may_start: 0,
        route: None,
        tokens_a_day: 5_000_000,
    }
}

pub fn turn(prompt: PromptId, ending: Ending, answer: &str) -> Turn {
    Turn {
        prompts: vec![prompt],
        started_at: NOW,
        ended_at: NOW,
        ending,
        answer: answer.into(),
        tokens: Some(1000),
    }
}

/// What the store holds, as every machine reads it.
#[derive(Default)]
pub struct World {
    pub book: Book,
    version: u64,
}

impl World {
    pub fn write(&mut self, changes: &[Change]) {
        self.version += 1;
        self.book.apply(changes, self.version);
    }

    pub fn act(&mut self, by: Actor, action: &Action, now: Timestamp) {
        let changes = act(&self.book, by, action, now).unwrap();
        self.write(&changes);
    }

    pub fn person(&mut self, action: &Action) {
        self.act(Actor::Person, action, NOW);
    }

    pub fn start(&mut self, name: &str, duty: Duty) -> AgentId {
        self.start_by(Actor::Person, name, None, duty)
    }

    pub fn start_by(
        &mut self,
        by: Actor,
        name: &str,
        group: Option<GroupId>,
        duty: Duty,
    ) -> AgentId {
        let agent = AgentId::generate();
        let start = Start {
            agent,
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty,
            instructions: String::new(),
        };
        self.act(by, &Action::Start(Box::new(start)), NOW);
        agent
    }

    pub fn agent(&self, agent: AgentId) -> &Agent {
        self.book.agent(agent).unwrap()
    }

    pub fn due(&self, agent: AgentId, now: Timestamp) -> Vec<Wake> {
        due(&self.book, agent, true, now)
    }

    pub fn claim(&mut self, agent: AgentId, now: Timestamp) -> PromptId {
        let prompt = PromptId::generate();
        let wakes = self.due(agent, now);
        assert!(!wakes.is_empty(), "no round is due");
        let changes = claim(
            &self.book,
            agent,
            wakes,
            prompt,
            &MachineId::new("atlas"),
            now,
        );
        self.write(&changes);
        prompt
    }

    /// A whole round, which ends as given.
    pub fn round(&mut self, agent: AgentId, ending: Ending, now: Timestamp) -> PromptId {
        let prompt = self.claim(agent, now);
        let mut turn = turn(prompt, ending, "Freed 4 GB on atlas.");
        turn.started_at = now;
        turn.ended_at = now;
        self.account(agent, &[turn], now);
        prompt
    }

    pub fn account(&mut self, agent: AgentId, turns: &[Turn], now: Timestamp) {
        let changes = account(&self.book, agent, turns, Some(mark(9)), now);
        self.write(&changes);
    }

    pub fn has_round(&self, agent: AgentId, prompt: PromptId) -> bool {
        self.book
            .rounds
            .get(&agent)
            .is_some_and(|rounds| rounds.contains_key(&prompt))
    }
}

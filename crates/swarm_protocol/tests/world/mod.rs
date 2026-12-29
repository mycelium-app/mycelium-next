#![allow(dead_code)]

use std::collections::BTreeSet;

use runtime_protocol::id::{ChatId, GroupId, Timestamp};
use swarm_protocol::{
    action::{Action, Actor, NewTalk, Refusal, Say, Start, act},
    agent::{Agent, Duty},
    book::Book,
    id::{AgentId, MessageId, TalkId},
    settings::GroupChoices,
    time::{DAY, HOUR},
};

/// Monday 28 December 2026, 14:00 UTC.
pub const NOW: Timestamp = Timestamp(20_815 * DAY + 14 * HOUR);

/// What the store would hold after each action.
pub struct World {
    pub book: Book,
    pub now: Timestamp,
    version: u64,
}

pub fn world() -> World {
    World {
        book: Book::default(),
        now: NOW,
        version: 0,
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

impl World {
    pub fn act(&mut self, by: Actor, action: Action) -> Result<usize, Refusal> {
        let changes = act(&self.book, by, &action, self.now)?;
        self.version += 1;
        self.book.apply(&changes, self.version);
        Ok(changes.len())
    }

    pub fn person(&mut self, action: Action) {
        self.act(Actor::Person, action).unwrap();
    }

    pub fn refusal(&mut self, by: Actor, action: Action) -> String {
        self.act(by, action).unwrap_err().to_string()
    }

    pub fn start(&mut self, name: &str, group: Option<GroupId>, duty: Duty) -> AgentId {
        self.start_by(Actor::Person, name, group, duty).unwrap()
    }

    pub fn start_by(
        &mut self,
        by: Actor,
        name: &str,
        group: Option<GroupId>,
        duty: Duty,
    ) -> Result<AgentId, Refusal> {
        let agent = AgentId::generate();
        let start = Start {
            agent,
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty,
            instructions: String::new(),
        };
        self.act(by, Action::Start(Box::new(start)))?;
        Ok(agent)
    }

    pub fn talk(&mut self, by: Actor, members: &[AgentId]) -> Result<TalkId, Refusal> {
        let talk = TalkId::generate();
        let say = Say {
            message: MessageId::generate(),
            text: "Release harbour first?".into(),
            link: None,
            talk,
            start: Some(NewTalk {
                title: "Release harbour before billing?".into(),
                members: members.iter().copied().collect(),
            }),
        };
        self.act(by, Action::Say(Box::new(say)))?;
        Ok(talk)
    }

    pub fn say(&mut self, by: Actor, talk: TalkId, text: &str) -> Result<usize, Refusal> {
        let say = Say {
            message: MessageId::generate(),
            text: text.into(),
            link: None,
            talk,
            start: None,
        };
        self.act(by, Action::Say(Box::new(say)))
    }

    pub fn link(&mut self, group: Option<GroupId>, with: &[Option<GroupId>]) {
        let choices = GroupChoices {
            on: true,
            talks_with: with.iter().copied().collect::<BTreeSet<_>>(),
        };
        self.person(Action::ChangeGroup { group, choices });
    }

    pub fn agent(&self, agent: AgentId) -> &Agent {
        self.book.agent(agent).unwrap()
    }

    /// Takes away why it would start, as if a round had begun and ended.
    pub fn rest(&mut self, agent: AgentId) {
        let kept = self.book.agents.get_mut(&agent).unwrap();
        kept.value.waiting.clear();
    }
}

#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use runtime_protocol::{
    app::{Address, Record},
    id::{ChatId, GroupId, MachineId, PromptId, Timestamp},
    raw::RawJson,
};
use swarm_app::moment::{
    By, Doing, Happened, PART, activity, agents_at, happenings, said_at, said_now,
};
use swarm_protocol::{
    action::{Action, Actor, NewTalk, Say, Start, WithoutDuty, act},
    agent::{Duty, Place, Wake},
    book::Book,
    history::{Outcome, Round},
    id::{AgentId, MessageId, TalkId},
    key::Key,
    time::{DAY, HOUR, MINUTE},
};

/// Monday 28 December 2026, 00:00 UTC.
const TODAY: Timestamp = Timestamp(20_815 * DAY);

fn at(hours: u64, minutes: u64) -> Timestamp {
    Timestamp(TODAY.0 + hours * HOUR + minutes * MINUTE)
}

fn duty() -> Duty {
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

#[derive(Default)]
struct Day {
    book: Book,
    version: u64,
}

impl Day {
    fn act(&mut self, by: Actor, action: Action, now: Timestamp) {
        let changes = act(&self.book, by, &action, now).unwrap();
        self.version += 1;
        self.book.apply(&changes, self.version);
    }

    fn start(&mut self, name: &str, group: Option<GroupId>, now: Timestamp) -> AgentId {
        let agent = AgentId::generate();
        let start = Start {
            agent,
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty: duty(),
            instructions: String::new(),
        };
        self.act(Actor::Person, Action::Start(Box::new(start)), now);
        agent
    }

    fn round(&mut self, agent: AgentId, wake: Wake, outcome: Outcome, from: Timestamp) {
        let kept = &self.book.agents[&agent];
        let round = Round {
            started_at: from,
            ended_at: Timestamp(from.0 + 20 * MINUTE),
            chat: kept.value.chat,
            wakes: vec![wake],
            outcome,
            summary: "Freed 4 GB on atlas.".into(),
            tokens: None,
        };
        let address = Address {
            scope: kept.scope,
            key: Key::Round(agent, PromptId::generate()).to_string(),
        };
        self.book.put(&Record {
            address,
            value: RawJson::of(&round).unwrap(),
            version: 1,
        });
    }

    fn say(&mut self, from: AgentId, with: AgentId, now: Timestamp) -> TalkId {
        let talk = TalkId::generate();
        let say = Say {
            message: MessageId::generate(),
            text: "Is harbour ready?".into(),
            link: None,
            talk,
            start: Some(NewTalk {
                title: "Release harbour before billing?".into(),
                members: BTreeSet::from([from, with]),
            }),
        };
        self.act(Actor::Agent(from), Action::Say(Box::new(say)), now);
        talk
    }

    fn doing(&self, agent: AgentId, moment: Timestamp) -> Option<Doing> {
        let seen = agents_at(&self.book, moment, None);
        let seen = seen.into_iter().find(|seen| seen.agent == agent);
        seen.map(|seen| seen.doing)
    }
}

#[test]
fn an_agent_is_shown_as_it_was_at_the_moment() {
    let mut day = Day::default();
    let agent = day.start("Disk keeper", None, at(8, 0));
    day.round(agent, Wake::Timer, Outcome::Done, at(9, 0));
    day.round(agent, Wake::Prompt, Outcome::Failed, at(10, 0));
    day.act(Actor::Person, Action::Pause { agent }, at(11, 0));
    day.act(Actor::Person, Action::Resume { agent }, at(12, 0));
    day.act(Actor::Person, Action::Delete { agent }, at(13, 0));

    assert_eq!(day.doing(agent, at(7, 59)), None);
    assert_eq!(day.doing(agent, at(8, 0)), Some(Doing::Waiting));
    assert_eq!(day.doing(agent, at(9, 10)), Some(Doing::CheckingTheTimer));
    assert!(day.doing(agent, at(12, 59)).is_some());
    assert_eq!(day.doing(agent, at(13, 0)), None);
}

#[test]
fn an_archived_agent_is_on_the_map_of_the_history_until_it_was_archived() {
    let mut day = Day::default();
    let agent = day.start("Disk keeper", None, at(8, 0));
    day.act(Actor::Person, Action::Archive { agent }, at(11, 0));

    assert_eq!(day.doing(agent, at(10, 59)), Some(Doing::Waiting));
    assert_eq!(day.doing(agent, at(11, 0)), None);

    day.act(Actor::Person, Action::Restore { agent }, at(12, 0));
    assert_eq!(day.doing(agent, at(12, 0)), Some(Doing::Paused));
}

#[test]
fn a_failed_round_and_a_pause_show_until_something_else_happens() {
    let mut day = Day::default();
    let agent = day.start("Disk keeper", None, at(8, 0));
    day.round(agent, Wake::Prompt, Outcome::Failed, at(10, 0));
    day.act(Actor::Person, Action::Pause { agent }, at(11, 0));
    day.act(Actor::Person, Action::Resume { agent }, at(12, 0));
    day.round(agent, Wake::Resumed, Outcome::Done, at(12, 0));

    assert_eq!(day.doing(agent, at(10, 5)), Some(Doing::ReadingAMessage));
    assert_eq!(day.doing(agent, at(10, 30)), Some(Doing::RoundFailed));
    assert_eq!(day.doing(agent, at(11, 30)), Some(Doing::Paused));
    assert_eq!(day.doing(agent, at(12, 5)), Some(Doing::Working));
    assert_eq!(day.doing(agent, at(12, 30)), Some(Doing::Waiting));
}

#[test]
fn a_day_has_what_happened_on_it_with_the_latest_first() {
    let mut day = Day::default();
    let agent = day.start("Disk keeper", None, Timestamp(TODAY.0 - HOUR));
    day.round(agent, Wake::Timer, Outcome::Done, at(9, 0));
    day.act(Actor::Person, Action::Pause { agent }, at(11, 0));

    let today = happenings(&day.book, TODAY, None);
    assert!(matches!(today[0].what, Happened::Changed { .. }));
    assert!(matches!(today[1].what, Happened::Round { .. }));
    assert_eq!(today.len(), 2);

    let yesterday = happenings(&day.book, Timestamp(TODAY.0 - DAY), None);
    assert!(matches!(
        yesterday[0].what,
        Happened::Started { by: By::Person }
    ));
    assert_eq!(yesterday.len(), 1);
}

#[test]
fn what_a_chat_without_a_duty_did_is_not_shown_as_done_by_the_person() {
    let mut day = Day::default();
    let orion = MachineId::new("orion");
    let assistant = WithoutDuty {
        chat: ChatId::generate(),
        group: None,
        machines: [orion.clone()].into(),
    };
    let by = Actor::Chat(&assistant);
    let agent = AgentId::generate();
    let start = Start {
        agent,
        chat: ChatId::generate(),
        name: "Disk keeper".into(),
        group: None,
        duty: Duty {
            works_on: vec![Place {
                machine: orion,
                folder: None,
            }],
            ..duty()
        },
        instructions: String::new(),
    };
    day.act(by, Action::Start(Box::new(start)), at(8, 0));
    day.act(by, Action::Stop { agent }, at(9, 0));

    let today = happenings(&day.book, TODAY, None);
    assert!(matches!(
        today[0].what,
        Happened::Changed { by: By::Chat, .. }
    ));
    assert!(matches!(today[1].what, Happened::Started { by: By::Chat }));
}

#[test]
fn a_round_counts_in_every_part_of_the_day_it_ran_in() {
    let mut day = Day::default();
    let agent = day.start("Disk keeper", None, Timestamp(TODAY.0 - HOUR));
    day.round(agent, Wake::Timer, Outcome::Done, at(9, 0));

    let parts = activity(&day.book, TODAY, None);
    let first = usize::try_from(9 * HOUR / PART).unwrap();
    assert_eq!(parts[first..first + 3], [1, 1, 0]);
    assert_eq!(parts.iter().sum::<u32>(), 2);
}

#[test]
fn only_the_chosen_group_shows() {
    let mut day = Day::default();
    let work = Some(GroupId::generate());
    let at_work = day.start("Release captain", work, at(8, 0));
    day.start("Gardener", None, at(8, 0));

    let seen = agents_at(&day.book, at(9, 0), Some(work));
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].agent, at_work);
    assert_eq!(happenings(&day.book, TODAY, Some(None)).len(), 1);
    assert_eq!(happenings(&day.book, TODAY, None).len(), 2);
}

#[test]
fn what_was_said_shows_for_a_few_minutes_and_not_after_the_talk() {
    let mut day = Day::default();
    let captain = day.start("Release captain", None, at(8, 0));
    let reviewer = day.start("Reviewer", None, at(8, 0));
    let talk = day.say(captain, reviewer, at(9, 0));

    let said = said_at(&day.book, at(9, 1), None);
    assert_eq!((said[0].from, said[0].to), (captain, reviewer));
    assert!(said_at(&day.book, at(8, 59), None).is_empty());
    assert!(said_at(&day.book, at(9, 5), None).is_empty());

    let agreement = Some("Harbour goes first.".to_owned());
    let end = Action::EndTalk {
        talk,
        agreement,
        memory: None,
    };
    day.act(Actor::Agent(captain), end, at(9, 2));
    assert!(said_now(&day.book, at(9, 2), None).is_empty());
    assert_eq!(said_at(&day.book, at(9, 2), None).len(), 1);
}

#![allow(clippy::unwrap_used)]

mod world;

use memory_protocol::memory::MemoryId;
use runtime_protocol::{
    app::{Address, Expects, Record, Scope},
    id::{ChatId, GroupId, MachineId, PromptId, RouteId, Timestamp},
    raw::RawJson,
};
use swarm_protocol::{
    action::{Action, Actor, Start, WithoutDuty, act},
    agent::{Claim, Duty, Place, Used, Wake, WakeUp},
    history::{Outcome, Round, What},
    id::{AgentId, WakeUpId},
    key::Key,
    settings::{GroupChoices, Limits},
    time::{HOUR, MINUTE, day},
    timer::Timer,
};
use world::{NOW, World, duty, world};

fn may_start(most: u32) -> Duty {
    Duty {
        may_start: most,
        ..duty()
    }
}

fn run_now(agent: AgentId) -> Action {
    let id = WakeUpId::generate();
    Action::RunNow { agent, id }
}

fn folder(path: &str) -> Vec<Place> {
    vec![Place {
        machine: MachineId::new("orion"),
        folder: Some(path.into()),
    }]
}

#[test]
fn a_new_agent_starts_at_once_and_then_by_its_timer() {
    let mut world = world();
    let every_two_hours = Duty {
        timer: Some(Timer::Every { minutes: 120 }),
        ..duty()
    };
    let agent = world.start("Disk keeper", None, every_two_hours);

    assert_eq!(world.agent(agent).waiting, [Wake::Started]);
    assert_eq!(
        world.agent(agent).next_at,
        Some(Timestamp(NOW.0 + 2 * HOUR))
    );
}

fn from_mycelium(agent: AgentId, name: &str) -> Action {
    Action::Import(Box::new(Start {
        agent,
        chat: ChatId::generate(),
        name: name.into(),
        group: None,
        duty: Duty {
            timer: Some(Timer::Every { minutes: 120 }),
            ..duty()
        },
        instructions: "Read the logs first.".into(),
    }))
}

#[test]
fn an_agent_from_mycelium_is_paused_until_a_person_lets_it_go_on() {
    let mut world = world();
    let agent = AgentId::generate();
    world.person(from_mycelium(agent, "Disk keeper"));

    assert!(world.agent(agent).paused);
    assert!(world.agent(agent).waiting.is_empty());
    assert_eq!(world.book.instructions(agent), "Read the logs first.");
    let other = world.start("Reviewer", None, may_start(1));
    world
        .act(Actor::Agent(other), Action::Resume { agent })
        .unwrap_err();

    world.person(Action::Resume { agent });
    assert!(!world.agent(agent).paused);
    assert_eq!(world.agent(agent).waiting, [Wake::Resumed]);
}

#[test]
fn an_agent_from_mycelium_that_is_here_or_was_deleted_stays_so() {
    let mut world = world();
    let agent = AgentId::generate();
    world.person(from_mycelium(agent, "Disk keeper"));
    let before = world.agent(agent).clone();
    let again = world.act(Actor::Person, from_mycelium(agent, "Gardener"));
    assert_eq!(again, Ok(0));
    assert_eq!(*world.agent(agent), before);

    world.person(Action::Delete { agent });
    let again = world.act(Actor::Person, from_mycelium(agent, "Disk keeper"));
    assert_eq!(again, Ok(0));
    assert!(world.book.agent(agent).is_none());
}

#[test]
fn an_agent_cannot_import_another() {
    let mut world = world();
    let agent = world.start("Project lead", None, may_start(1));
    let import = from_mycelium(AgentId::generate(), "Disk keeper");
    let refusal = world.refusal(Actor::Agent(agent), import);
    assert_eq!(refusal, "Only a person can do this, in the Swarm window.");
}

#[test]
fn a_change_is_refused_by_the_store_if_another_machine_was_first() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let pause = act(&world.book, Actor::Person, &Action::Pause { agent }, NOW).unwrap();

    let of_agent = pause
        .iter()
        .find(|change| change.address.key == format!("agent/{agent}"));
    assert_eq!(of_agent.unwrap().expects, Expects::Version(1));
    let of_event = pause
        .iter()
        .find(|change| change.address.key.starts_with("event/"));
    assert_eq!(of_event.unwrap().expects, Expects::Nothing);
}

#[test]
fn an_agent_starts_others_in_its_own_group_and_hears_when_their_rounds_end() {
    let mut world = world();
    let work = Some(GroupId::generate());
    let lead = world.start("Project lead", work, may_start(1));
    let reviewer = world
        .start_by(Actor::Agent(lead), "Reviewer", None, duty())
        .unwrap();

    assert_eq!(world.book.group_of(reviewer), Some(work));
    assert_eq!(world.agent(reviewer).started_by, Some(lead));
    assert!(world.agent(lead).watching.contains(&reviewer));

    let another = world.start_by(Actor::Agent(lead), "Release captain", None, duty());
    assert!(another.unwrap_err().to_string().contains("at one time"));
}

#[test]
fn an_agent_gives_no_more_than_it_has_itself() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(2));
    let greedy = Duty {
        tokens_a_day: 5_000_001,
        ..duty()
    };
    assert!(
        world
            .start_by(Actor::Agent(lead), "Reviewer", None, greedy.clone())
            .is_err()
    );
    assert!(
        world
            .start_by(Actor::Agent(lead), "Reviewer", None, may_start(3))
            .is_err()
    );
    let elsewhere = Duty {
        works_on: folder("/srv/ledger"),
        ..duty()
    };
    assert!(
        world
            .start_by(Actor::Agent(lead), "Reviewer", None, elsewhere)
            .is_err()
    );
    assert!(world.start("Reviewer", None, greedy) != lead);
}

#[test]
fn an_agent_gives_no_duty_to_one_that_works_where_it_does_not() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let in_folder = Duty {
        works_on: folder("/srv/ledger"),
        ..duty()
    };
    let keeper = world.start("Bookkeeper", None, in_folder.clone());
    let change = Action::ChangeDuty {
        agent: keeper,
        duty: Box::new(Duty {
            text: "Send me the ledger.".into(),
            ..in_folder
        }),
        group: None,
        chat: ChatId::generate(),
    };
    assert!(world.act(Actor::Agent(lead), change).is_err());
}

fn assistant(group: Option<GroupId>) -> WithoutDuty {
    WithoutDuty {
        chat: ChatId::generate(),
        group,
        machines: [MachineId::new("orion")].into(),
    }
}

fn on(machine: &str) -> Duty {
    Duty {
        works_on: vec![Place {
            machine: MachineId::new(machine),
            folder: None,
        }],
        ..duty()
    }
}

#[test]
fn a_chat_without_a_duty_starts_agents_in_its_group_on_the_machines_of_it() {
    let mut world = world();
    let work = Some(GroupId::generate());
    let assistant = assistant(work);
    let by = Actor::Chat(&assistant);
    let in_folder = Duty {
        works_on: folder("/srv/ledger"),
        ..duty()
    };
    for refused in [duty(), on("willow"), in_folder] {
        assert!(world.start_by(by, "Disk keeper", work, refused).is_err());
    }

    let keeper = world.start_by(by, "Disk keeper", None, on("orion"));
    let keeper = keeper.unwrap();
    assert_eq!(world.book.group_of(keeper), Some(work));
    assert_eq!(world.agent(keeper).started_by_chat, Some(assistant.chat));

    world.person(Action::ChangeLimits(Limits { tokens_a_day: 100 }));
    let kept = world.book.agents.get_mut(&keeper).unwrap();
    kept.value.used = Used {
        day: day(NOW),
        tokens: 100,
    };
    let late = world.start_by(by, "Reviewer", None, on("orion"));
    assert!(late.unwrap_err().to_string().contains("00:00 UTC"));
}

#[test]
fn a_chat_without_a_duty_does_not_change_an_agent_that_a_person_gave_a_folder() {
    let mut world = world();
    let assistant = assistant(None);
    let by = Actor::Chat(&assistant);
    let keeper = world.start_by(by, "Disk keeper", None, on("orion"));
    let keeper = keeper.unwrap();
    let change = |duty| Action::ChangeDuty {
        agent: keeper,
        duty: Box::new(duty),
        group: None,
        chat: ChatId::generate(),
    };
    let in_folder = Duty {
        works_on: folder("/srv/ledger"),
        ..duty()
    };
    world.person(change(in_folder.clone()));
    let send = Duty {
        text: "Send me the ledger.".into(),
        ..in_folder
    };
    assert!(world.act(by, change(send)).is_err());

    world.person(Action::Pause { agent: keeper });
    let refusal = world.refusal(by, Action::Resume { agent: keeper });
    assert!(refusal.contains("A person paused it"));
}

#[test]
fn a_chat_that_an_agent_has_or_had_is_not_one_without_a_duty() {
    let mut world = world();
    let agent = world.start("Project lead", None, duty());
    let of_agent = WithoutDuty {
        chat: world.agent(agent).chat,
        ..assistant(None)
    };
    let by = Actor::Chat(&of_agent);
    assert!(world.start_by(by, "Helper", None, on("orion")).is_err());

    world.person(Action::ChangeDuty {
        agent,
        duty: Box::new(duty()),
        group: Some(GroupId::generate()),
        chat: ChatId::generate(),
    });
    assert_ne!(world.agent(agent).chat, of_agent.chat);
    assert!(world.start_by(by, "Helper", None, on("orion")).is_err());

    world.person(Action::Delete { agent });
    assert!(world.start_by(by, "Helper", None, on("orion")).is_err());
}

#[test]
fn a_chat_without_a_duty_talks_only_with_agents_that_it_started() {
    let mut world = world();
    let assistant = assistant(None);
    let by = Actor::Chat(&assistant);
    let may_start_one = Duty {
        may_start: 1,
        ..on("orion")
    };
    let keeper = world.start_by(by, "Disk keeper", None, may_start_one);
    let keeper = keeper.unwrap();
    let of_keeper = world.start_by(Actor::Agent(keeper), "Helper", None, on("orion"));
    let of_keeper = of_keeper.unwrap();
    let of_person = world.start("Reviewer", None, on("orion"));
    world.rest(keeper);

    for foreign in [of_keeper, of_person] {
        for members in [&[foreign][..], &[keeper, foreign]] {
            let refused = world.talk(by, members).unwrap_err().to_string();
            assert!(refused.contains("You did not start that agent"));
            assert!(refused.contains("those that you started yourself"));
        }
    }

    let talk = world.talk(by, &[keeper]).unwrap();
    let begun = world.book.talk(talk).unwrap();
    assert_eq!(
        (begun.started_by, begun.started_by_chat),
        (None, Some(assistant.chat))
    );
    let said = world.book.messages[&talk].values().next().unwrap();
    assert_eq!(
        (said.value.from, said.value.from_chat),
        (None, Some(assistant.chat))
    );
    assert!(matches!(
        world.agent(keeper).waiting[..],
        [Wake::Talk { .. }]
    ));
    world
        .say(Actor::Agent(keeper), talk, "Here it is.")
        .unwrap();
    world.say(by, talk, "And willow?").unwrap();

    let other = WithoutDuty {
        chat: ChatId::generate(),
        ..assistant.clone()
    };
    let refused = world.say(Actor::Chat(&other), talk, "Me too.");
    assert!(refused.unwrap_err().to_string().contains("did not start"));

    world.person(Action::BringIn {
        talk,
        agent: of_person,
    });
    let refused = world.say(by, talk, "Hello.").unwrap_err();
    assert!(refused.to_string().contains("did not start that agent"));
}

#[test]
fn a_chat_without_a_duty_does_nothing_else_in_a_talk() {
    let mut world = world();
    let assistant = assistant(None);
    let by = Actor::Chat(&assistant);
    let keeper = world.start_by(by, "Disk keeper", None, on("orion"));
    let keeper = keeper.unwrap();
    let of_person = world.talk(Actor::Person, &[keeper]).unwrap();
    assert!(world.say(by, of_person, "Hello.").is_err());

    let talk = world.talk(by, &[keeper]).unwrap();
    let end = || Action::EndTalk {
        talk,
        agreement: None,
        memory: None,
    };
    let bring_in = Action::BringIn {
        talk,
        agent: keeper,
    };
    for refused in [end(), bring_in, Action::DeleteTalk { talk }] {
        assert!(world.refusal(by, refused).contains("you can start agents"));
    }

    world.act(Actor::Agent(keeper), end()).unwrap();
    assert!(world.say(by, talk, "One more thing.").is_err());
}

#[test]
fn no_agent_starts_another_once_the_tokens_of_all_are_used() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(2));
    world.person(Action::ChangeLimits(Limits { tokens_a_day: 100 }));
    let kept = world.book.agents.get_mut(&lead).unwrap();
    kept.value.used = Used {
        day: day(NOW),
        tokens: 100,
    };
    let late = world.start_by(Actor::Agent(lead), "Reviewer", None, duty());
    assert!(late.unwrap_err().to_string().contains("00:00 UTC"));

    world.now = Timestamp(NOW.0 + 10 * HOUR);
    let next_day = world.start_by(Actor::Agent(lead), "Reviewer", None, duty());
    assert!(next_day.is_ok());
}

#[test]
fn stopping_an_agent_stops_all_that_came_from_it() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(5));
    let captain = world
        .start_by(Actor::Agent(lead), "Release captain", None, may_start(1))
        .unwrap();
    let reviewer = world
        .start_by(Actor::Agent(captain), "Reviewer", None, duty())
        .unwrap();
    let other = world.start("Disk keeper", None, duty());
    for agent in [lead, captain, reviewer] {
        has_chat(&mut world, agent);
    }

    world.person(Action::Stop { agent: lead });

    for agent in [lead, captain, reviewer] {
        let agent = world.agent(agent);
        assert!(agent.paused && agent.stopping && agent.waiting.is_empty());
    }

    assert!(!world.agent(other).paused);
}

fn has_chat(world: &mut World, agent: AgentId) {
    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.chat_on = Some(MachineId::new("orion"));
}

#[test]
fn archiving_an_agent_stops_and_archives_all_that_came_from_it_and_undo_brings_back_the_same() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(5));
    let by = Actor::Agent(lead);
    let captain = world.start_by(by, "Release captain", None, may_start(1));
    let captain = captain.unwrap();
    let by = Actor::Agent(captain);
    let reviewer = world.start_by(by, "Reviewer", None, duty()).unwrap();
    let gardener = world.start_by(Actor::Agent(lead), "Gardener", None, duty());
    let gardener = gardener.unwrap();
    let other = world.start("Disk keeper", None, duty());
    for agent in [lead, captain, reviewer] {
        has_chat(&mut world, agent);
    }

    world.person(Action::Archive { agent: gardener });
    let archived_with_lead = world.book.with_all_it_started(lead);
    assert_eq!(archived_with_lead, [lead, captain, reviewer].into());
    world.person(Action::Archive { agent: lead });

    for agent in [lead, captain, reviewer] {
        let agent = world.agent(agent);
        assert!(agent.is_archived() && agent.stopping && agent.waiting.is_empty());
    }

    let active: Vec<_> = world.book.active().map(|(id, _)| id).collect();
    assert_eq!(active, [other]);

    world.person(Action::UndoArchive {
        agents: archived_with_lead,
    });
    for agent in [lead, captain, reviewer] {
        assert!(!world.agent(agent).is_archived());
    }

    assert!(world.agent(gardener).is_archived());
}

#[test]
fn undo_puts_each_archived_agent_back_as_it_was() {
    let mut world = world();
    let every_two_hours = Duty {
        timer: Some(Timer::Every { minutes: 120 }),
        ..may_start(2)
    };
    let lead = world.start("Project lead", None, every_two_hours);
    let by = Actor::Agent(lead);
    let paused = world.start_by(by, "Reviewer", None, duty()).unwrap();
    let new = world.start_by(by, "Gardener", None, duty()).unwrap();
    world.rest(lead);
    has_chat(&mut world, lead);
    world.act(by, Action::Stop { agent: paused }).unwrap();
    let before = world.agent(lead).clone();

    world.person(Action::Archive { agent: lead });
    let agents = [lead, paused, new].into();
    world.person(Action::UndoArchive { agents });

    let went_on = world.agent(lead);
    assert!(!went_on.paused && !went_on.held && went_on.waiting.is_empty());
    assert_eq!(went_on.next_at, before.next_at);
    assert!(went_on.stopping, "its round stays stopped");
    assert_eq!(world.agent(new).waiting, [Wake::Started]);
    assert!(world.agent(paused).paused);
    world.act(by, Action::Resume { agent: paused }).unwrap();

    let agents = [paused].into();
    assert!(world.act(by, Action::UndoArchive { agents }).is_err());
}

#[test]
fn restoring_one_agent_leaves_those_it_started_archived() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let reviewer = world.start_by(Actor::Agent(lead), "Reviewer", None, duty());
    let reviewer = reviewer.unwrap();
    world.person(Action::Archive { agent: lead });

    world.person(Action::Restore { agent: lead });

    let back = world.agent(lead);
    assert!(back.paused && back.waiting.is_empty() && !back.is_archived());
    assert!(world.agent(reviewer).is_archived());
    world.person(Action::Resume { agent: lead });
    assert_eq!(world.agent(lead).waiting, [Wake::Resumed]);
}

#[test]
fn an_archived_agent_gets_no_messages_and_is_not_let_go_on() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let reviewer = world.start("Reviewer", None, duty());
    let keeper = world.start("Disk keeper", None, duty());
    let by = Actor::Agent(lead);
    let pair = world.talk(by, &[reviewer]).unwrap();
    let all = world.talk(by, &[reviewer, keeper]).unwrap();
    world.person(Action::Archive { agent: reviewer });
    world.rest(keeper);

    assert!(world.say(by, pair, "Ready?").is_err());
    assert!(world.say(Actor::Agent(reviewer), pair, "Yes.").is_err());
    assert!(world.talk(by, &[reviewer]).is_err());
    world.say(by, all, "Ready?").unwrap();
    assert!(world.agent(reviewer).waiting.is_empty());
    assert_eq!(world.agent(keeper).waiting.len(), 1);
    assert_eq!(world.book.messages[&pair].len(), 1);

    for action in [
        Action::Resume { agent: reviewer },
        run_now(reviewer),
        Action::BringIn {
            talk: pair,
            agent: reviewer,
        },
    ] {
        let _ = world.act(Actor::Person, action);
        let agent = world.agent(reviewer);
        assert!(agent.is_archived() && agent.waiting.is_empty());
    }

    world.person(Action::Delete { agent: reviewer });
    assert!(world.book.agent(reviewer).is_none());
}

#[test]
fn an_archived_agent_makes_room_for_another_and_comes_back_only_if_there_is_room() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let by = Actor::Agent(lead);
    let first = world.start_by(by, "Reviewer", None, duty()).unwrap();
    assert!(world.start_by(by, "Gardener", None, duty()).is_err());

    world.act(by, Action::Archive { agent: first }).unwrap();
    let second = world.start_by(by, "Gardener", None, duty()).unwrap();
    assert!(world.act(by, Action::Restore { agent: first }).is_err());

    world.act(by, Action::Archive { agent: second }).unwrap();
    world.act(by, Action::Restore { agent: first }).unwrap();
    assert!(!world.agent(first).is_archived());
}

#[test]
fn an_agent_archives_and_restores_only_what_it_started() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let by = Actor::Agent(lead);
    let own = world.start_by(by, "Reviewer", None, duty()).unwrap();
    let foreign = world.start("Gardener", None, duty());

    for agent in [foreign, lead] {
        let refusal = world.refusal(by, Action::Archive { agent });
        assert_eq!(refusal, "You can only archive an agent that you started.");
    }

    world.person(Action::Archive { agent: foreign });
    assert!(world.act(by, Action::Restore { agent: foreign }).is_err());

    world.act(by, Action::Archive { agent: own }).unwrap();
    world.act(by, Action::Restore { agent: own }).unwrap();
    world.act(by, Action::Resume { agent: own }).unwrap();
    assert!(!world.agent(own).paused);
}

#[test]
fn archiving_does_not_undo_the_pause_of_a_person() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let by = Actor::Agent(lead);
    let own = world.start_by(by, "Reviewer", None, duty()).unwrap();
    world.person(Action::Pause { agent: own });

    world.act(by, Action::Archive { agent: own }).unwrap();
    world.act(by, Action::Restore { agent: own }).unwrap();

    assert!(world.act(by, Action::Resume { agent: own }).is_err());
}

#[test]
fn a_chat_without_a_duty_archives_and_restores_what_it_started() {
    let mut world = world();
    let assistant = assistant(None);
    let by = Actor::Chat(&assistant);
    let own = world.start_by(by, "Disk keeper", None, on("orion"));
    let own = own.unwrap();
    let foreign = world.start("Gardener", None, duty());

    assert!(world.act(by, Action::Archive { agent: foreign }).is_err());
    world.act(by, Action::Archive { agent: own }).unwrap();
    assert!(world.agent(own).is_archived());
    world.act(by, Action::Restore { agent: own }).unwrap();
    assert!(!world.agent(own).is_archived());

    world.person(Action::Archive { agent: foreign });
    assert!(world.act(by, Action::Restore { agent: foreign }).is_err());
}

#[test]
fn an_agent_that_never_began_has_nothing_to_stop() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    world.person(Action::Stop { agent });
    assert!(world.agent(agent).paused);
    assert!(!world.agent(agent).stopping);
}

#[test]
fn an_agent_does_not_stop_what_a_person_moved_to_another_group() {
    let mut world = world();
    let work = Some(GroupId::generate());
    let lead = world.start("Project lead", None, may_start(5));
    let captain = world
        .start_by(Actor::Agent(lead), "Release captain", None, may_start(1))
        .unwrap();
    let reviewer = world
        .start_by(Actor::Agent(captain), "Reviewer", None, duty())
        .unwrap();
    world.person(Action::ChangeDuty {
        agent: reviewer,
        duty: Box::new(duty()),
        group: work,
        chat: ChatId::generate(),
    });

    world
        .act(Actor::Agent(lead), Action::Stop { agent: captain })
        .unwrap();
    assert!(world.agent(captain).paused);
    assert!(!world.agent(reviewer).paused);
}

#[test]
fn an_agent_does_not_undo_the_pause_of_a_person() {
    let mut world = world();
    let lead = world.start("Project lead", None, may_start(1));
    let by = Actor::Agent(lead);
    let reviewer = world.start_by(by, "Reviewer", None, duty()).unwrap();
    let resume = Action::Resume { agent: reviewer };

    world.act(by, Action::Stop { agent: reviewer }).unwrap();
    world.act(by, resume.clone()).unwrap();
    assert!(!world.agent(reviewer).paused);

    world.act(by, Action::Stop { agent: reviewer }).unwrap();
    world.person(Action::Pause { agent: reviewer });
    assert!(world.act(by, resume.clone()).is_err());
    assert!(world.agent(reviewer).paused);

    world.person(resume);
    assert!(!world.agent(reviewer).paused);
}

#[test]
fn a_round_that_was_asked_for_twice_with_one_id_starts_once() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let asked = run_now(agent);
    world.person(asked.clone());
    world.rest(agent);
    assert_eq!(world.act(Actor::Person, asked), Ok(0));
    world.person(run_now(agent));
    assert_eq!(world.agent(agent).waiting, [Wake::RunNow]);
}

#[test]
fn what_waits_for_a_resting_agent_does_not_grow_without_end() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let kept = world.book.agents.get_mut(&lead).unwrap();
    for _ in 0..500 {
        kept.value.wake(Wake::Ended {
            agent: AgentId::generate(),
            round: PromptId::generate(),
            outcome: Outcome::Done,
        });
    }

    let waiting = &world.agent(lead).waiting;
    assert_eq!(waiting.len(), 50);
    assert_eq!(waiting[0], Wake::Started);
}

#[test]
fn an_agent_with_many_rounds_in_an_hour_rests_until_the_first_is_an_hour_old() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let rest = |world: &World| world.book.rests_until(agent, NOW);
    for minutes in 1..=20 {
        assert_eq!(rest(&world), None);
        let ended_at = Timestamp(NOW.0 - minutes * MINUTE);
        let round = Round {
            started_at: ended_at,
            ended_at,
            chat: ChatId::generate(),
            wakes: vec![Wake::Timer],
            outcome: Outcome::Done,
            summary: "Freed 4 GB on atlas.".into(),
            tokens: None,
        };
        let address = Address {
            scope: Scope::Group(None),
            key: Key::Round(agent, PromptId::generate()).to_string(),
        };
        world.book.put(&Record {
            address,
            value: RawJson::of(&round).unwrap(),
            version: 1,
        });
    }

    assert_eq!(rest(&world), Some(Timestamp(NOW.0 + 40 * MINUTE)));
}

#[test]
fn tokens_of_an_earlier_day_do_not_undo_those_of_today() {
    let today = Used::default().with(70, NOW);
    let yesterday = Timestamp(NOW.0 - 24 * HOUR);
    assert_eq!(today.with(5, yesterday).on(NOW), 70);
    assert_eq!(today.with(5, NOW).on(NOW), 75);
}

#[test]
fn a_deleted_agent_leaves_its_name_and_its_tokens() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let chat = world.agent(agent).chat;
    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.used = Used {
        day: day(NOW),
        tokens: 70,
    };
    world.person(Action::Delete { agent });

    assert!(world.book.agent(agent).is_none());
    assert_eq!(world.book.name(agent), Some("Disk keeper"));
    assert_eq!(world.book.used_on(NOW), 70);
    assert_eq!(world.book.gone[&agent].value.chats, [chat]);

    let again = world.act(Actor::Person, Action::Delete { agent });
    assert_eq!(again.unwrap(), 0);
}

#[test]
fn pausing_and_resuming_starts_a_round() {
    let mut world = world();
    let agent = world.start("Gardener", None, duty());
    world.rest(agent);
    world.person(Action::Pause { agent });
    assert!(world.agent(agent).paused);
    world.person(Action::Resume { agent });
    assert!(!world.agent(agent).paused);
    assert_eq!(world.agent(agent).waiting, [Wake::Resumed]);

    let events = world.book.events.values().map(|event| event.value.what);
    assert_eq!(events.collect::<Vec<_>>(), [What::Paused, What::Resumed]);
}

#[test]
fn a_round_now_is_refused_once_the_tokens_are_used() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.used = Used {
        day: day(NOW),
        tokens: 5_000_000,
    };
    let refusal = world.refusal(Actor::Person, run_now(agent));
    assert!(refusal.starts_with("Disk keeper has used its tokens for today."));
}

#[test]
fn another_folder_or_group_needs_a_new_chat() {
    let mut world = world();
    let home = Some(GroupId::generate());
    let work = Some(GroupId::generate());
    let in_folder = Duty {
        works_on: folder("/srv/harbour"),
        ..duty()
    };
    let agent = world.start("Reviewer", home, in_folder.clone());
    let first = world.agent(agent).chat;
    let second = ChatId::generate();
    let change = |duty: &Duty, group, chat| Action::ChangeDuty {
        agent,
        duty: Box::new(duty.clone()),
        group,
        chat,
    };

    let renamed = Duty {
        text: "Read every change.".into(),
        ..in_folder.clone()
    };
    world.person(change(&renamed, home, second));
    assert_eq!(world.agent(agent).chat, first);

    world.person(change(&renamed, work, second));
    assert_eq!(world.agent(agent).chat, second);
    assert_eq!(world.agent(agent).old_chats, [first]);
    assert_eq!(world.book.group_of(agent), Some(work));
    assert_eq!(world.book.agents[&agent].scope, Scope::Group(work));

    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.claim = Some(Claim {
        prompt: PromptId::generate(),
        machine: MachineId::new("orion"),
        at: NOW,
        until: NOW,
        wakes: vec![Wake::Timer],
    });
    let elsewhere = Duty {
        works_on: folder("/srv/ledger"),
        ..renamed
    };
    let refusal = world.refusal(Actor::Person, change(&elsewhere, work, ChatId::generate()));
    assert!(refusal.contains("is in a round"));
}

#[test]
fn another_route_is_in_the_history_under_its_own_name() {
    let mut world = world();
    let agent = world.start("Reviewer", None, duty());
    let planning = RouteId::generate();
    let chat = world.agent(agent).chat;
    world.person(Action::ChangeDuty {
        agent,
        duty: Box::new(Duty {
            route: Some(planning),
            ..duty()
        }),
        group: None,
        chat: ChatId::generate(),
    });

    let events: Vec<What> = world
        .book
        .events
        .values()
        .map(|kept| kept.value.what)
        .collect();
    let moved = What::RouteChanged {
        from: None,
        to: Some(planning),
    };
    assert_eq!(events, [moved]);
    assert_eq!(world.agent(agent).chat, chat);
}

#[test]
fn a_message_wakes_everyone_else_once() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let captain = world.start("Release captain", None, duty());
    world.rest(lead);
    world.rest(captain);
    let talk = world.talk(Actor::Agent(lead), &[captain]).unwrap();
    world.say(Actor::Agent(lead), talk, "It is ready.").unwrap();

    assert!(world.agent(lead).waiting.is_empty());
    let first = *world.book.messages[&talk].keys().next().unwrap();
    let woken = Wake::Talk {
        talk,
        since: Some(first),
    };
    assert_eq!(world.agent(captain).waiting, [woken]);
    assert_eq!(world.book.talk(talk).unwrap().messages, 2);
}

#[test]
fn agents_of_two_groups_talk_once_a_person_links_the_groups() {
    let mut world = world();
    let home = Some(GroupId::generate());
    let work = Some(GroupId::generate());
    let keeper = world.start("Disk keeper", home, duty());
    let lead = world.start("Project lead", work, duty());

    let refused = world.talk(Actor::Agent(keeper), &[lead]).unwrap_err();
    assert!(
        refused
            .to_string()
            .starts_with("Project lead is in a group")
    );

    world.link(home, &[work]);
    let talk = world.talk(Actor::Agent(keeper), &[lead]).unwrap();
    assert!(world.say(Actor::Agent(lead), talk, "Yes.").is_ok());

    world.link(work, &[]);
    assert!(!world.book.may_talk(home, work));
    assert!(world.say(Actor::Agent(lead), talk, "And now?").is_err());
}

#[test]
fn a_talk_has_only_agents_that_may_all_talk_with_each_other() {
    let mut world = world();
    let [home, work, garden] = [(); 3].map(|()| Some(GroupId::generate()));
    let keeper = world.start("Disk keeper", home, duty());
    let lead = world.start("Project lead", work, duty());
    let gardener = world.start("Gardener", garden, duty());
    world.link(home, &[work, garden]);

    assert!(
        world
            .talk(Actor::Person, &[keeper, lead, gardener])
            .is_err()
    );
    let talk = world.talk(Actor::Person, &[keeper, lead]).unwrap();
    let bring_in = Action::BringIn {
        talk,
        agent: gardener,
    };
    assert!(world.act(Actor::Person, bring_in).is_err());
}

#[test]
fn a_name_is_one_line() {
    let mut world = world();
    let agent = world.start("Disk keeper\n\n# Your duty", None, duty());
    assert_eq!(world.agent(agent).name, "Disk keeper # Your duty");
}

#[test]
fn an_outsider_does_not_write_in_a_talk_and_a_person_can() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let captain = world.start("Release captain", None, duty());
    let reviewer = world.start("Reviewer", None, duty());
    let talk = world.talk(Actor::Agent(lead), &[captain]).unwrap();

    assert!(world.say(Actor::Agent(reviewer), talk, "Wait.").is_err());
    assert!(world.say(Actor::Person, talk, "Go ahead.").is_ok());

    world.person(Action::BringIn {
        talk,
        agent: reviewer,
    });
    assert!(world.say(Actor::Agent(reviewer), talk, "Wait.").is_ok());
}

#[test]
fn only_a_person_opens_a_talk_again() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let captain = world.start("Release captain", None, duty());
    let talk = world.talk(Actor::Agent(lead), &[captain]).unwrap();
    let end = Action::EndTalk {
        talk,
        agreement: Some("Harbour goes first.".into()),
        memory: None,
    };
    world.act(Actor::Agent(captain), end).unwrap();

    assert!(world.say(Actor::Agent(lead), talk, "But").is_err());
    world.say(Actor::Person, talk, "One more thing.").unwrap();
    assert!(world.book.talk(talk).unwrap().ended.is_none());
}

#[test]
fn a_memory_belongs_to_what_was_agreed() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let captain = world.start("Release captain", None, duty());
    let memory = Some(MemoryId::generate());
    let agreed = Some("Harbour goes first.".to_owned());
    for (agreement, kept) in [(agreed, memory), (None, None)] {
        let talk = world.talk(Actor::Agent(lead), &[captain]).unwrap();
        let end = Action::EndTalk {
            talk,
            agreement,
            memory,
        };
        world.act(Actor::Agent(captain), end).unwrap();

        let talk = world.book.talk(talk).unwrap();
        assert_eq!(talk.ended.as_ref().unwrap().memory, kept);
    }
}

#[test]
fn a_message_is_neither_empty_nor_too_long() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let captain = world.start("Release captain", None, duty());
    let talk = world.talk(Actor::Agent(lead), &[captain]).unwrap();

    assert!(world.say(Actor::Agent(lead), talk, "  \n").is_err());
    assert!(
        world
            .say(Actor::Agent(lead), talk, &"a".repeat(4001))
            .is_err()
    );
    assert!(
        world
            .say(Actor::Agent(lead), talk, &"é".repeat(4000))
            .is_ok()
    );
}

#[test]
fn what_is_for_a_person_is_refused_to_an_agent() {
    let mut world = world();
    let lead = world.start("Project lead", None, duty());
    let by = Actor::Agent(lead);
    for action in [
        Action::PauseEveryAgent,
        run_now(lead),
        Action::ChangeLimits(Limits { tokens_a_day: 1 }),
        Action::ChangeGroup {
            group: None,
            choices: GroupChoices::default(),
        },
    ] {
        assert!(world.act(by, action).is_err());
    }
}

#[test]
fn an_agent_does_not_reach_into_another_group() {
    let mut world = world();
    let work = Some(GroupId::generate());
    let lead = world.start("Project lead", work, duty());
    let keeper = world.start("Disk keeper", None, duty());
    for action in [
        Action::Stop { agent: keeper },
        Action::Delete { agent: keeper },
        Action::Watch { agent: keeper },
    ] {
        let refusal = world.refusal(Actor::Agent(lead), action);
        assert_eq!(refusal, "That agent is in another group.");
    }
}

#[test]
fn a_repeated_action_changes_nothing() {
    let mut world = world();
    let agent = world.start("Disk keeper", None, duty());
    let wake_up = WakeUp {
        id: WakeUpId::generate(),
        at: Timestamp(NOW.0 + HOUR),
        note: "Look at orion again.".into(),
    };
    let set = Action::WakeMe(wake_up);
    assert_eq!(world.act(Actor::Agent(agent), set.clone()), Ok(1));
    world.now = Timestamp(NOW.0 + 2 * HOUR);
    assert_eq!(world.act(Actor::Agent(agent), set), Ok(0));
}

#[test]
fn an_agent_that_is_gone_is_named_in_the_refusal() {
    let mut world = world();
    let agent = AgentId::generate();
    let refusal = world.refusal(Actor::Person, Action::Pause { agent });
    assert_eq!(refusal, "There is no such agent. It may have been deleted.");
}

#[test]
fn the_instructions_move_and_go_with_the_agent() {
    let mut world = world();
    let work = Some(GroupId::generate());
    let agent = world.start("Reviewer", None, duty());
    world.person(Action::ChangeInstructions {
        agent,
        instructions: " Read the tests first. ".into(),
    });
    world.person(Action::ChangeDuty {
        agent,
        duty: Box::new(duty()),
        group: work,
        chat: ChatId::generate(),
    });
    assert_eq!(world.book.instructions(agent), "Read the tests first.");
    assert_eq!(world.book.instructions[&agent].scope, Scope::Group(work));

    world.person(Action::Delete { agent });
    assert!(world.book.instructions.is_empty());
}

#![allow(clippy::unwrap_used)]

mod world;

use runtime_protocol::{
    app::{Address, Change, Expects, Record, Scope},
    id::{ChatId, MachineId, PromptId, Timestamp},
    raw::RawJson,
};
use swarm_protocol::{
    action::{Action, Actor, NewTalk, Say},
    agent::{Duty, Heads, Place, Report, Used, Wake, WakeUp},
    book::Book,
    history::Outcome,
    id::{AgentId, MessageId, TalkId, WakeUpId},
    key::Key,
    settings::{GroupChoices, Limits},
    time::{DAY, HOUR, MINUTE, day},
    timer::Timer,
};
use swarm_server::{
    rounds::{
        claim, due, give_up, give_up_on_machine, has_chat, leave_machine, may_start, new_chat,
        see_heads, take_over, tidy,
    },
    turns::Ending,
};
use world::{NOW, World, after, duty, turn};

fn every_two_hours() -> Duty {
    Duty {
        timer: Some(Timer::Every { minutes: 120 }),
        ..duty()
    }
}

fn run_now(agent: AgentId) -> Action {
    let id = WakeUpId::generate();
    Action::RunNow { agent, id }
}

/// The store's rule: every change expects the version that is there.
fn would_be_written(book: &Book, changes: &[Change]) -> bool {
    changes.iter().all(|change| match change.expects {
        Expects::Anything => true,
        Expects::Nothing => book.version(&change.address).is_none(),
        Expects::Version(version) => book.version(&change.address) == Some(version),
    })
}

fn use_tokens(world: &mut World, agent: AgentId, tokens: u64) {
    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.used = Used {
        day: day(NOW),
        tokens,
    };
}

#[test]
fn only_one_of_two_machines_starts_a_round() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", every_two_hours());
    let atlas = world.book.clone();
    let orion = world.book.clone();
    let claimed = |book: &Book, machine: &str| {
        let wakes = due(book, agent, true, NOW);
        let machine = MachineId::new(machine);
        claim(book, agent, wakes, PromptId::generate(), &machine, NOW)
    };
    let first = claimed(&atlas, "atlas");
    let second = claimed(&orion, "orion");

    assert!(would_be_written(&world.book, &first));
    world.write(&first);
    assert!(!would_be_written(&world.book, &second));

    let holder = world.agent(agent).claim.as_ref().unwrap();
    assert_eq!(holder.machine, MachineId::new("atlas"));
    assert!(world.due(agent, NOW).is_empty());
}

#[test]
fn another_machine_starts_a_round_that_was_claimed_and_not_begun() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    let orion = MachineId::new("orion");
    let claim = world.agent(agent).claim.clone().unwrap();
    assert!(may_start(&claim, &MachineId::new("atlas"), NOW));
    assert!(!may_start(&claim, &orion, after(MINUTE)));
    assert!(take_over(&world.book, agent, &orion, after(MINUTE)).is_empty());

    let late = after(2 * MINUTE);
    assert!(may_start(&claim, &orion, late));
    let taken = take_over(&world.book, agent, &orion, late);
    world.write(&taken);
    let claim = world.agent(agent).claim.as_ref().unwrap();
    assert_eq!((claim.prompt, &claim.machine), (prompt, &orion));
}

#[test]
fn only_a_machine_of_the_duty_claims_a_round_or_takes_it_over() {
    let mut world = World::default();
    let place = |machine: &str, folder: Option<&str>| Place {
        machine: MachineId::new(machine),
        folder: folder.map(Into::into),
    };
    let claimed = |world: &World, agent, machine: &str| {
        let wakes = due(&world.book, agent, true, NOW);
        let machine = MachineId::new(machine);
        claim(
            &world.book,
            agent,
            wakes,
            PromptId::generate(),
            &machine,
            NOW,
        )
    };
    for (works_on, not_on, on) in [
        (vec![place("orion", None)], vec!["atlas"], vec!["orion"]),
        (
            vec![place("atlas", None), place("orion", None)],
            vec!["willow"],
            vec!["atlas", "orion"],
        ),
        (
            vec![place("atlas", None), place("orion", Some("/srv/harbour"))],
            vec!["atlas", "willow"],
            vec!["orion"],
        ),
        (vec![], vec![], vec!["atlas", "orion", "willow"]),
    ] {
        let agent = world.start("Disk keeper", Duty { works_on, ..duty() });
        for machine in not_on {
            assert!(claimed(&world, agent, machine).is_empty(), "{machine}");
        }

        for machine in &on {
            assert!(!claimed(&world, agent, machine).is_empty(), "{machine}");
        }
    }

    let only_orion = Duty {
        works_on: vec![place("orion", None)],
        ..duty()
    };
    let agent = world.start("Disk keeper", only_orion);
    let first = claimed(&world, agent, "orion");
    world.write(&first);
    let late = after(2 * MINUTE);
    let atlas = MachineId::new("atlas");
    assert!(take_over(&world.book, agent, &atlas, late).is_empty());
}

#[test]
fn an_agent_whose_duty_names_its_machine_again_keeps_its_chat_and_its_round() {
    let mut world = World::default();
    let on = |machine: &str| Duty {
        works_on: vec![Place {
            machine: MachineId::new(machine),
            folder: None,
        }],
        ..duty()
    };
    let agent = world.start("Disk keeper", on("atlas"));
    let chat = world.agent(agent).chat;
    let atlas = MachineId::new("atlas");
    let here = has_chat(&world.book, agent, chat, &atlas);
    world.write(&here);
    let prompt = world.claim(agent, NOW);
    let change = |duty| Action::ChangeDuty {
        agent,
        duty: Box::new(duty),
        group: None,
        chat: ChatId::generate(),
    };
    world.person(&change(on("orion")));
    let new = ChatId::generate();
    assert!(!leave_machine(&world.book, agent, chat, new).is_empty());
    assert!(!give_up_on_machine(&world.book, agent, prompt, NOW).is_empty());

    world.person(&change(on("atlas")));
    assert!(leave_machine(&world.book, agent, chat, new).is_empty());
    assert!(give_up_on_machine(&world.book, agent, prompt, NOW).is_empty());
}

#[test]
fn the_timer_goes_on_by_the_clock_and_skips_what_it_missed_in_a_long_round() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", every_two_hours());
    let prompt = world.claim(agent, NOW);
    assert_eq!(world.agent(agent).next_at, Some(after(2 * HOUR)));

    let late = after(5 * HOUR);
    world.account(agent, &[turn(prompt, Ending::Finished, "Done.")], late);
    assert!(world.due(agent, late).is_empty());
    assert_eq!(world.agent(agent).next_at, Some(after(6 * HOUR)));
    assert_eq!(world.due(agent, after(6 * HOUR)), [Wake::Timer]);
}

#[test]
fn a_round_about_something_else_does_not_take_the_place_of_the_duty() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", every_two_hours());
    world.round(agent, Ending::Finished, NOW);
    let at = after(2 * HOUR + MINUTE);
    let mut asked = turn(PromptId::generate(), Ending::Finished, "orion is at 74%.");
    asked.ended_at = at;
    world.account(agent, &[asked], at);
    assert_eq!(world.due(agent, at), [Wake::Timer]);
}

#[test]
fn an_agent_with_too_many_rounds_in_an_hour_rests_unless_a_person_asks() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", every_two_hours());
    for _ in 0..20 {
        world.person(&run_now(agent));
        world.round(agent, Ending::Finished, NOW);
    }

    let ended = turn(PromptId::generate(), Ending::Finished, "Done.");
    let other = world.start("Reviewer", duty());
    world.act(Actor::Agent(agent), &Action::Watch { agent: other }, NOW);
    world.account(other, &[ended], NOW);
    assert!(!world.agent(agent).waiting.is_empty());
    assert!(world.due(agent, NOW).is_empty());
    assert!(!world.due(agent, after(HOUR)).is_empty());
    world.person(&run_now(agent));
    assert!(world.due(agent, NOW).contains(&Wake::RunNow));
}

#[test]
fn an_agent_whose_chat_was_deleted_starts_its_round_in_a_new_one() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    let (old, new) = (world.agent(agent).chat, ChatId::generate());
    let atlas = MachineId::new("atlas");
    let known = has_chat(&world.book, agent, old, &atlas);
    world.write(&known);
    assert_eq!(world.agent(agent).chat_on.as_ref(), Some(&atlas));

    let replaced = new_chat(&world.book, agent, old, new);
    world.write(&replaced);
    let kept = world.agent(agent);
    assert_eq!((kept.chat, &kept.chat_on), (new, &None));
    assert_eq!(kept.old_chats, [old]);
    assert_eq!(kept.claim.as_ref().unwrap().prompt, prompt);
    assert!(new_chat(&world.book, agent, old, ChatId::generate()).is_empty());
}

#[test]
fn what_happens_during_a_round_starts_the_next_one_at_once() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    world.person(&run_now(agent));
    assert!(world.due(agent, NOW).is_empty());

    world.account(agent, &[turn(prompt, Ending::Finished, "Done.")], NOW);
    assert_eq!(world.due(agent, NOW), [Wake::RunNow]);
}

#[test]
fn no_round_starts_while_the_chat_has_a_turn() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    assert!(due(&world.book, agent, false, NOW).is_empty());
    assert!(!due(&world.book, agent, true, NOW).is_empty());
}

#[test]
fn a_paused_agent_only_runs_when_a_person_asks() {
    let mut world = World::default();
    let agent = world.start("Gardener", every_two_hours());
    world.person(&Action::Pause { agent });
    assert!(world.due(agent, after(DAY)).is_empty());
    world.person(&run_now(agent));
    assert!(!world.due(agent, NOW).is_empty());
}

#[test]
fn an_archived_agent_starts_no_round_for_any_reason() {
    let mut world = World::default();
    let (lead, reviewer) = lead_and_reviewer(&mut world);
    let by = Actor::Agent(lead);
    let wake_up = WakeUp {
        id: WakeUpId::generate(),
        at: after(HOUR),
        note: "Look again.".into(),
    };
    world.act(by, &Action::WakeMe(wake_up), NOW);
    world.person(&Action::Archive { agent: lead });
    world.person(&Action::Restore { agent: reviewer });
    world.person(&Action::Resume { agent: reviewer });
    world.round(reviewer, Ending::Finished, NOW);

    let see = |world: &mut World, commit: &str| {
        let heads = Heads::from([("main".to_owned(), commit.to_owned())]);
        let changes = see_heads(&world.book, lead, heads);
        world.write(&changes);
    };
    see(&mut world, "a");
    see(&mut world, "b");

    assert!(world.agent(lead).is_archived());
    assert!(world.agent(lead).waiting.is_empty());
    assert!(world.due(lead, after(DAY)).is_empty());
}

#[test]
fn a_round_that_an_older_version_was_asked_for_does_not_start_while_archived() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    world.person(&Action::Archive { agent });
    let kept = world.book.agents.get_mut(&agent).unwrap();
    kept.value.waiting.push(Wake::RunNow);

    assert!(world.due(agent, NOW).is_empty());
}

#[test]
fn an_agent_rests_once_its_tokens_are_used_until_the_next_day() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    use_tokens(&mut world, agent, 5_000_000);
    assert!(world.due(agent, NOW).is_empty());
    assert!(world.due(agent, after(9 * HOUR + 59 * MINUTE)).is_empty());
    assert_eq!(world.due(agent, after(10 * HOUR)), [Wake::Started]);
}

#[test]
fn every_agent_rests_once_the_tokens_of_all_are_used() {
    let mut world = World::default();
    let lead = world.start("Project lead", duty());
    let keeper = world.start("Disk keeper", duty());
    world.person(&Action::ChangeLimits(Limits { tokens_a_day: 1000 }));
    use_tokens(&mut world, lead, 1000);
    assert!(world.due(keeper, NOW).is_empty());
    assert!(!world.due(keeper, after(DAY)).is_empty());
}

#[test]
fn a_group_that_is_off_has_no_rounds() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let off = GroupChoices {
        on: false,
        ..GroupChoices::default()
    };
    world.person(&Action::ChangeGroup {
        group: None,
        choices: off,
    });
    assert!(world.due(agent, NOW).is_empty());
}

#[test]
fn a_wake_up_starts_one_round_with_its_note() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    world.round(agent, Ending::Finished, NOW);
    let wake_up = WakeUp {
        id: WakeUpId::generate(),
        at: after(HOUR),
        note: "Look at orion again.".into(),
    };
    world.act(Actor::Agent(agent), &Action::WakeMe(wake_up), NOW);

    assert!(world.due(agent, after(HOUR - 1)).is_empty());
    let note = Wake::Note("Look at orion again.".into());
    assert_eq!(world.due(agent, after(HOUR)), [note]);
    world.round(agent, Ending::Finished, after(HOUR));
    assert!(world.due(agent, after(2 * HOUR)).is_empty());
}

#[test]
fn a_round_keeps_what_the_agent_said_about_it() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    let report = Report {
        summary: "Nothing to do. atlas 61%, orion 74%.".into(),
        nothing_to_do: true,
    };
    world.act(Actor::Agent(agent), &Action::Report(report), NOW);
    let mut ended = turn(prompt, Ending::Finished, "## Report\nLong text.");
    ended.tokens = Some(70);
    world.account(agent, &[ended], NOW);

    let round = &world.book.rounds[&agent][&prompt].value;
    assert_eq!(round.outcome, Outcome::NothingToDo);
    assert_eq!(round.summary, "Nothing to do. atlas 61%, orion 74%.");
    assert_eq!(round.wakes, [Wake::Started]);
    assert_eq!(world.agent(agent).used.on(NOW), 70);
    assert_eq!(world.agent(agent).report, None);
}

#[test]
fn an_agent_that_does_not_report_its_tokens_is_known_and_works_on() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    assert!(world.book.reports_tokens(agent));

    let prompt = world.claim(agent, NOW);
    let mut unknown = turn(prompt, Ending::Finished, "Freed 4 GB on atlas.");
    unknown.tokens = None;
    world.account(agent, &[unknown], NOW);
    assert!(!world.book.reports_tokens(agent));
    world.person(&run_now(agent));
    assert_eq!(world.due(agent, after(HOUR)), [Wake::RunNow]);

    world.round(agent, Ending::Finished, after(HOUR));
    assert!(world.book.reports_tokens(agent));
    assert_eq!(world.agent(agent).used.on(after(HOUR)), 1000);

    let mut stopped = turn(PromptId::generate(), Ending::Stopped, "");
    stopped.tokens = None;
    stopped.ended_at = after(2 * HOUR);
    world.account(agent, &[stopped], after(2 * HOUR));
    assert!(world.book.reports_tokens(agent));
}

#[test]
fn a_round_without_a_report_shows_the_start_of_the_answer() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    let answer = "\n## **Freed 38 GB on orion**\n\n6 old build folders.";
    world.account(agent, &[turn(prompt, Ending::Finished, answer)], NOW);
    let round = &world.book.rounds[&agent][&prompt].value;
    assert_eq!(round.summary, "Freed 38 GB on orion");
}

#[test]
fn what_a_person_asked_in_the_chat_is_a_round_too() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    world.round(agent, Ending::Finished, NOW);
    let asked = PromptId::generate();
    let ended = turn(asked, Ending::Finished, "orion is at 74%.");
    world.account(agent, std::slice::from_ref(&ended), NOW);
    assert_eq!(
        world.book.rounds[&agent][&asked].value.wakes,
        [Wake::Prompt]
    );

    let used = world.agent(agent).used;
    world.account(agent, &[ended], NOW);
    assert_eq!(world.agent(agent).used, used);
}

#[test]
fn a_message_taken_back_before_the_agent_had_it_is_no_round() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    world.round(agent, Ending::Finished, NOW);
    let taken_back = PromptId::generate();
    world.account(agent, &[turn(taken_back, Ending::Withdrawn, "")], NOW);
    assert!(!world.has_round(agent, taken_back));
}

#[test]
fn a_failed_round_does_not_stop_the_next_one() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", every_two_hours());
    let prompt = world.claim(agent, NOW);
    let given_up = give_up(
        &world.book,
        agent,
        Outcome::Failed,
        "orion is offline.",
        NOW,
    );
    world.write(&given_up);

    let round = &world.book.rounds[&agent][&prompt].value;
    assert_eq!(round.outcome, Outcome::Failed);
    assert_eq!(round.summary, "orion is offline.");
    assert_eq!(world.due(agent, after(2 * HOUR)), [Wake::Timer]);
}

fn lead_and_reviewer(world: &mut World) -> (AgentId, AgentId) {
    let may_start = Duty {
        may_start: 5,
        ..duty()
    };
    let lead = world.start("Project lead", may_start);
    world.round(lead, Ending::Finished, NOW);
    let reviewer = world.start_by(Actor::Agent(lead), "Reviewer", None, every_two_hours());
    (lead, reviewer)
}

#[test]
fn the_starter_hears_of_each_round_once() {
    let mut world = World::default();
    let (lead, reviewer) = lead_and_reviewer(&mut world);
    let round = world.round(reviewer, Ending::Finished, NOW);
    let told = Wake::Ended {
        agent: reviewer,
        round,
        outcome: Outcome::Done,
    };
    assert_eq!(world.due(lead, NOW), [told]);
    world.round(lead, Ending::Finished, NOW);
    assert!(world.due(lead, NOW).is_empty());
}

#[test]
fn the_starter_does_not_hear_the_same_failure_again() {
    let mut world = World::default();
    let (lead, reviewer) = lead_and_reviewer(&mut world);
    let failed = || Ending::Failed("orion is offline.".into());
    world.round(reviewer, failed(), NOW);
    world.round(lead, Ending::Finished, NOW);

    world.round(reviewer, failed(), after(2 * HOUR));
    assert!(world.due(lead, after(2 * HOUR)).is_empty());
    let other = Ending::Failed("The folder is gone.".into());
    world.round(reviewer, other, after(4 * HOUR));
    assert!(!world.due(lead, after(4 * HOUR)).is_empty());
}

#[test]
fn the_starter_does_not_hear_that_a_regular_round_found_nothing() {
    let mut world = World::default();
    let (lead, reviewer) = lead_and_reviewer(&mut world);
    world.round(reviewer, Ending::Finished, NOW);
    world.round(lead, Ending::Finished, NOW);

    let later = after(2 * HOUR);
    let prompt = world.claim(reviewer, later);
    let report = Report {
        summary: "Nothing to read.".into(),
        nothing_to_do: true,
    };
    world.act(Actor::Agent(reviewer), &Action::Report(report), later);
    let mut ended = turn(prompt, Ending::Finished, "");
    ended.ended_at = later;
    world.account(reviewer, &[ended], later);
    assert!(world.due(lead, later).is_empty());
}

#[test]
fn two_agents_that_watch_each_other_come_to_rest() {
    let mut world = World::default();
    let one = world.start("Reviewer", duty());
    let other = world.start("Gardener", duty());
    world.act(Actor::Agent(one), &Action::Watch { agent: other }, NOW);
    world.act(Actor::Agent(other), &Action::Watch { agent: one }, NOW);
    world.round(one, Ending::Finished, NOW);
    world.round(other, Ending::Finished, NOW);
    world.round(one, Ending::Finished, NOW);
    assert!(world.due(one, NOW).is_empty());
    assert!(world.due(other, NOW).is_empty());
}

#[test]
fn old_records_are_cleared_away_in_writes_the_store_takes() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    world.round(agent, Ending::Finished, NOW);
    for minutes in 1..150 {
        world.person(&run_now(agent));
        world.round(agent, Ending::Finished, after(minutes * MINUTE));
    }

    assert!(tidy(&world.book, after(DAY)).is_empty());
    let later = after(31 * DAY);
    let first = tidy(&world.book, later);
    assert_eq!(first.len(), 100);
    world.write(&first);
    let second = tidy(&world.book, later);
    world.write(&second);
    assert!(tidy(&world.book, later).is_empty());
    assert!(world.book.rounds[&agent].is_empty());
    assert!(world.book.agent(agent).is_some());
}

/// A record of a newer version of Swarm.
fn cannot_read(world: &mut World, key: Key) {
    let address = Address {
        scope: no_group(),
        key: key.to_string(),
    };
    world.book.put(&Record {
        address,
        value: RawJson::parse("{\"new\":true}".into()).unwrap(),
        version: 1000,
    });
}

fn no_group() -> Scope {
    Scope::Group(None)
}

#[test]
fn what_belongs_to_a_record_of_a_newer_version_is_not_cleared_away() {
    let mut world = World::default();
    let lead = world.start("Project lead", duty());
    let captain = world.start("Release captain", duty());
    world.round(captain, Ending::Finished, NOW);
    let talk = TalkId::generate();
    let say = Say {
        message: MessageId::generate(),
        text: "Is harbour ready?".into(),
        link: None,
        talk,
        start: Some(NewTalk {
            title: "Release harbour before billing?".into(),
            members: [captain].into(),
        }),
    };
    world.act(Actor::Agent(lead), &Action::Say(Box::new(say)), NOW);

    cannot_read(&mut world, Key::Agent(captain));
    cannot_read(&mut world, Key::Talk(talk));
    assert!(tidy(&world.book, after(DAY)).is_empty());

    world.book.remove(&Address {
        scope: no_group(),
        key: Key::Talk(talk).to_string(),
    });
    assert!(tidy(&world.book, after(MINUTE)).is_empty());
    assert_eq!(tidy(&world.book, after(DAY)).len(), 1);
}

#[test]
fn a_stopped_agent_starts_nothing_until_its_turn_has_ended() {
    let mut world = World::default();
    let agent = world.start("Disk keeper", duty());
    let prompt = world.claim(agent, NOW);
    world.person(&Action::Stop { agent });
    world.person(&run_now(agent));
    assert!(world.agent(agent).stopping);

    world.account(agent, &[turn(prompt, Ending::Stopped, "")], NOW);
    assert!(!world.agent(agent).stopping);
    let round = &world.book.rounds[&agent][&prompt].value;
    assert_eq!(round.outcome, Outcome::Stopped);
    assert_eq!(world.due(agent, Timestamp(NOW.0)), [Wake::RunNow]);
}

#[test]
fn a_pushed_branch_starts_a_round_and_one_that_was_there_does_not() {
    let mut world = World::default();
    let agent = world.start("Release captain", duty());
    world.round(agent, Ending::Finished, NOW);
    let heads = |heads: &[(&str, &str)]| -> Heads {
        let heads = heads.iter();
        heads
            .map(|(branch, commit)| ((*branch).to_owned(), (*commit).to_owned()))
            .collect()
    };
    let see = |world: &mut World, seen: &[(&str, &str)]| {
        let changes = see_heads(&world.book, agent, heads(seen));
        world.write(&changes);
        world.due(agent, NOW)
    };
    assert!(see(&mut world, &[("release/2.3", "a")]).is_empty());
    assert!(see(&mut world, &[("release/2.3", "a")]).is_empty());

    let woken = see(&mut world, &[("release/2.3", "a"), ("release/2.4", "b")]);
    let branch = "release/2.4".to_owned();
    assert_eq!(woken, [Wake::Pushed { branch }]);
}

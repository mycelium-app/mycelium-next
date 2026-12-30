#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gpui_kit::{
    Pixels, Role, ScrollDelta, TestAppContext,
    component::ActiveTheme,
    point, px,
    test::{TestQueryExt, TestWindowExt},
};
use memory_protocol::memory::{
    By, Filed, Forgotten, Learned, Memory, MemoryId, Place, Used, UsedIn,
};
use runtime_protocol::{
    command::{ChatSummary, CommandError, ErrorReason, Reply},
    id::{ChatId, PromptId, Timestamp},
    log::Status,
    raw::RawJson,
    settings::{Group, Route, Rule, SettingId},
};
use support::{NARROW, NOW, Screen, WIDE, chat};
use swarm_protocol::{
    action::{Action, Actor, Say},
    agent::Wake,
    book::Kept,
    history::{Outcome, Round},
    id::{AgentId, MessageId, TalkId},
    time::{DAY, HOUR, MINUTE},
    timer::Timer,
    window::Reach,
};

const LONG_NAME: &str = "Keeper of every harbour, ledger and greenhouse on atlas and orion";

/// The agent the examples have, one that it started, and a talk between them.
fn with_a_talk(screen: &mut Screen, cx: &mut TestAppContext) -> (AgentId, AgentId, TalkId) {
    let work = Some(screen.work);
    let captain = screen.start("Release captain", Actor::Person, work);
    let reviewer = screen.start("Reviewer", Actor::Agent(captain), work);
    let talk = screen.talk(captain, reviewer, "Is harbour ready?");
    screen.connect(cx);
    (captain, reviewer, talk)
}

fn add_round(screen: &mut Screen, agent: AgentId, summary: &str, started_at: Timestamp) {
    let kept = &screen.book.agents[&agent];
    let round = Kept {
        scope: kept.scope,
        version: 1,
        value: Round {
            started_at,
            ended_at: Timestamp(started_at.0 + 5 * MINUTE),
            chat: kept.value.chat,
            wakes: vec![Wake::Timer],
            outcome: Outcome::Done,
            summary: summary.to_owned(),
            tokens: Some(40_000),
        },
    };
    let rounds = screen.book.rounds.entry(agent).or_default();
    rounds.insert(PromptId::generate(), round);
}

#[gpui_kit::test]
fn the_first_agent_is_made_in_a_dialog_and_shows_before_the_server_answers(
    cx: &mut TestAppContext,
) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    assert!(screen.sees("Give an agent a duty", cx));

    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| window.input("Disk keeper", cx));
    screen.write("Duty", "Keep every machine below 80% full.", cx);
    screen.click("Create agent", cx);

    assert!(screen.sees("Disk keeper, Starting a round", cx));
    let Action::Start(start) = screen.confirm(cx) else {
        panic!("not a start");
    };
    assert_eq!(start.name, "Disk keeper");
    assert_eq!(start.group, Some(screen.work));
    assert_eq!(start.duty.timer, Some(Timer::Every { minutes: 120 }));
    assert_eq!(start.duty.tokens_a_day, 5_000_000);
    assert!(screen.sees("Disk keeper, Starting a round", cx));
}

#[gpui_kit::test]
fn a_dialog_says_what_is_missing_and_stays_open(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| window.input("Disk keeper", cx));

    screen.click("Create agent", cx);

    let problems = screen.act(cx, |window, _| window.find_all("problem").len());
    assert_eq!(problems, 1);
    assert!(screen.sees("Create agent", cx));
    assert!(screen.asked.is_empty());
}

#[gpui_kit::test]
fn a_dialog_for_a_second_agent_starts_empty(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| window.input("Disk keeper", cx));
    screen.click("Cancel", cx);

    screen.click_id("first-agent", cx);

    let name = screen.act(cx, |window, _| {
        let name = window.find_by_label("Name");
        name.value().map(ToOwned::to_owned)
    });
    assert_eq!(name.unwrap_or_default(), "");
}

#[gpui_kit::test]
fn the_last_choice_at_the_foot_of_a_low_dialog_can_be_reached(cx: &mut TestAppContext) {
    let mut screen = Screen::sized(NARROW, px(480.), cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-2000.)));
        window.scroll("duty-form", down, cx);
    });

    screen.click("Tokens a day: 5 million", cx);
    screen.click("100 million", cx);

    assert!(screen.sees("Tokens a day: 100 million", cx));
}

#[gpui_kit::test]
fn an_action_shows_at_once_and_is_taken_back_if_the_server_refuses(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);

    screen.click("Pause", cx);
    assert!(screen.sees("Disk keeper, Paused", cx));

    let refused = screen.refuse("Other machines changed this. Try again.", cx);
    assert_eq!(refused, Action::Pause { agent });
    assert!(screen.sees("Disk keeper, Waits for a message", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    assert!(screen.sees("Disk keeper, Paused", cx));
    screen.confirm(cx);
    assert!(screen.agent(agent).paused);
    assert!(screen.sees("Disk keeper, Paused", cx));
}

#[gpui_kit::test]
fn an_action_made_while_the_server_was_away_is_sent_once_it_is_back(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);

    screen.closed_for = Some("Swarm does not run on this machine");
    screen.close_channel();
    screen.settle(cx);
    assert_eq!(
        screen.starting_with("Swarm cannot be reached.", cx).len(),
        1
    );
    screen.click("Pause", cx);
    assert!(screen.asked.is_empty());
    assert!(screen.sees("Disk keeper, Paused", cx));

    screen.closed_for = None;
    cx.executor().advance_clock(Duration::from_secs(5));
    assert_eq!(screen.confirm(cx), Action::Pause { agent });
    assert!(
        screen
            .starting_with("Swarm cannot be reached.", cx)
            .is_empty()
    );
    assert!(screen.sees("Disk keeper, Paused", cx));
}

#[gpui_kit::test]
fn without_a_network_the_window_names_the_way_out(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.reach = Reach::NoNetwork;
    screen.connect(cx);

    assert_eq!(screen.starting_with("Agents need a network", cx).len(), 1);
    assert!(screen.sees("Open Runtime settings", cx));
}

#[gpui_kit::test]
fn an_older_runtime_can_be_restarted_from_every_page(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.closed_for = Some("Swarm does not run on this machine");
    screen.connect_to_other("An older version runs", cx);

    for page in ["Map", "History", "Usage and limits", "Groups"] {
        screen.click(page, cx);
        assert!(screen.sees("An older version runs", cx), "{page}");
    }

    assert!(
        screen
            .starting_with("Swarm cannot be reached.", cx)
            .is_empty()
    );
    screen.click("Restart Runtime", cx);
    assert_eq!(screen.restarts, 1);
    assert!(!screen.sees("An older version runs", cx));
}

#[gpui_kit::test]
fn the_page_of_an_agent_offers_the_restart_once(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.has_chat(agent, Status::Idle);
    screen.connect_to_other("An older version runs", cx);
    screen.click("Disk keeper, Waits for a message", cx);

    assert_eq!(screen.starting_with("Restart Runtime", cx).len(), 1);
}

#[gpui_kit::test]
fn the_list_shows_only_the_agents_of_the_chosen_group(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let work = Some(screen.work);
    screen.start("Release captain", Actor::Person, work);
    screen.start("Gardener", Actor::Person, None);
    screen.connect(cx);

    screen.click("Show: All groups", cx);
    screen.click("Work", cx);

    assert!(screen.sees("Release captain, Waits for a message", cx));
    assert!(!screen.sees("Gardener, Waits for a message", cx));
}

#[gpui_kit::test]
fn the_agents_that_need_the_person_come_first(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.start("Archivist", Actor::Person, None);
    let asks = screen.start("Reviewer", Actor::Person, None);
    screen.has_chat(asks, Status::Waiting);
    screen.connect(cx);

    let asks = screen.place("Reviewer, Needs you", cx);
    let waits = screen.place("Archivist, Waits for a message", cx);
    assert!(asks.top() < waits.top());
}

#[gpui_kit::test]
fn an_agent_can_be_opened_with_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    add_round(&mut screen, agent, "Freed 4 GB on atlas.", NOW);
    screen.connect(cx);

    let round = "Done, 14:00 UTC: Freed 4 GB on atlas.";
    for _ in 0..40 {
        for key in ["escape", "tab", "enter"] {
            screen.act(cx, |window, cx| window.press(key, cx));
        }

        if screen.sees(round, cx) {
            return;
        }
    }

    panic!("the keyboard does not reach the agent");
}

#[gpui_kit::test]
fn the_keyboard_works_after_the_page_with_the_focus_is_left(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Agents and talks", cx);
    screen.click("Usage and limits", cx);
    assert!(screen.sees("Agents and talks", cx));

    for _ in 0..5 {
        screen.act(cx, |window, cx| {
            window.press("tab", cx);
            window.press("enter", cx);
        });
        if screen.sees("Disk keeper, Waits for a message", cx) {
            return;
        }
    }

    panic!("the keyboard does not reach the list");
}

#[gpui_kit::test]
fn picking_an_agent_on_the_map_shows_its_duty(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    assert!(!screen.sees("Side panel", cx));

    screen.act(cx, |window, cx| {
        let entries = window.find_all_by_label("Disk keeper, Waits for a message");
        let node = entries
            .iter()
            .find(|entry| entry.role() == Some(Role::Button));
        let place = node.unwrap().bounds().center();
        window.drag(place, place, cx);
    });

    assert!(screen.sees("Duty: Keep every machine below 80% full.", cx));
    screen.click("Open Disk keeper", cx);
    assert!(screen.sees("Rounds", cx));
}

#[gpui_kit::test]
fn a_talk_opens_from_the_map_and_the_person_can_join_in(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let (_, _, talk) = with_a_talk(&mut screen, cx);

    screen.click("Release captain says: Is harbour ready?", cx);
    assert!(screen.sees("Release captain, 14:00 UTC: Is harbour ready?", cx));

    screen.act(cx, |window, cx| {
        window.input("Wait for billing.", cx);
        window.press("enter", cx);
    });
    assert!(screen.sees("You, 14:00 UTC: Wait for billing.", cx));
    let Action::Say(said) = screen.confirm(cx) else {
        panic!("nothing was said");
    };
    assert_eq!((said.talk, said.text.as_str()), (talk, "Wait for billing."));
    assert!(screen.sees("You, 14:00 UTC: Wait for billing.", cx));
}

#[gpui_kit::test]
fn a_message_names_the_chat_it_is_about_if_its_group_may_read_it(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let (captain, _, talk) = with_a_talk(&mut screen, cx);
    let (own, foreign) = (ChatId::generate(), ChatId::generate());
    let titled = |id, group, title: &str| ChatSummary {
        title: Some(title.to_owned()),
        ..chat(id, group)
    };
    screen.others = vec![
        titled(own, Some(screen.work), "Fix the harbour tests"),
        titled(foreign, None, "Plan the garden"),
    ];
    let about = |chat| {
        Action::Say(Box::new(Say {
            message: MessageId::generate(),
            text: "See this chat.".to_owned(),
            link: Some(chat),
            talk,
            start: None,
        }))
    };
    screen.happen(Actor::Agent(captain), &about(own));
    screen.tell(cx);
    screen.click("Release captain says: See this chat.", cx);
    assert!(screen.sees("Open Fix the harbour tests", cx));

    screen.happen(Actor::Agent(captain), &about(foreign));
    screen.tell(cx);
    assert!(screen.sees("Open Conversation", cx));
    assert!(!screen.sees("Open Plan the garden", cx));
}

fn add_memory(screen: &mut Screen, text: &str, by: By, used: Option<ChatId>) -> MemoryId {
    let id = MemoryId::generate();
    let chats = used.map(|chat| UsedIn { chat, at: NOW });
    let memory = Memory {
        id,
        text: text.to_owned(),
        filed: Filed {
            place: Place::Group(screen.work),
            subject: "harbour".to_owned(),
            heading: "Releases".to_owned(),
        },
        learned: Learned {
            at: Timestamp(NOW.0 - DAY),
            by,
            said_by_person: false,
        },
        checked: None,
        used: Used {
            times: used.iter().count() as u64,
            chats: chats.into_iter().collect(),
        },
        changes: Vec::new(),
        forgotten: None,
        imported: None,
    };
    screen.memories.memories.insert(id, memory);
    id
}

#[gpui_kit::test]
fn an_agent_shows_the_memories_it_learned_or_used(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let captain = screen.start("Release captain", Actor::Person, Some(screen.work));
    let chat = screen.agent(captain).chat;
    let other = By::Agent(ChatId::generate());
    add_memory(&mut screen, "Harbour goes first.", By::Agent(chat), None);
    add_memory(&mut screen, "Tests take 4 minutes.", other, Some(chat));
    add_memory(&mut screen, "Billing is slow.", other, None);
    let forgotten = add_memory(&mut screen, "Ship on Monday.", By::Agent(chat), None);
    let memory = screen.memories.memories.get_mut(&forgotten).unwrap();
    memory.forgotten = Some(Forgotten {
        at: NOW,
        by: By::Person,
        reason: None,
    });
    screen.connect(cx);

    screen.click("Release captain, Waits for a message", cx);
    screen.click("Memories", cx);

    assert!(screen.sees("Tests take 4 minutes., Used today", cx));
    assert!(screen.sees("Harbour goes first., Learned yesterday", cx));
    let used = screen.place("Tests take 4 minutes., Used today", cx);
    let learned = screen.place("Harbour goes first., Learned yesterday", cx);
    assert!(used.top() < learned.top());
    assert!(screen.starting_with("Billing is slow.", cx).is_empty());
    assert!(screen.starting_with("Ship on Monday.", cx).is_empty());
    assert!(screen.sees("Open Memories", cx));
}

#[gpui_kit::test]
fn an_agreement_says_that_it_was_saved_only_if_memories_has_it(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let (captain, reviewer, talk) = with_a_talk(&mut screen, cx);
    let chat = screen.agent(captain).chat;
    let kept = add_memory(&mut screen, "Harbour goes first.", By::Agent(chat), None);
    let other = screen.talk(reviewer, captain, "Who tests billing?");
    let end = |talk, memory| Action::EndTalk {
        talk,
        agreement: Some("Harbour goes first.".to_owned()),
        memory: Some(memory),
    };
    screen.tell(cx);

    screen.click("Release captain says: Is harbour ready?", cx);
    screen.happen(Actor::Agent(captain), &end(talk, kept));
    screen.tell(cx);
    assert!(screen.sees("Saved in Memories, for Work", cx));

    screen.click("Map", cx);
    screen.click("Reviewer says: Who tests billing?", cx);
    screen.happen(Actor::Agent(captain), &end(other, MemoryId::generate()));
    screen.tell(cx);
    assert!(screen.sees("Agreed: Harbour goes first.", cx));
    assert!(!screen.sees("Saved in Memories, for Work", cx));
}

#[gpui_kit::test]
fn a_talk_keeps_what_was_typed_while_another_page_shows(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let (captain, reviewer, _) = with_a_talk(&mut screen, cx);
    let other = screen.talk(reviewer, captain, "Who tests billing?");
    screen.tell(cx);
    assert!(screen.book.talk(other).is_some());

    screen.click("Release captain says: Is harbour ready?", cx);
    screen.act(cx, |window, cx| window.input("Wait", cx));
    screen.click("Map", cx);
    screen.click("Reviewer says: Who tests billing?", cx);
    let typed = |screen: &mut Screen, cx: &mut TestAppContext| {
        let typed = screen.act(cx, |window, _| {
            let field = window.find_by_label("Join in");
            field.value().map(ToOwned::to_owned)
        });
        typed.unwrap_or_default()
    };
    assert_eq!(typed(&mut screen, cx), "");

    screen.click("Map", cx);
    screen.click("Release captain says: Is harbour ready?", cx);
    assert_eq!(typed(&mut screen, cx), "Wait");
}

/// What is in the field with this name.
fn typed(screen: &mut Screen, label: &str, cx: &mut TestAppContext) -> String {
    let typed = screen.act(cx, |window, _| {
        let named = window.find_all_by_label(label);
        let mut values = named.iter().filter_map(|element| element.value());
        values.next().map(ToOwned::to_owned)
    });
    typed.unwrap_or_default()
}

#[gpui_kit::test]
fn a_message_that_is_too_long_stays_in_the_field(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    with_a_talk(&mut screen, cx);
    screen.click("Release captain says: Is harbour ready?", cx);
    let words = "a".repeat(4001);
    screen.act(cx, |window, cx| {
        window.input(&words, cx);
        window.press("enter", cx);
    });
    assert!(screen.asked.is_empty());
    assert_eq!(typed(&mut screen, "Join in", cx), words);
}

#[gpui_kit::test]
fn instructions_that_were_not_saved_stay_in_the_field(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.start("Disk keeper", Actor::Person, None);
    screen.start("Gardener", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);
    screen.click("Instructions", cx);
    screen.write("Instructions", "Read the tests first.", cx);

    screen.click("Gardener, Waits for a message", cx);
    assert_eq!(typed(&mut screen, "Instructions", cx), "");
    screen.click("Disk keeper, Waits for a message", cx);
    let kept = typed(&mut screen, "Instructions", cx);
    assert_eq!(kept, "Read the tests first.");

    screen.click("Save", cx);
    screen.refuse("Other machines changed this. Try again.", cx);
    let kept = typed(&mut screen, "Instructions", cx);
    assert_eq!(kept, "Read the tests first.");
}

#[gpui_kit::test]
fn a_server_that_closes_again_at_once_is_left_alone_for_a_while(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.close_channel();
    screen.settle(cx);
    assert!(screen.is_open);

    screen.close_channel();
    screen.settle(cx);
    assert!(!screen.is_open);
    cx.executor().advance_clock(Duration::from_secs(5));
    screen.settle(cx);
    assert!(screen.is_open);
}

#[gpui_kit::test]
fn an_agent_is_deleted_only_after_a_question(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);

    screen.click("More for Disk keeper", cx);
    screen.click("Delete", cx);
    screen.settle(cx);
    assert!(screen.asked.is_empty());

    screen.click("Delete", cx);
    assert_eq!(screen.confirm(cx), Action::Delete { agent });
    assert!(screen.sees("Give an agent a duty", cx));
}

#[gpui_kit::test]
fn an_agent_moves_only_when_a_route_is_clicked(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    let name = "Everything that may take the whole night to do";
    for (id, value) in &mut screen.settings {
        if matches!(id, SettingId::Route(_)) {
            let mut route: Route = value.read().unwrap();
            route.name = name.to_owned();
            *value = RawJson::of(&route).unwrap();
        }
    }

    screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Agents and talks", cx);
    screen.click("Disk keeper, Waits for a message", cx);
    for share in [0.1, 0.5, 0.9] {
        screen.click("More for Disk keeper", cx);
        let entry = screen.place("Move to another route", cx);
        let x = entry.left() + entry.size.width * share;
        let place = point(x, entry.center().y);
        screen.act(cx, |window, cx| window.drag(place, place, cx));
        assert!(screen.asked.is_empty(), "a click at {share} moved it");
        screen.act(cx, |window, cx| window.press("escape", cx));
    }

    screen.click("More for Disk keeper", cx);
    screen.click(&format!("{name}, chosen"), cx);
    let moved = screen.confirm(cx);
    assert!(matches!(moved, Action::ChangeDuty { duty, .. } if duty.route.is_some()));
}

#[gpui_kit::test]
fn the_rule_for_starting_agents_is_changed_in_the_group(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);

    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);
    assert!(screen.sees("Work, starts agents: Deny", cx));

    let (changes, answer) = screen.changes.remove(0);
    let [(SettingId::Group(group), Some(value))] = changes.as_slice() else {
        panic!("not one group");
    };
    assert_eq!(*group, Some(screen.work));
    let changed: Group = value.read().unwrap();
    assert_eq!(changed.name, "Work");
    let rules: Vec<Rule> = changed
        .tools
        .values()
        .flat_map(|tools| tools.values().copied())
        .collect();
    assert_eq!(rules, [Rule::Deny]);

    let refused = CommandError {
        reason: ErrorReason::Unavailable,
        message: "Too few machines can be reached".to_owned(),
    };
    let refused = runtime_protocol::client::RequestError::Refused(refused);
    answer.send(Err::<Reply, _>(refused)).unwrap();
    assert!(screen.sees("Work, starts agents: Ask", cx));
    assert!(screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn the_map_goes_back_to_the_moment_picked_in_the_history(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.set_now(Timestamp(NOW.0 - 3 * HOUR));
    let agent = screen.start("Disk keeper", Actor::Person, None);
    add_round(
        &mut screen,
        agent,
        "Freed 4 GB on atlas.",
        Timestamp(NOW.0 - 2 * HOUR),
    );
    screen.happen(Actor::Person, &Action::Pause { agent });
    screen.set_now(NOW);
    screen.connect(cx);

    screen.click("History", cx);
    assert!(screen.sees("Disk keeper, 12:05 UTC: Freed 4 GB on atlas.", cx));
    screen.click("Disk keeper, 11:00 UTC: Started by you", cx);

    let time = screen.act(cx, |window, _| {
        let time = window.find("time");
        time.value().map(ToOwned::to_owned)
    });
    assert_eq!(time.as_deref(), Some("11:00 UTC"));
    screen.click("Back to now", cx);
    let time = screen.act(cx, |window, _| {
        let time = window.find("time");
        time.value().map(ToOwned::to_owned)
    });
    assert_eq!(time.as_deref(), Some("14:00 UTC"));
}

#[gpui_kit::test]
fn a_round_opens_from_the_page_of_its_agent(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.has_chat(agent, Status::Idle);
    let earlier = Timestamp(NOW.0 - 2 * HOUR);
    add_round(&mut screen, agent, "Freed 4 GB on atlas.", earlier);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);

    screen.click("Done, 12:00 UTC: Freed 4 GB on atlas.", cx);
    assert!(screen.sees("Today at 12:00 UTC", cx));

    screen.click("Back to all rounds", cx);
    assert!(screen.sees("Done, 12:00 UTC: Freed 4 GB on atlas.", cx));
}

#[gpui_kit::test]
fn the_name_in_a_narrow_window_has_all_the_room_beside_the_buttons(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Agents and talks", cx);
    screen.click("Disk keeper, Waits for a message", cx);

    let more = screen.place("More for Disk keeper", cx);
    let panel = screen.place("Open side panel", cx);
    assert!(panel.left() - more.right() < px(20.));

    screen.click("Agents and talks", cx);
    screen.click("History", cx);
    let panel = screen.place("Open side panel", cx);
    assert!(NARROW - panel.right() < px(20.));
}

#[gpui_kit::test]
fn a_long_name_leaves_the_buttons_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    let name = LONG_NAME;
    screen.start(name, Actor::Person, None);
    screen.connect(cx);
    screen.click("Agents and talks", cx);
    screen.click(&format!("{name}, Waits for a message"), cx);

    let more = screen.place(&format!("More for {name}"), cx);
    let panel = screen.place("Open side panel", cx);
    assert!(more.right() <= panel.left());
    assert!(panel.right() <= NARROW);
}

#[gpui_kit::test]
fn an_agent_picked_on_the_map_opens_from_a_button_that_fits_its_long_name(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    screen.start(LONG_NAME, Actor::Person, None);
    screen.connect(cx);
    screen.click(&format!("{LONG_NAME}, Waits for a message"), cx);

    let open = screen.place(&format!("Open {LONG_NAME}"), cx);
    assert!(open.left() >= px(0.) && open.right() <= NARROW);
}

#[gpui_kit::test]
fn what_went_wrong_fits_a_narrow_window(cx: &mut TestAppContext) {
    Screen::new(NARROW, cx).connect(cx);
    let width = cx.update(|cx| cx.theme().notification.width);
    assert!(width <= NARROW - px(32.));
}

fn nothing_sticks_out(width: Pixels, cx: &mut TestAppContext) {
    let mut screen = Screen::new(width, cx);
    let (captain, ..) = with_a_talk(&mut screen, cx);
    let earlier = Timestamp(NOW.0 - 2 * HOUR);
    let summary = "Released harbour, and wrote to everybody who waits for billing about the delay";
    add_round(&mut screen, captain, summary, earlier);
    screen.tell(cx);
    let pages = [
        "Map",
        "History",
        "Usage and limits",
        "Groups",
        "All talks",
        "Release captain, Waits for a message",
        "Release harbour before billing?, 1 message, just now",
    ];
    for page in pages {
        if width == NARROW {
            screen.click("Agents and talks", cx);
        }

        screen.click(page, cx);
        let sticks_out: Vec<String> = screen.act(cx, |window, _| {
            let elements = window.elements();
            let outside = elements.iter().filter(|element| {
                let bounds = element.bounds();
                element.visible() && (bounds.left() < px(0.) || bounds.right() > width)
            });
            outside
                .filter_map(|element| element.label().map(ToOwned::to_owned))
                .collect()
        });
        assert!(sticks_out.is_empty(), "{page} at {width}: {sticks_out:?}");
    }
}

#[gpui_kit::test]
fn every_page_fits_a_narrow_window(cx: &mut TestAppContext) {
    nothing_sticks_out(NARROW, cx);
}

#[gpui_kit::test]
fn every_page_fits_a_wide_window(cx: &mut TestAppContext) {
    nothing_sticks_out(WIDE, cx);
}

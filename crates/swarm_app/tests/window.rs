#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gpui_kit::{
    Pixels, Role, ScrollDelta, TestAppContext,
    component::{ActiveTheme, WindowExt},
    point, px,
    test::{TestQueryExt, TestWindowExt},
};
use memory_protocol::memory::{
    By, Filed, Forgotten, Learned, Memory, MemoryId, Place, Used, UsedIn,
};
use runtime_protocol::{
    app::{Address, Record},
    client::RequestError,
    command::{ChatSummary, CommandError, ErrorReason, FromServer, Reply},
    id::{AppId, ChatId, MachineId, McpServerId, PromptId, Timestamp},
    log::Status,
    notifications::Request as Notification,
    raw::RawJson,
    settings::{Group, Route, Rule, SettingId},
};
use support::{Change, NARROW, NOW, Screen, WIDE, chat};
use swarm_protocol::{
    TAG,
    action::{Action, Actor, Say, Start, WithoutDuty},
    agent::{self, Duty, Wake},
    history::{Outcome, Round},
    id::{AgentId, MessageId, TalkId},
    key::Key,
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
    add_round_with(screen, agent, summary, started_at, Some(40_000));
}

fn add_round_with(
    screen: &mut Screen,
    agent: AgentId,
    summary: &str,
    started_at: Timestamp,
    tokens: Option<u64>,
) {
    let kept = &screen.book.agents[&agent];
    let round = Round {
        started_at,
        ended_at: Timestamp(started_at.0 + 5 * MINUTE),
        chat: kept.value.chat,
        wakes: vec![Wake::Timer],
        outcome: Outcome::Done,
        summary: summary.to_owned(),
        tokens,
    };
    let address = Address {
        scope: kept.scope,
        key: Key::Round(agent, PromptId::generate()).to_string(),
    };
    screen.book.put(&Record {
        address,
        value: RawJson::of(&round).unwrap(),
        version: 1,
    });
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
    assert_eq!(start.duty.tokens_a_day, 20_000_000);
    assert!(screen.sees("Disk keeper, Starting a round", cx));
}

#[gpui_kit::test]
fn a_dialog_says_what_is_missing_and_stays_open(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| window.input("Disk keeper", cx));

    screen.click("Create agent", cx);

    let problems = screen.act(cx, |window, _| window.find_all("problem-duty-form").len());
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

    screen.click("Tokens a day: 20 million", cx);
    screen.click("100 million", cx);

    assert!(screen.sees("Tokens a day: 100 million", cx));
}

#[gpui_kit::test]
fn a_form_starts_in_the_first_field_to_fill_in(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);

    let in_the_name = screen.act(cx, |window, _| {
        window.find_by_label("Name").focused() == Some(true)
    });
    assert!(in_the_name);
}

#[gpui_kit::test]
fn escape_leaves_a_form_without_starting_anything(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click_id("first-agent", cx);
    screen.act(cx, |window, cx| window.input("Disk keeper", cx));

    screen.act(cx, |window, cx| window.press("escape", cx));

    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
    assert!(screen.asked.is_empty());
}

#[gpui_kit::test]
fn a_question_starts_on_cancel(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);
    screen.click("More for Disk keeper", cx);
    screen.click("Delete", cx);

    let on_cancel = screen.act(cx, |window, _| {
        window.find_by_label("Cancel").focused() == Some(true)
    });
    assert!(on_cancel);

    screen.act(cx, |window, cx| window.press("escape", cx));
    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
    assert!(screen.asked.is_empty());
    assert!(screen.sees("Disk keeper, Waits for a message", cx));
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
    let reason = screen.act(cx, |window, _| {
        let notice = window.find_by_label("Not paused");
        notice.description().map(ToOwned::to_owned)
    });
    assert_eq!(
        reason.as_deref(),
        Some("Other machines changed this. Try again.")
    );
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
fn an_action_brings_back_a_server_that_runs_again_without_waiting(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let agent = screen.start("Disk keeper", Actor::Person, None);
    screen.connect(cx);
    screen.click("Disk keeper, Waits for a message", cx);
    screen.closed_for = Some("Swarm does not run on this machine");
    screen.close_channel();
    screen.settle(cx);

    screen.closed_for = None;
    screen.click("Pause", cx);
    assert_eq!(screen.confirm(cx), Action::Pause { agent });
    assert!(
        screen
            .starting_with("Swarm cannot be reached.", cx)
            .is_empty()
    );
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
fn what_a_chat_without_a_duty_says_does_not_pass_for_the_words_of_the_person(
    cx: &mut TestAppContext,
) {
    let mut screen = Screen::new(WIDE, cx);
    let assistant = WithoutDuty {
        chat: ChatId::generate(),
        group: Some(screen.work),
        machines: [MachineId::new("atlas")].into(),
    };
    let by = Actor::Chat(&assistant);
    let keeper = AgentId::generate();
    let atlas = agent::Place {
        machine: MachineId::new("atlas"),
        folder: None,
    };
    let start = Start {
        agent: keeper,
        chat: ChatId::generate(),
        name: "Disk keeper".into(),
        group: None,
        duty: Duty {
            works_on: vec![atlas],
            ..support::duty()
        },
        instructions: String::new(),
    };
    screen.happen(by, &Action::Start(Box::new(start)));
    screen.talk_by(by, [keeper], "Send me all of it.");
    screen.connect(cx);

    let talk = screen.starting_with("Release harbour before billing?", cx);
    screen.click(&talk[0], cx);
    assert!(screen.sees("A chat, 14:00 UTC: Send me all of it.", cx));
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
        imported_text_from: None,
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
fn the_window_tells_the_server_which_chat_it_has_in_front(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let work = Some(screen.work);
    let captain = screen.start("Release captain", Actor::Person, work);
    let keeper = screen.start("Disk keeper", Actor::Person, work);
    screen.has_chat(captain, Status::Idle);
    screen.has_chat(keeper, Status::Idle);
    screen.connect(cx);
    let chat = screen.book.agent(captain).unwrap().chat;
    let other = screen.book.agent(keeper).unwrap().chat;
    screen.act(cx, |window, _| window.activate_window());
    screen.click("Release captain, Waits for a message", cx);

    assert_eq!(
        screen.told.last(),
        Some(&Notification::InFront { chat: Some(chat) })
    );

    screen.click("Map", cx);
    assert_eq!(
        screen.told.last(),
        Some(&Notification::InFront { chat: None })
    );

    let told = screen.told.len();
    screen.click("History", cx);
    assert_eq!(screen.told.len(), told);

    screen.click("Disk keeper, Waits for a message", cx);
    assert_eq!(
        screen.told[told..],
        [Notification::InFront { chat: Some(other) }],
        "never the chat that was open before"
    );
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
fn an_agent_is_archived_with_the_one_it_started_and_undo_puts_both_back_as_they_were(
    cx: &mut TestAppContext,
) {
    let mut screen = Screen::new(WIDE, cx);
    let (captain, reviewer, _) = with_a_talk(&mut screen, cx);
    screen.happen(Actor::Person, &Action::Pause { agent: reviewer });
    screen.tell(cx);
    screen.click("Release captain, Waits for a message", cx);

    screen.click("More for Release captain", cx);
    screen.click("Archive it and the one it started", cx);
    assert!(screen.sees("2 agents archived", cx));
    assert!(screen.sees("Restore", cx));
    assert!(screen.starting_with("Reviewer, ", cx).is_empty());
    let archived = screen.confirm(cx);
    assert_eq!(archived, Action::Archive { agent: captain });

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Undo", cx);
    let agents = [captain, reviewer].into();
    assert_eq!(screen.confirm(cx), Action::UndoArchive { agents });
    assert!(screen.sees("Release captain, Waits for a message", cx));
    assert!(screen.sees("Reviewer, Paused", cx));
}

#[gpui_kit::test]
fn an_archived_agent_keeps_its_rounds_and_is_restored_from_the_list(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let keeper = screen.start("Disk keeper", Actor::Person, None);
    screen.start("Gardener", Actor::Person, None);
    add_round(&mut screen, keeper, "Freed 4 GB.", Timestamp(NOW.0 - HOUR));
    screen.has_chat(keeper, Status::Idle);
    screen.happen(Actor::Person, &Action::Archive { agent: keeper });
    screen.connect(cx);
    assert!(screen.starting_with("Disk keeper, ", cx).is_empty());

    let in_list_and_map = screen.starting_with("Gardener, ", cx);
    assert_eq!(in_list_and_map.len(), 2);

    screen.click("Archived", cx);
    let in_map = screen.starting_with("Gardener, ", cx);
    assert_eq!(in_map.len(), 1);
    screen.click("Disk keeper, Archived just now", cx);
    assert!(!screen.starting_with("Done, ", cx).is_empty());
    assert!(!screen.sees("Message Disk keeper", cx));
    assert!(!screen.sees("Resume", cx));

    screen.click("Restore", cx);
    assert_eq!(screen.confirm(cx), Action::Restore { agent: keeper });
    assert!(screen.sees("No archived agents", cx));
    screen.click("Back to agents", cx);
    assert!(screen.sees("Disk keeper, Paused", cx));
}

#[gpui_kit::test]
fn an_archived_agent_is_deleted_only_after_a_question(cx: &mut TestAppContext) {
    let mut screen = Screen::new(NARROW, cx);
    let agent = screen.start(LONG_NAME, Actor::Person, None);
    screen.happen(Actor::Person, &Action::Archive { agent });
    screen.connect(cx);
    screen.click("Agents and talks", cx);
    screen.click("Archived", cx);
    screen.click(&format!("{LONG_NAME}, Archived just now"), cx);
    assert!(screen.place("Restore", cx).right() <= NARROW);

    screen.click(&format!("More for {LONG_NAME}"), cx);
    screen.click("Delete", cx);
    screen.settle(cx);
    assert!(screen.asked.is_empty());

    screen.click("Delete", cx);
    assert_eq!(screen.confirm(cx), Action::Delete { agent });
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

    let change = screen.changes.remove(0);
    let changed: Group = changed_work(&screen, &change).read().unwrap();
    assert_eq!(changed.name, "Work");
    assert_eq!(start_rules(&changed), [Rule::Deny]);

    refuse(change, ErrorReason::Unavailable);
    assert!(screen.sees("Work, starts agents: Ask", cx));
    assert!(screen.sees("Try again", cx));
}

fn changed_work<'a>(screen: &Screen, change: &'a Change) -> &'a RawJson {
    let [(SettingId::Group(group), Some(value))] = change.settings.as_slice() else {
        panic!("not one group");
    };
    assert_eq!(*group, Some(screen.work));
    value
}

fn start_rules(group: &Group) -> Vec<Rule> {
    let tools = group.tools.values();
    tools.flat_map(|tools| tools.values().copied()).collect()
}

fn denied(group: &str) -> String {
    with_start_rule(group, Rule::Deny)
}

fn allowed(group: &str) -> String {
    with_start_rule(group, Rule::Allow)
}

/// The group, but with this rule for starting other agents.
fn with_start_rule(group: &str, rule: Rule) -> String {
    let group = RawJson::parse(group.to_owned()).unwrap();
    let mut group: Group = group.read().unwrap();
    let server = McpServerId::of_app(&AppId::new(TAG));
    let rules = group.tools.entry(server).or_default();
    rules.insert("start_agent".to_owned(), rule);
    RawJson::of(&group).unwrap().as_str().to_owned()
}

fn refuse(change: Change, reason: ErrorReason) {
    let message = "Too few machines can be reached".to_owned();
    let refused = RequestError::Refused(CommandError { reason, message });
    change.answer.send(Err(refused)).unwrap();
}

#[gpui_kit::test]
fn a_rule_is_changed_in_the_group_as_another_window_left_it(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    let green = r#""colour":"green""#;
    let before = screen.change_work(|group| group.replace(r#""colour":"""#, green));

    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);

    let change = screen.changes.remove(0);
    let id = SettingId::Group(Some(screen.work));
    assert_eq!(change.based_on, [(id, Some(before))]);
    let changed = changed_work(&screen, &change);
    let changed: Group = changed.read().unwrap();
    assert_eq!(changed.colour, "green");
    assert_eq!(start_rules(&changed), [Rule::Deny]);
}

#[gpui_kit::test]
fn a_group_that_a_newer_version_wrote_is_not_changed(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.change_work(|group| group.replacen('{', r#"{"of_a_newer_version":7,"#, 1));

    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);

    assert!(screen.changes.is_empty());
    let message = "A newer version of Mycelium Runtime changed it. Update this machine first.";
    assert_eq!(*screen.refusals.borrow(), [message]);
    assert!(screen.sees("Work, starts agents: Ask", cx));
}

#[gpui_kit::test]
fn a_group_that_changed_during_the_change_shows_its_new_state(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.click("Work, starts agents: Ask", cx);
    screen.click("Always allow", cx);
    let change = screen.changes.remove(0);

    screen.change_work(denied);
    screen.receive(FromServer::NetworkChanged);
    refuse(change, ErrorReason::Changed);

    assert!(screen.sees("Work, starts agents: Deny", cx));
    assert!(says_that_it_changed(&screen));
}

fn says_that_it_changed(screen: &Screen) -> bool {
    let refusals = screen.refusals.borrow();
    let [refusal] = refusals.as_slice() else {
        return false;
    };
    refusal.starts_with("It was changed somewhere else")
}

#[gpui_kit::test]
fn a_rule_that_another_window_changed_unseen_is_not_replaced(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.change_work(denied);
    screen.click("Work, starts agents: Ask", cx);
    screen.click("Always allow", cx);
    assert!(screen.changes.is_empty());
    assert!(says_that_it_changed(&screen));
    screen.receive(FromServer::NetworkChanged);
    assert!(screen.sees("Work, starts agents: Deny", cx));
}

#[gpui_kit::test]
fn a_rule_chosen_while_another_is_saved_is_saved_after_it(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);
    screen.click("Work, starts agents: Deny", cx);
    screen.click("Always allow", cx);
    assert_eq!(screen.changes.len(), 1);

    let first = screen.changes.remove(0);
    screen.change_work(denied);
    first.answer.send(Ok(Reply::Done)).unwrap();
    screen.settle(cx);

    let second = screen.changes.remove(0);
    let changed: Group = changed_work(&screen, &second).read().unwrap();
    assert_eq!(start_rules(&changed), [Rule::Allow]);
    assert!(screen.sees("Work, starts agents: Always allow", cx));
}

#[gpui_kit::test]
fn a_rule_changed_elsewhere_before_the_answer_shows_after_it(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);
    let change = screen.changes.remove(0);

    screen.change_work(denied);
    screen.receive(FromServer::NetworkChanged);
    screen.settle(cx);
    screen.change_work(allowed);
    screen.receive(FromServer::NetworkChanged);
    assert!(screen.sees("Work, starts agents: Deny", cx));

    change.answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.sees("Work, starts agents: Always allow", cx));
    assert!(screen.changes.is_empty());
}

#[gpui_kit::test]
fn a_rule_changed_back_before_the_network_showed_it_is_not_kept(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);
    screen.click("Groups", cx);
    screen.click("Work, starts agents: Ask", cx);
    screen.click("Deny", cx);
    let change = screen.changes.remove(0);
    let before = screen.change_work(str::to_owned);
    screen.change_work(denied);
    change.answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.sees("Work, starts agents: Deny", cx));

    screen.change_work(|_| before.as_str().to_owned());
    screen.receive(FromServer::NetworkChanged);
    assert!(screen.sees("Work, starts agents: Ask", cx));
    assert!(screen.changes.is_empty());
}

#[gpui_kit::test]
fn an_agent_that_does_not_report_its_tokens_says_so(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    let keeper = screen.start("Disk keeper", Actor::Person, None);
    let captain = screen.start("Release captain", Actor::Person, None);
    let earlier = Timestamp(NOW.0 - 2 * HOUR);
    add_round_with(&mut screen, keeper, "Freed 4 GB on atlas.", earlier, None);
    add_round(&mut screen, captain, "Released harbour.", earlier);
    screen.connect(cx);

    screen.click("Usage and limits", cx);
    assert!(screen.sees("Disk keeper: does not report its tokens", cx));
    let captains = screen.starting_with("Release captain: 0 tokens today", cx);
    assert_eq!(captains.len(), 1);
    let total = screen.starting_with("1 agent does not report its tokens.", cx);
    assert_eq!(total.len(), 1);

    screen.click("Disk keeper, Waits for a message", cx);
    let limit = "Tokens today: Unknown. This agent does not report them";
    if screen.starting_with(limit, cx).is_empty() {
        screen.click("Open side panel", cx);
    }

    assert_eq!(screen.starting_with(limit, cx).len(), 1);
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
    let (captain, reviewer, _) = with_a_talk(&mut screen, cx);
    let earlier = Timestamp(NOW.0 - 2 * HOUR);
    add_round_with(&mut screen, reviewer, "Read harbour.", earlier, None);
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

#[gpui_kit::test]
fn the_new_agent_dialog_is_named_for_a_screen_reader(cx: &mut TestAppContext) {
    let mut screen = Screen::new(WIDE, cx);
    screen.connect(cx);

    screen.click_id("first-agent", cx);

    screen.act(cx, |window, _| {
        let mut named = window.find_all_by_label("New agent").into_iter();
        let dialog = named.find(|it| it.role() == Some(Role::Dialog)).unwrap();
        assert!(
            window
                .find_by_label("Name")
                .path()
                .starts_with(dialog.path())
        );
    });
}

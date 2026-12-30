#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gpui_kit::{Pixels, TestAppContext, px};
use runtime_client::desktop::{Served, Update};
use runtime_protocol::{
    desktop::{Command, Frame, Input, Request, State},
    id::{ChatId, HarnessId},
    log::Status,
    settings::Role,
};
use support::{World, machine, workspace};

const WIDE: Pixels = px(1280.);
const VIEW: &str = "The desktop of this chat";
const IN_CONTROL: &str = "The desktop of this chat. Ctrl+Shift+Tab leaves it";
const NARROW: Pixels = px(360.);

/// A workspace on atlas with its Desktop tab open.
fn looking(width: Pixels, cx: &mut TestAppContext) -> World {
    let (atlas, setting) = machine("atlas", true, Role::ControlPlane);
    looking_at(atlas, setting, width, cx)
}

fn looking_at(
    on: runtime_protocol::command::MachineSummary,
    setting: support::Setting,
    width: Pixels,
    cx: &mut TestAppContext,
) -> World {
    let mut summary = workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5);
    summary.machine = Some(on.machine.clone());
    summary.agent = Some(HarnessId::new("claude"));
    let chat = summary.chat;
    let mut world = World::new(vec![summary]);
    world.machines = vec![on];
    world.settings = vec![setting];
    world.open(width, cx);
    if width == NARROW {
        world.click("Show sidebar", cx);
    }

    world.open_workspace(chat, cx);
    if width == NARROW {
        world.click("Show side panel", cx);
        world.click("Part: Git", cx);
    }

    assert!(world.desktops.is_empty(), "nobody looks at it yet");
    world.click("Desktop", cx);
    assert_eq!(opened(&world), [chat]);
    world
}

fn opened(world: &World) -> Vec<ChatId> {
    world.desktops.iter().map(|desktop| desktop.chat).collect()
}

fn newest(world: &mut World) -> &mut Served {
    world.desktops.last_mut().unwrap()
}

fn say(world: &mut World, state: State, has_control: bool, cx: &mut TestAppContext) {
    let update = Update::State { state, has_control };
    newest(world).updates.send(update).unwrap();
    world.settle(cx);
}

fn show_frame(world: &mut World, cx: &mut TestAppContext) {
    let frame = Frame {
        width: 160,
        height: 100,
        pixels: vec![200; 160 * 100 * 4].into(),
    };
    newest(world).frames.send(Some(frame)).unwrap();
    world.settle(cx);
}

fn asked(world: &mut World) -> Vec<Request> {
    let requests = &mut newest(world).requests;
    std::iter::from_fn(|| requests.try_recv().ok()).collect()
}

fn asked_for(world: &mut World) -> Vec<Command> {
    let commands = asked(world)
        .into_iter()
        .filter_map(|request| match request {
            Request::Command(command) => Some(command),
            Request::Input(_) => None,
        });
    commands.collect()
}

fn take_over(world: &mut World, cx: &mut TestAppContext) {
    say(world, State::Agent, false, cx);
    show_frame(world, cx);
    world.click("Take over", cx);
    assert_eq!(asked_for(world), [Command::TakeOver]);
    say(world, State::TakenOver, true, cx);
}

#[gpui_kit::test]
fn a_desktop_is_followed_only_while_somebody_looks(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);

    world.click("Files", cx);
    assert!(newest(&mut world).updates.is_closed());

    world.click("Desktop", cx);
    assert_eq!(world.desktops.len(), 2);
    world.click("Close side panel", cx);
    assert!(newest(&mut world).updates.is_closed());
}

#[gpui_kit::test]
fn each_state_says_what_to_do_about_it(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    let missing = State::Missing(vec!["sway".to_owned(), "wayvnc".to_owned()]);
    let cases = [
        (
            State::Off,
            "VNC is off on atlas",
            Some("Open Runtime settings"),
        ),
        (
            missing,
            "atlas needs these programs for a desktop",
            Some("Check again"),
        ),
        (State::None, "No desktop yet", Some("Start desktop")),
        (State::Starting, "Starting the desktop", None),
        (State::Stopped, "The desktop stopped", Some("Start again")),
        (State::Idle, "Not in use", Some("Take over")),
        (State::Agent, "claude is using it", Some("Take over")),
    ];
    let actions: Vec<&str> = cases.iter().filter_map(|(.., action)| *action).collect();
    for (state, words, action) in cases {
        say(&mut world, state, false, cx);
        show_frame(&mut world, cx);
        assert!(world.sees(words, cx), "{words}");
        for known in &actions {
            assert_eq!(world.sees(known, cx), action == Some(*known), "{words}");
        }
    }
}

#[gpui_kit::test]
fn a_start_shows_at_once_and_a_failure_says_why(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    say(&mut world, State::None, false, cx);

    world.click("Start desktop", cx);
    assert!(world.sees("Starting the desktop", cx));
    assert_eq!(asked_for(&mut world), [Command::Start]);

    say(&mut world, State::Starting, false, cx);
    say(&mut world, State::Stopped, false, cx);
    let why = "Sway ended before it was ready";
    let update = Update::Error(why.to_owned());
    newest(&mut world).updates.send(update).unwrap();
    world.settle(cx);
    assert!(world.sees("The desktop stopped", cx));
    assert!(world.sees(why, cx));

    world.click("Start again", cx);
    say(&mut world, State::Starting, false, cx);
    say(&mut world, State::Idle, false, cx);
    assert!(!world.sees(why, cx));
}

#[gpui_kit::test]
fn a_person_who_took_over_types_and_points_until_they_hand_back(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    take_over(&mut world, cx);
    assert!(world.sees("The agent waits until you hand back", cx));
    assert!(world.sees("Back to the chat", cx), "it has the whole page");

    world.type_text("a", cx);
    world.press("tab", cx);
    let key = |keysym, down| Request::Input(Input::Key { keysym, down });
    let typed = [
        key(0x61, true),
        key(0x61, false),
        key(0xff09, true),
        key(0xff09, false),
    ];
    assert_eq!(asked(&mut world), typed);

    world.click(IN_CONTROL, cx);
    let pointer = |buttons| {
        let (x, y) = (80, 50);
        Request::Input(Input::Pointer { x, y, buttons })
    };
    assert_eq!(asked(&mut world), [pointer(0), pointer(1), pointer(0)]);

    world.click("Hand back", cx);
    assert!(
        world.sees("claude is using it", cx),
        "before Runtime says so"
    );
    assert_eq!(asked_for(&mut world), [Command::HandBack]);
    say(&mut world, State::Agent, false, cx);
    world.type_text("a", cx);
    assert!(asked(&mut world).is_empty());
}

#[gpui_kit::test]
fn control_stays_when_the_person_goes_back_to_the_chat(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    take_over(&mut world, cx);

    world.click("Back to the chat", cx);
    world.click("Files", cx);
    assert!(!newest(&mut world).updates.is_closed());

    world.click("Desktop", cx);
    assert_eq!(world.desktops.len(), 1);
    world.click("Hand back", cx);
    say(&mut world, State::Idle, false, cx);
    world.click("Files", cx);
    assert!(newest(&mut world).updates.is_closed());
}

#[gpui_kit::test]
fn a_refused_take_over_goes_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    say(&mut world, State::Idle, false, cx);
    show_frame(&mut world, cx);

    world.click("Take over", cx);
    assert!(world.sees("Hand back", cx));
    asked(&mut world);
    let update = Update::Error("The desktop refused this action".to_owned());
    newest(&mut world).updates.send(update).unwrap();
    world.settle(cx);
    assert!(world.sees("Take over", cx));
    assert!(world.sees(VIEW, cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    world.click("Try again", cx);
    assert_eq!(asked_for(&mut world), [Command::TakeOver]);
}

#[gpui_kit::test]
fn a_person_only_looks_while_another_window_has_control(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    say(&mut world, State::TakenOver, false, cx);
    show_frame(&mut world, cx);
    let words = "View only. Another window has control.";
    for _ in ["tab", "page"] {
        assert!(world.sees(words, cx));
        assert!(world.sees(VIEW, cx));
        for button in ["Take over", "Hand back", "More for this desktop"] {
            assert!(!world.sees(button, cx), "{button}");
        }

        if world.sees("Expand the desktop", cx) {
            world.click("Expand the desktop", cx);
        }
    }

    world.click(VIEW, cx);
    world.type_text("a", cx);
    assert!(asked(&mut world).is_empty());
}

#[gpui_kit::test]
fn the_menu_restarts_and_stops_it(cx: &mut TestAppContext) {
    let mut world = looking(WIDE, cx);
    say(&mut world, State::Agent, false, cx);
    show_frame(&mut world, cx);

    world.click("More for this desktop", cx);
    world.click("Restart desktop", cx);
    assert!(world.sees("Starting the desktop", cx));

    say(&mut world, State::Idle, false, cx);
    show_frame(&mut world, cx);
    world.click("More for this desktop", cx);
    world.click("Stop desktop", cx);
    assert!(world.sees("No desktop yet", cx));
    assert_eq!(asked_for(&mut world), [Command::Restart, Command::Stop]);
}

#[gpui_kit::test]
fn a_machine_out_of_reach_keeps_its_last_picture_without_buttons(cx: &mut TestAppContext) {
    let (orion, setting) = machine("orion", false, Role::Worker);
    let mut world = looking_at(orion, setting, WIDE, cx);
    say(&mut world, State::Idle, false, cx);
    show_frame(&mut world, cx);

    world.desktops.clear();
    world.settle(cx);
    assert!(world.sees("orion is out of reach", cx));
    assert!(world.sees(VIEW, cx));
    for button in ["Take over", "Expand the desktop", "More for this desktop"] {
        assert!(!world.sees(button, cx), "{button}");
    }

    cx.executor().advance_clock(Duration::from_secs(6));
    world.settle(cx);
    say(&mut world, State::Idle, false, cx);
    assert!(world.sees("Not in use", cx), "it is found again");
}

#[gpui_kit::test]
fn nothing_is_cut_off_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut world = looking(NARROW, cx);
    say(&mut world, State::Agent, false, cx);
    show_frame(&mut world, cx);
    let shown = [
        "Part: Desktop",
        "claude is using it",
        "Expand the desktop",
        "More for this desktop",
        "Close side panel",
        "Take over",
        VIEW,
    ];
    assert!(world.cut_off(&shown, NARROW, cx).is_empty());

    world.click("Take over", cx);
    say(&mut world, State::TakenOver, true, cx);
    let page = [
        "Back to the chat",
        "Hand back",
        "More for this desktop",
        IN_CONTROL,
    ];
    assert!(world.cut_off(&page, NARROW, cx).is_empty());
}

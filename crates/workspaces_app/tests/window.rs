#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gpui_kit::{Pixels, TestAppContext, component::WindowExt, px, test::TestQueryExt};
use runtime_protocol::{
    command::{ChatSummary, Command, FromServer, StartChat},
    id::{AccountId, ChatId, HarnessId, MachineId, ModelId, RouteId, Timestamp},
    log::{ChatFolder, Status},
    notifications::Request as Notification,
    raw::RawJson,
    settings::{Group, GroupPolicy, Role, Route, RouteChoice, RouteStep, SettingId},
};
use serde_json::Value;
use support::{NOW, World, machine, workspace};
use workspaces_protocol::{
    message::{Request, What},
    record::{Flag, Goal, GoalLimits, GoalState, Item, Key, Todo, TodoState, Workspace},
};

const WIDE: Pixels = px(1280.);

fn seen(minutes: u64) -> Item {
    Item::Workspace(Workspace {
        seen_at: Some(Timestamp(NOW - minutes * 60_000)),
        ..Workspace::default()
    })
}

#[gpui_kit::test]
fn workspaces_are_listed_by_where_they_stand(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let ready = workspace("Update image library", "/code/tidepool", Status::Idle, 40);
    let settled = workspace("Tag the release", "/code/harbour", Status::Idle, 90);
    let settled_chat = settled.chat;
    let mut world = World::new(vec![working, ready, settled]);
    world.records = vec![(None, Key::Workspace(settled_chat), seen(80))];
    world.open(WIDE, cx);

    for heading in ["Working", "Ready to review", "Settled (1)"] {
        assert!(world.sees(heading, cx), "{heading}");
    }

    assert!(!world.sees("Needs input", cx), "nothing waits");
    let row = "Tag the release, harbour, 1h";
    assert!(!world.sees(row, cx));
    world.click("Settled (1)", cx);
    assert!(world.sees(row, cx));
}

#[gpui_kit::test]
fn the_window_tells_the_server_which_chat_it_has_in_front(cx: &mut TestAppContext) {
    let ready = workspace("Update image library", "/code/tidepool", Status::Idle, 40);
    let settled = workspace("Tag the release", "/code/harbour", Status::Idle, 90);
    let (chat, other) = (ready.chat, settled.chat);
    let mut world = World::new(vec![ready, settled]);
    world.open(WIDE, cx);
    world.act(cx, |window, _| window.activate_window());
    world.open_workspace(chat, cx);
    world.settle(cx);

    assert_eq!(
        world.told().last(),
        Some(&Notification::InFront { chat: Some(chat) })
    );

    world.click("History", cx);
    world.settle(cx);
    assert_eq!(
        world.told().last(),
        Some(&Notification::InFront { chat: None })
    );

    world.click("Tag the release, harbour, 28 Dec", cx);
    world.settle(cx);
    assert_eq!(
        world.told(),
        [Notification::InFront { chat: Some(other) }],
        "never the chat that was open before"
    );

    world.settle(cx);
    assert!(world.told().is_empty());
}

#[gpui_kit::test]
fn opening_a_workspace_marks_it_as_seen_and_leaves_it_in_its_place(cx: &mut TestAppContext) {
    let ready = workspace("Update image library", "/code/tidepool", Status::Idle, 40);
    let (chat, at) = (ready.chat, ready.last_active);
    let mut world = World::new(vec![ready]);
    world.open(WIDE, cx);

    world.act(cx, |window, _| window.activate_window());
    world.open_workspace(chat, cx);

    let whats: Vec<What> = world.changes().into_iter().map(|c| c.what).collect();
    assert_eq!(whats, [What::Seen { chat, at }]);
    assert!(world.sees("Ready to review", cx));
}

#[gpui_kit::test]
fn a_refused_change_is_taken_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.records = vec![(None, Key::Goal(chat), Item::Goal(goal("Every test passes")))];
    world.refuses = Some("The control plane is out of reach".to_owned());
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.click("Pause", cx);
    assert!(world.sees("Pause", cx), "it runs on");

    world.refuses = None;
    cx.executor().advance_clock(Duration::from_secs(1));
    assert!(world.sees("The goal was not paused", cx));
    world.click("Try again", cx);
    assert!(world.sees("Resume", cx));
    let paused = What::PauseGoal { chat };
    let asked = world.changes();
    assert_eq!(asked.iter().filter(|c| c.what == paused).count(), 2);
}

#[gpui_kit::test]
fn a_change_shows_before_the_server_has_answered(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.records = vec![(None, Key::Goal(chat), Item::Goal(goal("Every test passes")))];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.is_silent = true;
    world.click("Pause", cx);
    assert!(world.sees("Resume", cx));
}

#[gpui_kit::test]
fn a_goal_with_a_wrong_limit_is_not_set(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.click("More for this workspace", cx);
    world.click("Set a goal", cx);
    world.type_text("Every test passes", cx);
    world.press("tab", cx);
    world.type_text("soon", cx);
    world.press("enter", cx);
    assert!(world.sees("Enter a time such as 2h or 90m", cx));
    assert!(world.changes().is_empty());

    for _ in 0.."soon".len() {
        world.press("backspace", cx);
    }

    world.type_text("2h", cx);
    world.press("enter", cx);
    let limits = GoalLimits {
        time_ms: Some(2 * 60 * 60_000),
        ..GoalLimits::default()
    };
    let text = "Every test passes".to_owned();
    let whats: Vec<What> = world.changes().into_iter().map(|c| c.what).collect();
    assert_eq!(whats, [What::SetGoal { chat, text, limits }]);
}

#[gpui_kit::test]
fn the_to_do_list_opens_to_show_every_step(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let todo = |text: &str, state| Todo {
        text: text.to_owned(),
        state,
    };
    let todos = vec![
        todo("Read the tables", TodoState::Done),
        todo("Write the test", TodoState::Current),
    ];
    let mut world = World::new(vec![working]);
    world.records = vec![(None, Key::Todos(chat), Item::Todos(todos))];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    assert!(!world.sees("Read the tables, done", cx));
    world.click("To do, 1 of 2", cx);
    assert!(world.sees("Read the tables, done", cx));
    assert!(world.sees("Write the test, now", cx));
}

#[gpui_kit::test]
fn a_flagged_workspace_can_be_answered_where_it_is_listed(cx: &mut TestAppContext) {
    let idle = workspace("Water the garden", "/code/allotment", Status::Idle, 12);
    let chat = idle.chat;
    let flag = Flag {
        message: "Shall I start on Monday?".to_owned(),
        at: Timestamp(NOW - 12 * 60_000),
    };
    let mut world = World::new(vec![idle]);
    world.records = vec![(None, Key::Flag(chat), Item::Flag(flag))];
    world.open(WIDE, cx);

    world.click("Needs you, 1", cx);
    world.click("Reply", cx);
    world.type_text("Yes", cx);
    world.press("enter", cx);

    let is_sent = |command: &Command| {
        matches!(command, Command::SendPrompt { chat: to, content, .. }
        if *to == chat && content.as_str().contains("Yes"))
    };
    assert!(world.commands.iter().any(is_sent));
    assert!(world.sees("Needs you", cx), "nothing waits any more");
}

#[gpui_kit::test]
fn a_machine_that_only_shows_chats_follows_another_one(cx: &mut TestAppContext) {
    let (own, own_role) = machine("willow", true, Role::Viewer);
    let (other, other_role) = machine("orion", false, Role::Worker);
    let server = other.machine.clone();
    let mut world = World::new(Vec::new());
    world.machines = vec![own, other];
    world.settings = vec![own_role, other_role];
    world.open(WIDE, cx);

    let follows = world.asked.iter();
    let mut follows = follows.filter(|(_, request)| *request == Request::Follow);
    assert_eq!(follows.next().unwrap().0, Some(server));
    assert_eq!(follows.next(), None);
}

#[gpui_kit::test]
fn the_records_are_followed_again_after_a_new_connection(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    let named = |name: &str| {
        Item::Workspace(Workspace {
            name: Some(name.to_owned()),
            ..Workspace::default()
        })
    };
    world.records = vec![(None, Key::Workspace(chat), named("Billing names"))];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);
    assert!(world.sees("Billing names", cx));

    world.records = vec![(None, Key::Workspace(chat), named("Ledger names"))];
    world.reconnect(cx);
    assert!(world.sees("Ledger names", cx));
}

#[gpui_kit::test]
fn a_server_that_was_away_brings_the_records_again_and_takes_changes(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.records = vec![(None, Key::Goal(chat), Item::Goal(goal("Every test passes")))];
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.closed_for = Some("Workspaces does not run on this machine");
    world.close_servers(cx);
    world.click("Pause", cx);
    let paused = What::PauseGoal { chat };
    assert!(!world.changes().iter().any(|change| change.what == paused));
    assert!(world.sees("Pause", cx), "it runs on");

    world.closed_for = None;
    let renamed = Workspace {
        name: Some("Ledger names".to_owned()),
        ..Workspace::default()
    };
    let renamed = (None, Key::Workspace(chat), Item::Workspace(renamed));
    world.records.push(renamed);
    cx.executor().advance_clock(Duration::from_secs(5));
    world.settle(cx);
    assert!(world.sees("Ledger names", cx));
    world.click("Pause", cx);
    assert!(world.changes().iter().any(|change| change.what == paused));
    assert!(world.sees("Resume", cx));
}

#[gpui_kit::test]
fn a_chosen_folder_has_to_exist(cx: &mut TestAppContext) {
    let mut world = World::new(Vec::new());
    world
        .folders
        .insert("/home/sam".to_owned(), vec!["code".to_owned()]);
    world
        .folders
        .insert("/home/sam/code".to_owned(), vec!["harbour".to_owned()]);
    world.open(WIDE, cx);

    world.click("Folder: No folder", cx);
    world.click("Choose another folder", cx);
    world.click("code", cx);
    assert!(world.sees("harbour", cx));
    world.click("harbour", cx);
    assert!(world.sees("There is no folder /home/sam/code/harbour", cx));

    world.click("Choose this folder", cx);
    assert!(world.sees("Folder: code", cx));
}

/// A window on atlas that can start chats in No Group.
fn ready_to_start(list: Vec<ChatSummary>) -> World {
    let route = RouteId::generate();
    let everyday = Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness: HarnessId::new("claude"),
                model: ModelId::new("large"),
                account: AccountId::generate(),
                effort: None,
            }],
        }],
    };
    let (atlas, setting) = machine("atlas", true, Role::ControlPlane);
    let group = Group {
        name: "No Group".to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: [atlas.machine.clone()].into(),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: [route].into(),
        default_route: Some(route),
        tools: Default::default(),
        server_rules: Default::default(),
        readers: Default::default(),
    };
    let mut world = World::new(list);
    world.add_machine((atlas, setting));
    world.settings.extend([
        (SettingId::Route(route), RawJson::of(&everyday).unwrap()),
        (SettingId::Group(None), RawJson::of(&group).unwrap()),
    ]);
    world
}

fn started(world: &World) -> &StartChat {
    let mut starts = world.commands.iter().filter_map(|command| match command {
        Command::StartChat(start) => Some(start),
        _ => None,
    });
    starts.next().unwrap()
}

#[gpui_kit::test]
fn a_workspace_starts_without_a_folder_and_has_files_and_terminals(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    world.open(WIDE, cx);
    world.click("Message", cx);
    world.type_text("Compare three tablets", cx);
    world.click("Send", cx);

    let start = started(&world).clone();
    assert_eq!(start.folder, ChatFolder::Throwaway);
    assert_eq!(start.place.machine, Some(MachineId::new("atlas-id")));
    let summary = ChatSummary {
        chat: start.chat,
        machine: start.place.machine,
        folder: ChatFolder::Throwaway,
        path: Some("/srv/runtime/folders/tablets".to_owned()),
        ..workspace("Compare three tablets", "", Status::Working, 0)
    };
    world.receive(FromServer::ChatChanged(summary));
    assert!(
        world.sees("Compare three tablets, now", cx),
        "without the name of a folder"
    );

    world.click("Files", cx);
    world.click("Terminal", cx);
    let chat = start.chat;
    let asked = |is_wanted: fn(&Request) -> Option<ChatId>| {
        let mut asked = world.asked.iter().map(|(_, request)| is_wanted(request));
        asked.any(|asked| asked == Some(chat))
    };
    assert!(asked(|request| match request {
        Request::Files { chat, .. } => Some(*chat),
        _ => None,
    }));
    assert!(asked(|request| match request {
        Request::OpenTerminal { chat, .. } => Some(*chat),
        _ => None,
    }));

    world.click("More for this workspace", cx);
    assert!(world.sees("Open folder", cx));
}

#[gpui_kit::test]
fn a_chosen_folder_can_be_left_out_again(cx: &mut TestAppContext) {
    let (atlas, _) = machine("atlas", true, Role::ControlPlane);
    let known = ChatSummary {
        machine: Some(atlas.machine),
        ..workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5)
    };
    let mut world = ready_to_start(vec![known]);
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    world.click("harbour, /code/harbour", cx);
    world.click("Folder: harbour", cx);
    world.click("No folder", cx);
    assert!(world.sees("Folder: No folder", cx));

    world.click("Message", cx);
    world.type_text("Compare three tablets", cx);
    world.click("Send", cx);
    assert_eq!(started(&world).folder, ChatFolder::Throwaway);
}

#[gpui_kit::test]
fn deleting_says_what_becomes_of_the_folder(cx: &mut TestAppContext) {
    let kept = workspace("Rename the tables", "/code/ledger", Status::Idle, 1);
    let own = ChatSummary {
        folder: ChatFolder::Throwaway,
        ..workspace("Compare three tablets", "/srv/tablets", Status::Idle, 2)
    };
    let chats = [
        (kept.chat, "Its folder stays."),
        (own.chat, "The chat and the files in its folder are deleted"),
    ];
    let mut world = World::new(vec![kept, own]);
    world.open(WIDE, cx);
    for (chat, says) in chats {
        world.open_workspace(chat, cx);
        world.click("More for this workspace", cx);
        world.click("Delete", cx);
        let heard = Value::Object(world.heard(cx)).to_string();
        assert!(heard.contains(says), "{says}");
        world.press("escape", cx);
    }
}

#[gpui_kit::test]
fn a_narrow_window_shows_the_list_or_the_page(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(px(360.), cx);
    assert!(!world.sees("Groups: All groups", cx));

    world.click("Show sidebar", cx);
    assert!(world.sees("Groups: All groups", cx));
    world.open_workspace(chat, cx);
    assert!(!world.sees("Groups: All groups", cx));
    assert!(world.sees("More for this workspace", cx));
}

#[gpui_kit::test]
fn a_rename_starts_in_the_name_it_shows(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.click("More for this workspace", cx);
    world.click("Rename", cx);
    let is_on_name = world.act(cx, |window, _| {
        let name = window.find_by_label("Name");
        name.focused() == Some(true)
    });
    assert!(is_on_name, "the name has the keyboard");

    world.type_text("Renaming the tables", cx);
    world.press("escape", cx);
    let is_open = world.act(cx, |window, cx| window.has_active_dialog(cx));
    assert!(!is_open, "the dialog is closed");
    assert!(world.changes().is_empty(), "nothing was renamed");
}

#[gpui_kit::test]
fn a_deleted_workspace_leaves_nothing_behind(cx: &mut TestAppContext) {
    let working = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);

    world.click("More for this workspace", cx);
    world.click("Delete", cx);
    world.click("Delete", cx);
    let is_delete = |command: &Command| matches!(command, Command::DeleteChat { .. });
    assert!(world.commands.iter().any(is_delete));
    assert!(world.changes().is_empty(), "it is not gone yet");

    world.receive(FromServer::ChatGone { chat });
    world.settle(cx);
    let whats: Vec<What> = world.changes().into_iter().map(|c| c.what).collect();
    assert_eq!(whats, [What::Forget { chat }]);
}

fn goal(text: &str) -> Goal {
    Goal {
        text: text.to_owned(),
        limits: GoalLimits::default(),
        state: GoalState::Active,
        worked_ms: 0,
        working_since: None,
        prompt: None,
        tokens: None,
        has_unknown_tokens: false,
        has_unknown_short_window: false,
        has_unknown_weekly_window: false,
        turns: 1,
    }
}

#[gpui_kit::test]
fn a_goal_says_that_its_token_limit_cannot_be_checked(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let why = "This agent does not report all of its tokens, so the token limit cannot be checked";
    let limited = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let unlimited = workspace("Fix the timer", "/code/allotment", Status::Working, 5);
    let (chat, other) = (limited.chat, unlimited.chat);
    let without_limit = Goal {
        has_unknown_tokens: true,
        ..goal("Every test passes")
    };
    let limits = GoalLimits {
        tokens: Some(1_000),
        ..GoalLimits::default()
    };
    let with_limit = Goal {
        limits,
        ..without_limit.clone()
    };
    let mut world = World::new(vec![limited, unlimited]);
    world.records = vec![
        (None, Key::Goal(chat), Item::Goal(with_limit)),
        (None, Key::Goal(other), Item::Goal(without_limit)),
    ];
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    assert_eq!(world.cut_off(&[why], NARROW, cx), [""; 0]);

    world.click("Show sidebar", cx);
    world.open_workspace(other, cx);
    assert!(world.sees("Pause", cx));
    assert!(!world.sees(why, cx));
}

#[gpui_kit::test]
fn a_goal_says_which_usage_limits_cannot_be_checked(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let short = "This account does not report its 5-hour usage, so that limit cannot be checked";
    let weekly = "This account does not report its weekly usage, so that limit cannot be checked";
    let limited = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    let unlimited = workspace("Fix the timer", "/code/allotment", Status::Working, 5);
    let met = workspace("Retry failed webhooks", "/code/harbour", Status::Working, 9);
    let (chat, other, done) = (limited.chat, unlimited.chat, met.chat);
    let without_limit = Goal {
        has_unknown_short_window: true,
        has_unknown_weekly_window: true,
        ..goal("Every test passes")
    };
    let limits = GoalLimits {
        short_window: Some(80),
        weekly_window: Some(50),
        ..GoalLimits::default()
    };
    let with_limit = Goal {
        limits,
        ..without_limit.clone()
    };
    let is_done = Goal {
        state: GoalState::Done("All pass".to_owned()),
        ..with_limit.clone()
    };
    let mut world = World::new(vec![limited, unlimited, met]);
    world.records = vec![
        (None, Key::Goal(chat), Item::Goal(with_limit)),
        (None, Key::Goal(other), Item::Goal(without_limit)),
        (None, Key::Goal(done), Item::Goal(is_done)),
    ];
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    assert_eq!(world.cut_off(&[short, weekly], NARROW, cx), [""; 0]);

    for without_notes in [other, done] {
        world.click("Show sidebar", cx);
        world.open_workspace(without_notes, cx);
        assert!(world.sees("More for this goal", cx));
        assert!(!world.sees(short, cx));
        assert!(!world.sees(weekly, cx));
    }
}

#[gpui_kit::test]
fn history_finds_a_workspace_by_its_title_folder_or_branch(cx: &mut TestAppContext) {
    let hooks = workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5);
    let timer = workspace("Fix the timer", "/code/allotment", Status::Idle, 9);
    let mut world = World::new(vec![hooks.clone(), timer]);
    world.branches = vec![(hooks.chat, "queue-hooks".to_owned())];
    world.open(WIDE, cx);
    world.click("History", cx);
    assert!(world.sees("Fix the timer, allotment, 28 Dec", cx));

    world.click("Search titles, folders and branches", cx);
    for wanted in ["webhooks", "harbour", "queue"] {
        world.press("ctrl-a", cx);
        world.type_text(wanted, cx);
        let found = "Retry failed webhooks, harbour, queue-hooks, 28 Dec";
        assert!(world.sees(found, cx), "{wanted}");
        assert!(
            !world.sees("Fix the timer, allotment, 28 Dec", cx),
            "{wanted}"
        );
    }
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_nothing_that_needs_the_person(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let title = "Shorten the release notes and choose between the two headings";
    let workspace = workspace(title, "/code/harbour", Status::Idle, 5);
    let chat = workspace.chat;
    let mut world = World::new(vec![workspace]);
    let flag = Flag {
        message: "Which of the two headings do you prefer?".to_owned(),
        at: Timestamp(NOW),
    };
    let goal = goal("Every link in the release notes works in every language");
    world.records = vec![
        (None, Key::Flag(chat), Item::Flag(flag)),
        (None, Key::Goal(chat), Item::Goal(goal)),
    ];
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    let goal = ["Pause", "More for this goal"];
    assert_eq!(world.cut_off(&goal, NARROW, cx), [""; 0]);

    world.click("Needs you, 1", cx);
    let open = format!("Open {title}");
    let card = [open.as_str(), "Remove the flag", "Send reply"];
    assert_eq!(world.cut_off(&card, NARROW, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_workspace_shows_its_agent_before_it_is_opened(cx: &mut TestAppContext) {
    let mut kept = workspace("Rename the tables", "/code/ledger", Status::Working, 1);
    kept.agent = Some(HarnessId::new("codex"));
    let mut world = World::new(vec![kept]);
    world.open(WIDE, cx);

    assert!(world.sees("codex", cx));
}

#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, time::Duration};

use gpui_kit::{ClipboardItem, Pixels, TestAppContext, px, test::TestQueryExt};
use runtime_protocol::{
    command::{ChatSummary, Command, ErrorReason},
    git::{GIT_TOOLS, GitRules, GitTools},
    id::{GitToolId, MachineId},
    log::{ChatFolder, Status},
    raw::RawJson,
    settings::{Role, Rule, SettingId},
};
use support::{Repositories, World, machine, ready_to_start, record_settings, started, workspace};
use ui_chat::images::Message;

const WIDE: Pixels = px(1280.);
const NARROW: Pixels = px(360.);
const PAUSE: Duration = Duration::from_millis(200);
const HARBOUR: &str = "https://github.com/studio/harbour";
const HARVEST: &str = "https://github.com/sam/harvest";
const REMOVE_HARBOUR: &str = "Remove studio/harbour";

/// A workspace whose folder is on atlas.
fn on_atlas(title: &str, folder: &str, status: Status) -> ChatSummary {
    ChatSummary {
        machine: Some(MachineId::new("atlas-id")),
        ..workspace(title, folder, status, 5)
    }
}

fn asked_times(world: &World, tool: GitToolId) -> usize {
    let asked = world.searches.iter().filter(|(asked, _)| *asked == tool);
    asked.count()
}

/// A window whose group may clone from github.com.
fn with_github(width: Pixels, cx: &mut TestAppContext) -> World {
    let mut world = ready_to_start(Vec::new());
    world.git_tools(&[("https://github.com", Rule::Allow)]);
    world.open(width, cx);
    world
}

fn paste(world: &mut World, text: &str, cx: &mut TestAppContext) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
    world.press("secondary-v", cx);
}

/// The text of the first message that the window sent.
fn sent_text(world: &World) -> String {
    let mut sent = world.commands.iter().filter_map(|command| match command {
        Command::SendPrompt { content, .. } => Some(content.clone()),
        _ => None,
    });
    let first = sent.next().expect("a message was sent");
    Message::read(&first).text
}

fn how_many(world: &mut World, label: &str, cx: &mut TestAppContext) -> usize {
    world.act(cx, |window, _| window.find_all_by_label(label).len())
}

#[gpui_kit::test]
fn folders_and_repositories_are_found_in_one_search(cx: &mut TestAppContext) {
    let known = on_atlas("Retry failed webhooks", "/code/harbour", Status::Idle);
    let mut world = ready_to_start(vec![known]);
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    let found = vec![
        "https://github.com/studio/harbour",
        "https://github.com/sam/harvest",
    ];
    world
        .repositories
        .insert(tools[0], Repositories::Found(found));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);

    assert!(world.sees("Folders on atlas", cx));
    assert!(world.sees("harbour, /code/harbour", cx));
    assert!(world.sees("Repositories", cx));
    assert!(world.sees("harvest, github.com/sam", cx));
    assert!(world.sees("harbour, github.com/studio", cx));

    world.type_text("harv", cx);
    assert!(world.sees("harvest, github.com/sam", cx));
    assert!(
        !world.sees("harbour, /code/harbour", cx),
        "the folder is left out"
    );
    assert!(
        !world.sees("harbour, github.com/studio", cx),
        "the other repository is left out"
    );
    assert!(!world.sees("No folder", cx), "a search shows neither");
}

#[gpui_kit::test]
fn a_chosen_repository_is_cloned_into_a_folder_of_its_own(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    let harbour = vec!["https://github.com/studio/harbour"];
    world
        .repositories
        .insert(tools[0], Repositories::Found(harbour));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    world.click("harbour, github.com/studio", cx);
    assert!(world.sees("Repository: harbour", cx));

    world.click("Message", cx);
    world.type_text("Compare three tablets", cx);
    world.click("Send", cx);

    let start = started(&world).clone();
    assert_eq!(start.folder, ChatFolder::Throwaway);
    assert_eq!(start.place.machine, Some(MachineId::new("atlas-id")));
    let repository = start.repository.unwrap();
    assert_eq!(repository.tool, tools[0]);
    assert_eq!(repository.address, "https://github.com/studio/harbour");
}

#[gpui_kit::test]
fn a_group_that_may_not_clone_sees_only_folders(cx: &mut TestAppContext) {
    let known = on_atlas("Retry failed webhooks", "/code/harbour", Status::Idle);
    let mut world = ready_to_start(vec![known]);
    world.git_tools(&[("https://github.com", Rule::Deny)]);
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);

    assert!(world.sees("harbour, /code/harbour", cx));
    assert!(!world.sees("Repositories", cx));
    assert!(world.searches.is_empty(), "no server is asked");
}

#[gpui_kit::test]
fn the_repositories_of_one_server_show_while_another_loads(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[
        ("https://github.com", Rule::Allow),
        ("https://git.example.com", Rule::Allow),
    ]);
    let studio = vec!["https://github.com/studio/harbour"];
    let harvest = vec!["https://git.example.com/sam/harvest"];
    world
        .repositories
        .insert(tools[0], Repositories::Held(studio));
    world
        .repositories
        .insert(tools[1], Repositories::Held(harvest));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    assert!(
        world.sees("Loading repositories", cx),
        "nothing answered yet"
    );

    world.answer_repositories(Some(tools[0]), cx);
    assert!(
        world.sees("harbour, github.com/studio", cx),
        "the first one answered"
    );
    assert!(
        !world.sees("Loading repositories", cx),
        "a row is there to show"
    );
    assert!(
        !world.sees("harvest, git.example.com/sam", cx),
        "the other one still loads"
    );

    world.answer_repositories(Some(tools[1]), cx);
    assert!(world.sees("harvest, git.example.com/sam", cx));

    world.press("escape", cx);
    assert!(!world.sees("Folders on atlas", cx) && !world.sees("No folder", cx));
    world.click("Folder: No folder", cx);
    assert!(
        world.sees("harvest, git.example.com/sam", cx),
        "what is known shows at once the next time"
    );
    assert!(!world.sees("Loading repositories", cx));
}

#[gpui_kit::test]
fn a_server_that_did_not_answer_can_be_asked_again(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[
        ("https://github.com", Rule::Allow),
        ("https://git.example.com", Rule::Allow),
    ]);
    world
        .repositories
        .insert(tools[0], Repositories::Refused(ErrorReason::Unavailable));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    assert!(world.sees("github.com did not answer", cx));

    let harvest = vec!["https://github.com/sam/harvest"];
    world
        .repositories
        .insert(tools[0], Repositories::Found(harvest));
    world.click("Try again", cx);
    assert!(world.sees("harvest, github.com/sam", cx));
    assert!(!world.sees("github.com did not answer", cx));

    assert_eq!(asked_times(&world, tools[0]), 2, "the failed one is asked");
    assert_eq!(
        asked_times(&world, tools[1]),
        1,
        "the other one is left alone"
    );
}

#[gpui_kit::test]
fn an_expired_login_leads_to_the_page_of_the_tool(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let (_folder, said) = record_settings(&mut world);
    let tools = world.git_tools(&[("https://git.example.com", Rule::Allow)]);
    world
        .repositories
        .insert(tools[0], Repositories::Refused(ErrorReason::SignInNeeded));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    assert!(world.sees("git.example.com: login expired", cx));

    world.click("Sign in", cx);
    assert_eq!(
        fs::read_to_string(said).unwrap(),
        format!("tools\n{}\n", tools[0])
    );
    assert!(!world.sees("Sign in", cx), "the menu closed");
}

#[gpui_kit::test]
fn a_repository_that_two_tools_find_is_listed_once(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[
        ("https://git.example.com", Rule::Allow),
        ("https://git.example.com", Rule::Ask),
    ]);
    let harbour = "https://git.example.com/studio/harbour";
    let harvest = "https://git.example.com/sam/harvest";
    world
        .repositories
        .insert(tools[0], Repositories::Found(vec![harbour]));
    world
        .repositories
        .insert(tools[1], Repositories::Found(vec![harbour, harvest]));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    for label in [
        "harbour, git.example.com/studio",
        "harvest, git.example.com/sam",
    ] {
        assert_eq!(how_many(&mut world, label, cx), 1, "{label}");
    }
}

#[gpui_kit::test]
fn another_tool_at_the_address_opens_what_the_first_may_not_any_more(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[
        ("https://github.com", Rule::Allow),
        ("https://github.com", Rule::Allow),
    ]);
    world
        .repositories
        .insert(tools[0], Repositories::Found(vec![HARBOUR]));
    world
        .repositories
        .insert(tools[1], Repositories::Found(Vec::new()));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    world.click("harbour, github.com/studio", cx);

    let id = SettingId::Named(GIT_TOOLS.to_owned());
    let mut settings = world.settings.iter_mut();
    let (_, setting) = settings.find(|(known, _)| *known == id).unwrap();
    let mut changed: GitTools = setting.read().unwrap();
    changed.0.get_mut(&tools[0]).unwrap().no_group_rules = GitRules::DENY;
    *setting = RawJson::of(&changed).unwrap();
    world.reconnect(cx);
    assert!(world.sees("Repository: harbour", cx));

    world.click("Message", cx);
    world.type_text("Compare three tablets", cx);
    world.click("Send", cx);
    let repository = started(&world).repository.clone().unwrap();
    assert_eq!(repository.tool, tools[1]);
    assert_eq!(repository.address, HARBOUR);
}

#[gpui_kit::test]
fn a_server_that_failed_is_called_by_its_name(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[("https://git.example.com", Rule::Allow)]);
    world.name_git_tool(tools[0], "Willow GitLab");
    world
        .repositories
        .insert(tools[0], Repositories::Refused(ErrorReason::SignInNeeded));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    assert!(world.sees("Willow GitLab: login expired", cx));
}

#[gpui_kit::test]
fn an_answer_to_an_older_search_is_dropped(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    let harbour = vec!["https://github.com/studio/harbour"];
    world
        .repositories
        .insert(tools[0], Repositories::Held(harbour));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);

    world.type_text("harv", cx);
    cx.executor().advance_clock(PAUSE);
    world.settle(cx);
    world.answer_repositories(None, cx);

    assert!(
        !world.sees("harbour, github.com/studio", cx),
        "the answer to the first search is dropped"
    );
    assert!(world.sees("Nothing found", cx));
}

#[gpui_kit::test]
fn typing_asks_once_after_a_pause(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);

    world.type_text(" har", cx);
    world.type_text("bou", cx);
    world.type_text("r ", cx);
    assert_eq!(world.searches.len(), 1, "nothing is asked while typing");

    cx.executor().advance_clock(PAUSE);
    world.settle(cx);
    let asked = vec![(tools[0], String::new()), (tools[0], "harbour".to_owned())];
    assert_eq!(world.searches, asked);
}

#[gpui_kit::test]
fn another_machine_keeps_the_repository_and_drops_a_folder(cx: &mut TestAppContext) {
    let known = on_atlas("Retry failed webhooks", "/code/harbour", Status::Idle);
    let mut world = ready_to_start(vec![known]);
    world.add_machine(machine("orion", false, Role::Worker));
    world.add_machine(machine("willow", false, Role::Worker));
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    let harbour = vec!["https://github.com/studio/harbour"];
    world
        .repositories
        .insert(tools[0], Repositories::Found(harbour));
    world.open(WIDE, cx);

    world.click("Folder: No folder", cx);
    world.click("harbour, /code/harbour", cx);
    assert!(world.sees("Folder: harbour", cx));
    world.click("Machine: atlas", cx);
    world.click("orion", cx);
    assert!(world.sees("Folder: No folder", cx), "a folder is dropped");

    world.click("Folder: No folder", cx);
    world.click("harbour, github.com/studio", cx);
    assert!(world.sees("Repository: harbour", cx));
    world.click("Machine: orion", cx);
    world.click("willow", cx);
    assert!(world.sees("Repository: harbour", cx), "a repository stays");
}

#[gpui_kit::test]
fn a_repository_can_be_left_out_again(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    let tools = world.git_tools(&[("https://github.com", Rule::Allow)]);
    let harbour = vec!["https://github.com/studio/harbour"];
    world
        .repositories
        .insert(tools[0], Repositories::Found(harbour));
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);
    world.click("harbour, github.com/studio", cx);
    world.click("Repository: harbour", cx);
    world.click("No folder", cx);
    assert!(world.sees("Folder: No folder", cx));

    world.click("Message", cx);
    world.type_text("Compare three tablets", cx);
    world.click("Send", cx);
    let start = started(&world).clone();
    assert_eq!(start.folder, ChatFolder::Throwaway);
    assert!(start.repository.is_none());
}

#[gpui_kit::test]
fn the_arrow_keys_and_enter_choose_a_row(cx: &mut TestAppContext) {
    let known = on_atlas("Retry failed webhooks", "/code/harbour", Status::Idle);
    let mut world = ready_to_start(vec![known]);
    world.open(WIDE, cx);
    world.click("Folder: No folder", cx);

    world.press("down", cx);
    world.press("down", cx);
    world.press("enter", cx);
    assert!(
        world.sees("Folder: harbour", cx),
        "the second row is chosen"
    );
    assert!(!world.sees("Folders on atlas", cx), "the menu closed");
}

#[gpui_kit::test]
fn the_menu_fits_a_narrow_window(cx: &mut TestAppContext) {
    let folder = "/code/timetable-for-the-harbour-master-and-the-ferries";
    let known = on_atlas("Retry failed webhooks", folder, Status::Idle);
    let mut world = ready_to_start(vec![known]);
    let tools = world.git_tools(&[
        ("https://git.test", Rule::Allow),
        ("https://git.example.com", Rule::Allow),
        ("https://github.com", Rule::Allow),
    ]);
    world
        .repositories
        .insert(tools[1], Repositories::Refused(ErrorReason::Unavailable));
    world
        .repositories
        .insert(tools[2], Repositories::Refused(ErrorReason::SignInNeeded));
    let long = vec!["https://git.test/studio/web/platform/harbour-master-timetable-and-ferries"];
    world
        .repositories
        .insert(tools[0], Repositories::Found(long));
    world.open(NARROW, cx);
    world.click("Folder: No folder", cx);

    assert!(world.sees("Try again", cx));
    assert!(world.sees("Sign in", cx));
    assert_eq!(
        world.cut_off(
            &[
                "Try again",
                "Sign in",
                "timetable-for-the-harbour-master-and-the-ferries, /code/timetable-for-the-harbour-master-and-the-ferries",
                "harbour-master-timetable-and-ferries, git.test/studio/web/platform",
            ],
            NARROW,
            cx
        ),
        [""; 0]
    );
}

#[gpui_kit::test]
fn a_pasted_link_becomes_the_repository_and_stays_in_the_text(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    world.type_text("Look at ", cx);
    paste(&mut world, HARBOUR, cx);
    world.type_text(" please", cx);

    assert!(world.sees("Repository: harbour", cx));
    world.click("Send", cx);
    assert_eq!(sent_text(&world), format!("Look at {HARBOUR} please"));
    let repository = started(&world).repository.clone().unwrap();
    assert_eq!(repository.address, HARBOUR);
}

#[gpui_kit::test]
fn backspace_takes_the_whole_chip_away_and_undo_brings_it_back(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);
    assert!(world.sees(REMOVE_HARBOUR, cx));

    world.press("backspace", cx);
    assert!(!world.sees(REMOVE_HARBOUR, cx), "the chip went whole");
    assert!(world.sees("Folder: No folder", cx), "the control follows");

    world.press("secondary-z", cx);
    assert!(world.sees(REMOVE_HARBOUR, cx), "undo brings it back");
    assert!(world.sees("Repository: harbour", cx));

    world.press("secondary-y", cx);
    assert!(!world.sees(REMOVE_HARBOUR, cx), "redo takes it away again");
    assert!(world.sees("Folder: No folder", cx));
}

#[gpui_kit::test]
fn the_button_in_the_chip_takes_it_away(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    world.type_text("Look at ", cx);
    paste(&mut world, HARBOUR, cx);
    world.type_text(" please", cx);

    world.click(REMOVE_HARBOUR, cx);
    assert!(!world.sees(REMOVE_HARBOUR, cx));
    assert!(world.sees("Folder: No folder", cx), "the control follows");

    world.click("Send", cx);
    assert_eq!(sent_text(&world), "Look at  please", "the text stays");
}

#[gpui_kit::test]
fn another_choice_in_the_menu_leaves_the_link_as_text(cx: &mut TestAppContext) {
    let known = on_atlas("Retry failed webhooks", "/code/harbour", Status::Idle);
    let mut world = ready_to_start(vec![known]);
    world.git_tools(&[("https://github.com", Rule::Allow)]);
    world.open(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);
    assert!(world.sees("Repository: harbour", cx));

    world.click("Repository: harbour", cx);
    world.click("harbour, /code/harbour", cx);
    assert!(!world.sees(REMOVE_HARBOUR, cx), "the chip became text");
    assert!(world.sees("Folder: harbour", cx), "the folder is chosen");

    world.click("Send", cx);
    assert_eq!(sent_text(&world), HARBOUR, "the link is text");
    let start = started(&world).clone();
    assert_eq!(start.folder, ChatFolder::Chosen("/code/harbour".to_owned()));
    assert!(start.repository.is_none());
}

#[gpui_kit::test]
fn a_second_link_stays_text(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);
    paste(&mut world, HARVEST, cx);

    assert_eq!(how_many(&mut world, REMOVE_HARBOUR, cx), 1);
    assert_eq!(how_many(&mut world, "Remove sam/harvest", cx), 0);

    world.click("Send", cx);
    assert_eq!(sent_text(&world), format!("{HARBOUR}{HARVEST}"));
    let repository = started(&world).repository.clone().unwrap();
    assert_eq!(repository.address, HARBOUR, "the first one is chosen");
}

#[gpui_kit::test]
fn a_link_to_a_server_that_the_group_may_not_use_stays_text(cx: &mut TestAppContext) {
    let mut world = ready_to_start(Vec::new());
    world.git_tools(&[("https://github.com", Rule::Deny)]);
    world.open(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);

    assert_eq!(how_many(&mut world, REMOVE_HARBOUR, cx), 0);
    assert!(world.sees("Folder: No folder", cx), "nothing was chosen");

    world.click("Send", cx);
    assert_eq!(sent_text(&world), HARBOUR);
    assert!(started(&world).repository.is_none());
}

#[gpui_kit::test]
fn a_chip_is_still_there_after_opening_another_workspace(cx: &mut TestAppContext) {
    let known = workspace("Compare tablets", "/code/harbour", Status::Idle, 2);
    let chat = known.chat;
    let mut world = ready_to_start(vec![known]);
    world.git_tools(&[("https://github.com", Rule::Allow)]);
    world.open(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);

    world.open_workspace(chat, cx);
    world.press("ctrl-n", cx);
    assert!(world.sees(REMOVE_HARBOUR, cx), "the chip came back");
    assert!(world.sees("Repository: harbour", cx), "and its repository");
}

#[gpui_kit::test]
fn the_next_new_workspace_has_no_repository_from_the_last_link(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);
    world.click("Send", cx);
    assert_eq!(started(&world).repository.clone().unwrap().address, HARBOUR);

    world.press("ctrl-n", cx);
    assert!(world.sees("Folder: No folder", cx));
    assert!(!world.sees(REMOVE_HARBOUR, cx), "the text is empty");
}

#[gpui_kit::test]
fn copying_a_chip_copies_the_link(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    paste(&mut world, HARBOUR, cx);

    world.press("secondary-a", cx);
    world.press("secondary-c", cx);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(HARBOUR));
}

#[gpui_kit::test]
fn a_screen_reader_gets_the_link_in_the_text(cx: &mut TestAppContext) {
    let mut world = with_github(WIDE, cx);
    world.click("Message", cx);
    world.type_text("Look at ", cx);
    paste(&mut world, HARBOUR, cx);

    let heard = serde_json::Value::Object(world.heard(cx)).to_string();
    assert!(heard.contains(HARBOUR), "{heard}");
}

#[gpui_kit::test]
fn a_long_name_fits_a_narrow_window(cx: &mut TestAppContext) {
    let long = "https://github.com/studio/a-repository-whose-name-does-not-fit-anywhere";
    let mut world = with_github(NARROW, cx);
    world.click("Message", cx);
    paste(&mut world, long, cx);

    let remove = "Remove studio/a-repository-whose-name-does-not-fit-anywhere";
    assert!(world.sees(remove, cx), "the button is there");
    assert_eq!(world.cut_off(&[remove], NARROW, cx), [""; 0]);
}

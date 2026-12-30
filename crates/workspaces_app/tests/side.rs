#![allow(clippy::unwrap_used)]

mod support;

use std::{fs, os::unix::fs::PermissionsExt, process, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use gpui_kit::{ClipboardItem, Pixels, TestAppContext, px};
use runtime_protocol::{
    app::ChannelId,
    command::Command,
    id::{ChatId, PolicyId, Timestamp},
    log::Status,
    settings::GroupPolicy,
};
use support::{NOW, World, workspace};
use ui_appearance::TextSize;
use workspaces_protocol::{
    files::Entry,
    git::{
        ChangedFile, Commit, CommitSummary, FileChange, FileDiff, Hunk, Line, LineKind, OutOfReach,
        PullRequest, PullRequestState, Reply, Repository, Request, Side, StackBranch, State,
    },
    message::{self, TerminalId, ToWindow},
    record::{
        Item, Key, Walkthrough, WalkthroughChange, WalkthroughScope, WalkthroughSection,
        WalkthroughStep,
    },
};

const WIDE: Pixels = px(1280.);
const SERVER: &str = "git.example.com";

fn file(path: &str) -> ChangedFile {
    ChangedFile {
        path: path.to_owned(),
        old_path: None,
        change: FileChange::Changed,
        added: Some(18),
        removed: Some(4),
    }
}

fn repository(staged: &[&str], unstaged: &[&str]) -> Repository {
    Repository {
        branch: Some("retry-webhooks".to_owned()),
        upstream: Some("origin/retry-webhooks".to_owned()),
        ahead: 1,
        behind: 0,
        staged: staged.iter().map(|path| file(path)).collect(),
        unstaged: unstaged.iter().map(|path| file(path)).collect(),
        last_commit: Some("Add a queue for hooks".to_owned()),
        can_undo: true,
    }
}

fn diff(path: &str) -> FileDiff {
    let line = |kind, text: &str| Line {
        kind,
        text: text.to_owned(),
        ends_file: false,
    };
    FileDiff {
        path: path.to_owned(),
        old_path: None,
        hunks: vec![Hunk {
            old_start: 13,
            old_lines: 1,
            new_start: 13,
            new_lines: 2,
            lines: vec![
                line(LineKind::Removed, "send(hook).await.ok();"),
                line(LineKind::Added, "for delay in DELAYS {"),
                line(LineKind::Added, "}"),
            ],
        }],
        is_cut: false,
        is_binary: false,
    }
}

/// An open workspace whose folder has this repository.
fn world(repository: Repository) -> (World, ChatId) {
    let working = workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    let files = repository.staged.iter().chain(&repository.unstaged);
    world.git.diffs = files.map(|file| diff(&file.path)).collect();
    world.git.state = State::Repository(repository);
    (world, chat)
}

fn open(world: &mut World, chat: ChatId, width: Pixels, cx: &mut TestAppContext) {
    world.open(width, cx);
    world.open_workspace(chat, cx);
}

fn out_of_reach(why: OutOfReach) -> Reply {
    Reply::OutOfReach {
        server: SERVER.to_owned(),
        why,
    }
}

#[gpui_kit::test]
fn the_panel_shows_the_changes_and_the_diff_of_the_first_file(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &["tests/webhooks.rs"]));
    open(&mut world, chat, WIDE, cx);

    for label in [
        "Staged",
        "Not staged",
        "src/webhooks.rs, 18 added, 4 removed",
        "Added line 13: for delay in DELAYS {",
        "Switch branch, now on retry-webhooks",
    ] {
        assert!(world.sees(label, cx), "{label}");
    }
}

#[gpui_kit::test]
fn staging_shows_before_git_has_answered(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &["src/webhooks.rs"]));
    open(&mut world, chat, WIDE, cx);
    assert!(!world.sees("Staged", cx));

    world.git.holds = true;
    world.click("Stage src/webhooks.rs", cx);
    assert!(world.sees("Staged", cx));
    assert!(!world.sees("Not staged", cx));
    let paths = vec!["src/webhooks.rs".to_owned()];
    assert!(world.git.asked.contains(&Request::Stage { paths }));
}

#[gpui_kit::test]
fn a_file_that_was_not_staged_goes_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &["src/webhooks.rs"]));
    open(&mut world, chat, WIDE, cx);

    let refused = Err("Another program is using the repository".to_owned());
    world.git.answers.push_back(refused);
    world.click("Stage src/webhooks.rs", cx);
    assert!(world.sees("Not staged", cx));

    world.git.state = State::Repository(repository(&["src/webhooks.rs"], &[]));
    world.click("Try again", cx);
    assert!(world.sees("Staged", cx));
}

#[gpui_kit::test]
fn a_commit_needs_a_message(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    open(&mut world, chat, WIDE, cx);

    world.click("Commit", cx);
    assert!(world.sees("Enter a commit message", cx));
    let is_commit = |request: &Request| matches!(request, Request::Commit(_));
    assert!(!world.git.asked.iter().any(is_commit));

    world.click("Commit message", cx);
    world.type_text("Retry three times", cx);
    world.click("Commit", cx);
    let commit = Commit {
        message: "Retry three times".to_owned(),
        amend: false,
        sign_off: false,
        skip_hooks: false,
        push: false,
    };
    assert!(world.git.asked.contains(&Request::Commit(commit)));
}

#[gpui_kit::test]
fn a_server_that_the_policy_refuses_is_named_with_the_way_to_the_policy(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (said, app) = (folder.path().join("said"), folder.path().join("settings"));
    assert!(
        process::Command::new("mkfifo")
            .arg(&said)
            .status()
            .unwrap()
            .success()
    );
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", said.display());
    fs::write(&app, script).unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();

    let policy = PolicyId::generate();
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    world.list[0].place.policy = Some(GroupPolicy::Policy(policy));
    world.settings_program = app;
    open(&mut world, chat, WIDE, cx);
    world
        .git
        .answers
        .push_back(Ok(out_of_reach(OutOfReach::Refused)));
    world.click("Push", cx);
    assert!(world.sees("This chat cannot reach git.example.com", cx));
    assert!(
        !world.sees("Try again", cx),
        "Git's own error does not show"
    );

    world.click("Open its policy", cx);
    assert_eq!(
        fs::read_to_string(&said).unwrap(),
        format!("policies\n{policy}\n")
    );
}

#[gpui_kit::test]
fn a_server_without_a_login_is_named_in_the_same_way(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    open(&mut world, chat, WIDE, cx);
    world
        .git
        .answers
        .push_back(Ok(out_of_reach(OutOfReach::NoLogin)));

    world.click("Push", cx);
    assert!(world.sees("This chat has no Git login for git.example.com", cx));
    assert!(world.sees("Open its policy", cx));

    world.click("Push", cx);
    assert!(!world.sees("Open its policy", cx), "it is asked again");
}

#[gpui_kit::test]
fn a_push_goes_on_once_the_server_was_allowed(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    open(&mut world, chat, WIDE, cx);

    world.git.holds = true;
    world.click("Push", cx);
    assert!(!world.sees("Pushing", cx), "a quick push shows nothing");
    cx.executor().advance_clock(Duration::from_millis(501));
    assert!(world.sees("Pushing", cx));
    assert!(!world.sees("Open its policy", cx));

    world.finish_git(cx);
    assert!(!world.sees("Pushing", cx));
    assert!(!world.sees("Open its policy", cx));
    let is_push = |request: &&Request| matches!(request, Request::Push { .. });
    assert_eq!(world.git.asked.iter().filter(is_push).count(), 1);
}

#[gpui_kit::test]
fn the_state_is_read_again_when_only_the_push_of_a_commit_was_refused(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &["src/main.rs"]));
    open(&mut world, chat, WIDE, cx);
    world.click("Commit message", cx);
    world.type_text("Retry three times", cx);

    world.git.state = State::Repository(repository(&[], &["src/main.rs"]));
    world
        .git
        .answers
        .push_back(Ok(out_of_reach(OutOfReach::Refused)));
    world.click("Commit options", cx);
    world.click("Commit and push", cx);
    assert!(world.sees("This chat cannot reach git.example.com", cx));
    assert!(!world.sees("Staged", cx));
    assert_eq!(world.git.asked.last(), Some(&shown("src/main.rs")));
}

fn shown(path: &str) -> Request {
    Request::Diff {
        path: path.to_owned(),
        side: Side::Unstaged,
    }
}

#[gpui_kit::test]
fn a_part_of_a_file_is_unstaged_in_the_full_diff(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    open(&mut world, chat, WIDE, cx);

    world.click("View diff", cx);
    assert!(world.sees("Changes", cx));
    world.click("Unstage lines 13 to 14", cx);
    let request = Request::MoveHunk {
        path: "src/webhooks.rs".to_owned(),
        side: Side::Staged,
        hunk: diff("src/webhooks.rs").hunks.remove(0),
    };
    assert!(world.git.asked.contains(&request));

    world.click("Back to the chat", cx);
    assert!(world.sees("View diff", cx));
}

#[gpui_kit::test]
fn a_commit_of_the_history_opens_its_diff(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    world.git.commits = vec![CommitSummary {
        id: "a1".to_owned(),
        parents: Vec::new(),
        title: "Add a queue for hooks".to_owned(),
        author: "Sam".to_owned(),
        is_own: true,
        at: Timestamp(NOW - 2 * 60_000),
        refs: vec!["retry-webhooks".to_owned()],
    }];
    open(&mut world, chat, WIDE, cx);

    world.click("Graph", cx);
    world.click("Add a queue for hooks, You, 2 minutes ago", cx);
    let commit = "a1".to_owned();
    assert!(world.git.asked.contains(&Request::ShowCommit { commit }));
    assert!(world.sees("Added line 13: for delay in DELAYS {", cx));
}

#[gpui_kit::test]
fn a_branch_of_the_stack_can_be_switched_to(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &[]));
    let branch = |name: &str, is_current: bool| StackBranch {
        name: name.to_owned(),
        is_current,
        is_main: false,
        is_pushed: false,
        needs_sync: !is_current,
    };
    world.git.stack = vec![branch("retry-metrics", true), branch("split-sender", false)];
    open(&mut world, chat, WIDE, cx);

    world.click("Stack", cx);
    assert!(world.sees("split-sender, Not pushed, needs sync", cx));
    world.click("Switch to split-sender", cx);
    let branch = "split-sender".to_owned();
    assert!(world.git.asked.contains(&Request::Switch { branch }));
}

/// `retry-metrics` is on `retry-webhooks`, which has a pull request.
fn stacked() -> (World, ChatId) {
    let (mut world, chat) = world(repository(&[], &[]));
    let branch = |name: &str, is_pushed: bool, needs_sync: bool| StackBranch {
        name: name.to_owned(),
        is_current: name == "retry-webhooks",
        is_main: name == "main",
        is_pushed,
        needs_sync,
    };
    world.git.stack = vec![
        branch("retry-metrics", false, false),
        branch("retry-webhooks", true, false),
        branch("split-sender", true, true),
        branch("main", true, false),
    ];
    world.git.pull_requests = pull_requests(&[("retry-webhooks", 41), ("split-sender", 40)]);
    (world, chat)
}

fn pull_requests(known: &[(&str, u64)]) -> Result<Reply, String> {
    let known = known.iter().map(|(branch, number)| PullRequest {
        branch: (*branch).to_owned(),
        number: *number,
        state: PullRequestState::Open,
    });
    Ok(Reply::PullRequests(Some(known.collect())))
}

#[gpui_kit::test]
fn a_branch_of_the_stack_can_be_proposed(cx: &mut TestAppContext) {
    let (mut world, chat) = stacked();
    open(&mut world, chat, WIDE, cx);
    world.click("Stack", cx);
    assert!(world.sees("retry-metrics, Not pushed", cx));
    assert!(world.sees("retry-webhooks, Pull request 41, open", cx));
    assert!(world.sees("split-sender, Pull request 40, needs sync", cx));
    assert!(!world.sees("Open a pull request for retry-webhooks", cx));
    assert!(!world.sees("Open a pull request for main", cx));

    world.git.holds = true;
    world.click("Open a pull request for retry-metrics", cx);
    assert!(world.sees("retry-metrics, Opening a pull request", cx));
    let branch = "retry-metrics".to_owned();
    assert!(world.git.asked.contains(&Request::Propose { branch }));

    world.click("Changes", cx);
    world.click("Stack", cx);
    assert!(world.sees("retry-metrics, Opening a pull request", cx));

    let known = [("retry-metrics", 42), ("retry-webhooks", 41)];
    world.git.pull_requests = pull_requests(&known);
    world.git.stack[0].is_pushed = true;
    world.finish_git(cx);
    assert!(world.sees("retry-metrics, Pull request 42, open", cx));
}

#[gpui_kit::test]
fn a_pull_request_that_was_not_opened_can_be_tried_again(cx: &mut TestAppContext) {
    let (mut world, chat) = stacked();
    let refusal = Err("Propose split-sender first".to_owned());
    world.git.answers.push_back(refusal);
    open(&mut world, chat, WIDE, cx);
    world.click("Stack", cx);

    world.click("Open a pull request for retry-metrics", cx);
    assert!(world.sees("retry-metrics, Not pushed", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    world.click("Try again", cx);
    let branch = "retry-metrics".to_owned();
    let request = Request::Propose { branch };
    let asked = world.git.asked.iter().filter(|asked| **asked == request);
    assert_eq!(asked.count(), 2);
}

#[gpui_kit::test]
fn a_stack_without_pull_requests_says_why_and_stays(cx: &mut TestAppContext) {
    let (mut world, chat) = stacked();
    let missing = "Install gh on the machine of this chat to see and open pull requests";
    world.git.pull_requests = Err(missing.to_owned());
    open(&mut world, chat, WIDE, cx);

    world.click("Stack", cx);
    assert!(world.sees(missing, cx));
    assert!(world.sees("split-sender, Needs sync", cx));
    assert!(!world.sees("Open a pull request for retry-metrics", cx));
}

#[gpui_kit::test]
fn a_server_of_pull_requests_out_of_reach_is_named(cx: &mut TestAppContext) {
    let (mut world, chat) = stacked();
    world.git.pull_requests = Ok(Reply::OutOfReach {
        server: SERVER.to_owned(),
        why: OutOfReach::Refused,
    });
    open(&mut world, chat, WIDE, cx);

    world.click("Stack", cx);
    assert!(world.sees("Open its policy", cx));
    assert!(world.sees("split-sender, Needs sync", cx));

    world.git.pull_requests = pull_requests(&[("split-sender", 40)]);
    world.click("Changes", cx);
    world.click("Stack", cx);
    assert!(!world.sees("Open its policy", cx));
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_no_button_of_the_stack(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let (mut world, chat) = stacked();
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    world.click("Show side panel", cx);
    world.click("Stack", cx);
    let row = [
        "Open a pull request for retry-metrics",
        "Switch to retry-metrics",
        "Sync stack",
    ];
    assert_eq!(world.cut_off(&row, NARROW, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_new_name_in_the_branch_menu_makes_a_branch(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &[]));
    open(&mut world, chat, WIDE, cx);

    world.click("Switch branch, now on retry-webhooks", cx);
    world.type_text("retry-metrics", cx);
    world.press("enter", cx);
    let name = "retry-metrics".to_owned();
    assert!(world.git.asked.contains(&Request::CreateBranch { name }));
    assert!(!world.sees("Create retry-metrics", cx), "the menu closed");
}

#[gpui_kit::test]
fn a_file_of_a_folder_shows_its_text(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &["src/main.rs"]));
    let entry = |name: &str, is_folder: bool| Entry {
        name: name.to_owned(),
        is_folder,
        changed_at: None,
    };
    world.tree.insert(
        String::new(),
        vec![entry("src", true), entry("a.txt", false)],
    );
    world
        .tree
        .insert("src".to_owned(), vec![entry("main.rs", false)]);
    world
        .texts
        .insert("src/main.rs".to_owned(), "fn main() {}\n".to_owned());
    open(&mut world, chat, WIDE, cx);

    world.click("Files", cx);
    assert!(!world.sees("src/main.rs", cx));
    world.click("src", cx);
    world.click("src/main.rs", cx);
    assert!(world.sees("Line 1: fn main() {}", cx));
    assert!(world.sees("Download main.rs", cx));
}

#[gpui_kit::test]
fn files_are_read_without_waiting_once_a_lost_server_runs_again(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &["src/main.rs"]));
    let entry = |name: &str| Entry {
        name: name.to_owned(),
        is_folder: false,
        changed_at: None,
    };
    world.tree.insert(String::new(), vec![entry("before.txt")]);
    open(&mut world, chat, WIDE, cx);
    world.click("Files", cx);
    assert!(world.sees("before.txt", cx));

    world.closed_for = Some("Workspaces does not run on this machine");
    world.close_servers(cx);
    cx.executor().advance_clock(Duration::from_secs(5));
    world.settle(cx);
    assert!(world.sees("Try again", cx));

    world.closed_for = None;
    world.tree.insert(String::new(), vec![entry("after.txt")]);
    world.click("Try again", cx);
    assert!(world.sees("after.txt", cx));
    assert!(!world.sees("Try again", cx));
}

#[gpui_kit::test]
fn the_panel_is_in_front_of_the_chat_in_a_narrow_window(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &["src/main.rs"]));
    open(&mut world, chat, px(1000.), cx);
    assert!(!world.sees("Not staged", cx));

    world.click("Show side panel", cx);
    assert!(world.sees("Not staged", cx));
    assert!(!world.sees("More for this workspace", cx));
    world.click("Close side panel", cx);
    assert!(world.sees("More for this workspace", cx));
}

fn walkthrough() -> Walkthrough {
    let step = |title: &str, path: &str| WalkthroughStep {
        title: title.to_owned(),
        text: "The loop waits longer each time.".to_owned(),
        is_key: false,
        changes: vec![WalkthroughChange {
            path: path.to_owned(),
            hunks: Vec::new(),
        }],
    };
    Walkthrough {
        scope: WalkthroughScope::Uncommitted,
        sections: vec![WalkthroughSection {
            title: "Retrying".to_owned(),
            steps: vec![
                step("Where the delays live", "src/settings.rs"),
                step("Try again on a timeout", "src/webhooks.rs"),
            ],
        }],
        at: Timestamp(NOW - 60_000),
    }
}

#[gpui_kit::test]
fn a_walkthrough_goes_step_by_step(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/settings.rs", "src/webhooks.rs"], &[]));
    let record = Item::Walkthrough(walkthrough());
    world.records = vec![(None, Key::Walkthrough(chat), record)];
    open(&mut world, chat, WIDE, cx);

    world.click("View diff", cx);
    world.click("Walk me through it", cx);
    assert!(world.sees("src/settings.rs", cx));
    assert_eq!(prompts(&world), 0, "the agent wrote it already");

    world.click("Next step", cx);
    assert!(world.sees("1. Where the delays live, read", cx));
    assert!(world.sees("src/webhooks.rs", cx));
    world.click("Done", cx);
    assert!(world.sees("More for this workspace", cx));
}

#[gpui_kit::test]
fn the_agent_is_asked_for_a_walkthrough_that_there_is_not(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&["src/webhooks.rs"], &[]));
    open(&mut world, chat, WIDE, cx);

    world.click("View diff", cx);
    world.click("Walk me through it", cx);
    assert!(world.sees("The agent is writing the walkthrough", cx));
    assert_eq!(prompts(&world), 1);
}

fn prompts(world: &World) -> usize {
    let is_prompt = |command: &&Command| matches!(command, Command::SendPrompt { .. });
    world.commands.iter().filter(is_prompt).count()
}

const TERMINAL: TerminalId = TerminalId(1);

fn output(world: &World, text: &str) {
    let bytes = BASE64.encode(text);
    let terminal = TERMINAL;
    world.say(ChannelId(1), &ToWindow::Output { terminal, bytes });
}

fn typed(world: &World) -> String {
    let typed = world.asked.iter().filter_map(|(_, request)| match request {
        message::Request::Type { bytes, .. } => Some(BASE64.decode(bytes).unwrap()),
        _ => None,
    });
    String::from_utf8(typed.flatten().collect()).unwrap()
}

#[gpui_kit::test]
fn a_terminal_shows_what_its_programs_write_and_sends_what_is_typed(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &[]));
    open(&mut world, chat, WIDE, cx);
    assert_eq!(world.terminals, 0, "nobody looked at it");

    world.click("Terminal", cx);
    output(&world, "\x1b[32mharbour\x1b[0m $ ");
    assert!(world.sees("harbour $", cx));
    let shown = message::Request::Shown {
        terminal: TERMINAL,
        bytes: 19,
    };
    assert!(world.asked.contains(&(None, shown)));

    world.press("l", cx);
    world.press("s", cx);
    world.press("tab", cx);
    world.press("ctrl-n", cx);
    world.press("enter", cx);
    assert_eq!(typed(&world), "ls\t\x0e\r");
}

#[gpui_kit::test]
fn a_program_cannot_change_the_clipboard(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &[]));
    open(&mut world, chat, WIDE, cx);
    world.click("Terminal", cx);

    cx.write_to_clipboard(ClipboardItem::new_string("kept".to_owned()));
    output(&world, "\x1b]52;c;c3Rlbg==\x07");
    world.settle(cx);
    let text = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(text.as_deref(), Some("kept"));
}

#[gpui_kit::test]
fn a_terminal_goes_when_its_shell_ends(cx: &mut TestAppContext) {
    let (mut world, chat) = world(repository(&[], &[]));
    open(&mut world, chat, WIDE, cx);
    world.click("Terminal", cx);
    world.click("New terminal", cx);
    assert!(world.sees("Terminal 1", cx) && world.sees("Terminal 2", cx));

    let terminal = TERMINAL;
    world.say(ChannelId(1), &ToWindow::TerminalEnded { terminal });
    assert!(!world.sees("Terminal 1", cx));
    world.click("Close Terminal 2", cx);
    let terminal = TerminalId(2);
    let close = message::Request::CloseTerminal { terminal };
    assert!(world.asked.contains(&(None, close)));
}

#[gpui_kit::test]
fn every_part_of_a_workspace_fits_beside_the_buttons_of_the_window(cx: &mut TestAppContext) {
    let working = workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(WIDE, cx);
    world.open_workspace(chat, cx);
    let parts = [
        "Git",
        "Files",
        "Terminal",
        "Artefacts",
        "Desktop",
        "Close side panel",
    ];
    assert_eq!(world.cut_off(&parts, WIDE, cx), [""; 0]);

    for size in [TextSize::Default, TextSize::ExtraLarge] {
        cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.text_size = size));
        let end = world.draw_window_buttons(cx);
        assert_eq!(world.cut_off(&parts, end, cx), [""; 0], "{size:?}");
    }
}

#[gpui_kit::test]
fn the_parts_become_a_list_where_the_buttons_of_the_window_take_their_room(
    cx: &mut TestAppContext,
) {
    const NARROW: Pixels = px(500.);
    let working = workspace("Retry failed webhooks", "/code/harbour", Status::Idle, 5);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    world.click("Show side panel", cx);
    let parts = ["Git", "Desktop", "Close side panel"];
    assert_eq!(world.cut_off(&parts, NARROW, cx), [""; 0]);

    let end = world.draw_window_buttons(cx);
    let list = ["Part: Git", "Close side panel"];
    assert_eq!(world.cut_off(&list, end, cx), [""; 0]);
}

#[gpui_kit::test]
fn a_narrow_window_cuts_off_no_control_of_a_workspace(cx: &mut TestAppContext) {
    const NARROW: Pixels = px(360.);
    let title = "Retry failed webhooks with a growing delay and tell the owner";
    let working = workspace(title, "/code/harbour", Status::Idle, 5);
    let chat = working.chat;
    let mut world = World::new(vec![working]);
    world.git.state = State::Repository(repository(&["src/webhooks.rs"], &[]));
    world.git.diffs = vec![diff("src/webhooks.rs")];
    world.open(NARROW, cx);
    world.click("Show sidebar", cx);
    world.open_workspace(chat, cx);
    let header = ["More for this workspace", "Show side panel"];
    assert_eq!(world.cut_off(&header, NARROW, cx), [""; 0]);

    world.click("Show side panel", cx);
    let panel = ["Part: Git", "Changes", "Stack", "Close side panel", "Push"];
    assert_eq!(world.cut_off(&panel, NARROW, cx), [""; 0]);

    world.click("View diff", cx);
    let page = ["Back to the chat", "Walk me through it"];
    assert_eq!(world.cut_off(&page, NARROW, cx), [""; 0]);
}

#![allow(clippy::unwrap_used)]

mod screen;

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{
    Role, TestAppContext, VisualTestContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Changes, set},
    window::{Page, Start},
};
use runtime_client::Answer;
use runtime_protocol::{
    command::{Command, ErrorReason, Reply, SecretChange},
    git::{
        self, Action, CheckedToken, Forge, GitRef, GitRules, GitTool, GitToolNames, GitTools,
        PushRule, RecordedAction, ToolState, ToolStatus,
    },
    id::{ChatId, GitToolId, GroupId, Timestamp},
    mcp::{Outcome, Secret},
    settings::{Group, Machine, Role as MachineRole, Rule, SettingId},
};
use screen::{Screen, atlas, new_network, no_group, read, refused, refused_for};
use tokio::sync::oneshot;

const GITLAB: &str = "https://gitlab.com";
const GITHUB: &str = "https://github.com";
const OWN_SERVER: &str = "https://git.example.com";
const TOKEN: &str = "placeholder-token";
const REFUSED: &str = "GitLab refuses this token. Check it, or create another";
/// 31 March 2099, 12:00 UTC.
const IN_2099: Timestamp = Timestamp(4_078_641_600_000);
const ASK_FOR_ALL: GitRules = GitRules {
    fetch: Rule::Ask,
    push: PushRule::Ask,
    delete: Rule::Ask,
};
const ALLOW_ALL: GitRules = GitRules {
    fetch: Rule::Allow,
    push: PushRule::Allow,
    delete: Rule::Allow,
};

fn tools_id() -> SettingId {
    SettingId::Named(git::GIT_TOOLS.to_owned())
}

fn names_id() -> SettingId {
    SettingId::Named(git::GIT_TOOL_NAMES.to_owned())
}

fn saved_names(names: &[(GitToolId, &str)]) -> Changes {
    let names = names.iter().map(|(id, name)| (*id, (*name).to_owned()));
    vec![set(names_id(), &GitToolNames(names.collect()))]
}

fn tool(forge: Forge, address: &str) -> (GitToolId, GitTool) {
    let tool = GitTool {
        forge,
        address: address.to_owned(),
        ssh_addresses: BTreeSet::new(),
        rules: BTreeMap::new(),
        no_group_rules: GitRules::DENY,
    };
    (GitToolId::generate(), tool)
}

fn saved_tools(tools: &[(GitToolId, GitTool)]) -> Changes {
    let tools = GitTools(tools.iter().cloned().collect());
    vec![set(tools_id(), &tools)]
}

fn status(tool: GitToolId, state: ToolState) -> ToolStatus {
    ToolStatus {
        tool,
        state,
        account: None,
        expires_at: None,
        last_used_at: None,
        missing_permission: None,
    }
}

fn group(name: &str) -> (GroupId, Changes) {
    let id = GroupId::generate();
    let group = Group {
        name: name.to_owned(),
        ..no_group()
    };
    (id, vec![set(SettingId::Group(Some(id)), &group)])
}

/// GitLab in this state, and the group Work.
fn with_gitlab(
    page: Page,
    state: ToolState,
    cx: &mut TestAppContext,
) -> (Screen, GitToolId, GroupId) {
    let (gitlab, details) = tool(Forge::GitLab, GITLAB);
    let (work, of_work) = group("Work");
    let settings = [new_network(), of_work, saved_tools(&[(gitlab, details)])].concat();
    let told = status(gitlab, state);
    let screen = Screen::open_with(page, settings, |it| it.git_tools = vec![told], cx);
    (screen, gitlab, work)
}

/// The only tool that the app saves.
#[track_caller]
fn saved_tool(screen: &mut Screen, cx: &mut TestAppContext) -> (GitToolId, GitTool) {
    let GitTools(tools) = read(&screen.saved(cx), &tools_id());
    let mut tools = tools.into_iter();
    let tool = tools.next().unwrap();
    assert!(tools.next().is_none());
    tool
}

fn enter_token(screen: &Screen, cx: &mut TestAppContext) {
    screen.click("Access token", cx);
    screen.write(TOKEN, cx);
}

/// What the app wants checked, which has the token that was typed.
#[track_caller]
fn asked_to_check(
    screen: &mut Screen,
    cx: &mut TestAppContext,
) -> (Forge, String, oneshot::Sender<Answer>) {
    let (command, answer) = screen.asked_one(cx);
    let Command::Git(git::Request::CheckToken {
        forge,
        address,
        token,
    }) = command
    else {
        panic!("not a check");
    };
    assert!(token == Secret::new(TOKEN.to_owned()));
    (forge, address, answer)
}

fn checked() -> Answer {
    Ok(Reply::Git(git::Reply::Checked(CheckedToken {
        account: Some("sam".to_owned()),
        expires_at: Some(IN_2099),
        ssh_addresses: BTreeSet::from(["git@git.example.com:".to_owned()]),
        missing_permission: None,
    })))
}

/// Runtime keeps the token that was typed.
#[track_caller]
fn keep_token(screen: &mut Screen, cx: &mut TestAppContext) -> GitToolId {
    let (command, answer) = screen.asked_one(cx);
    let Command::SetSecret(SecretChange::GitTool { tool, token }) = command else {
        panic!("not a token");
    };
    assert!(token == Some(Secret::new(TOKEN.to_owned())));
    answer.send(Ok(Reply::Done)).unwrap();
    tool
}

fn has_dialog(screen: &Screen, cx: &mut TestAppContext) -> bool {
    screen.act(cx, |window, cx| window.has_active_dialog(cx))
}

fn action(id: u64, tool: GitToolId, action: Action, refs: Vec<GitRef>) -> RecordedAction {
    RecordedAction {
        id,
        at: Timestamp(0),
        chat: ChatId::generate(),
        group: None,
        worker: atlas(),
        tool,
        tool_name: "GitLab".to_owned(),
        action,
        repository: "sam/harvest".to_owned(),
        refs,
        asked: false,
        outcome: Outcome::Succeeded,
        node: atlas(),
    }
}

#[gpui_kit::test]
fn a_tool_shows_what_its_server_tells_and_leaves_out_the_rest(cx: &mut TestAppContext) {
    let (mut screen, gitlab, _) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    assert!(screen.sees("Signed in", cx));
    assert!(screen.sees("Address: gitlab.com", cx));
    for unknown in ["Account", "Token expires", "Last used"] {
        assert!(!screen.sees(unknown, cx), "{unknown}");
    }

    screen.runtime.git_tools = vec![ToolStatus {
        account: Some("sam".to_owned()),
        expires_at: Some(IN_2099),
        last_used_at: Some(Timestamp(0)),
        missing_permission: Some("read_api".to_owned()),
        ..status(gitlab, ToolState::SignedIn)
    }];
    screen.read_again(cx);
    let told = [
        "Account: sam",
        "Token expires: 31 March 2099 UTC",
        "Last used: Thu 1 Jan 00:00:00 UTC",
        "Repositories can't be listed. The token needs the permission read_api.",
    ];
    for label in told {
        assert!(screen.sees(label, cx), "{label}");
    }
}

#[gpui_kit::test]
fn a_tool_that_chats_cannot_use_says_why(cx: &mut TestAppContext) {
    let (mut screen, gitlab, _) = with_gitlab(Page::Tools, ToolState::Checking, cx);
    assert!(screen.sees("Checking", cx));
    let unreachable = ToolState::Unreachable("The server does not answer".to_owned());
    let states = [
        (
            ToolState::NoToken,
            "Not signed in",
            "Chats can't use GitLab until you sign in.",
            true,
        ),
        (
            ToolState::LoginExpired,
            "Login expired",
            "Chats can't use GitLab until you sign in again.",
            true,
        ),
        (
            unreachable,
            "Can't be reached",
            "Chats can't use GitLab: The server does not answer",
            false,
        ),
    ];
    for (state, shown, why, can_sign_in) in states {
        screen.runtime.git_tools = vec![status(gitlab, state)];
        screen.read_again(cx);
        assert!(screen.sees(shown, cx), "{shown}");
        assert!(screen.sees(why, cx), "{why}");
        assert_eq!(screen.sees("Sign in", cx), can_sign_in, "{shown}");
    }
}

#[gpui_kit::test]
fn tools_of_one_kind_are_told_apart_by_their_addresses(cx: &mut TestAppContext) {
    let tools = [
        tool(Forge::GitLab, GITLAB),
        tool(Forge::GitLab, OWN_SERVER),
        tool(Forge::GitHub, GITHUB),
    ];
    let settings = [new_network(), saved_tools(&tools)].concat();
    let screen = Screen::open(Page::Tools, settings, cx);
    for name in ["GitLab (gitlab.com)", "GitLab (git.example.com)", "GitHub"] {
        assert!(screen.sees(name, cx), "{name}");
    }
}

#[gpui_kit::test]
fn a_group_gets_one_rule_for_everything(cx: &mut TestAppContext) {
    let (mut screen, _, work) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.choose("GitLab for Work: Deny", "Ask", cx);
    let (_, tool) = saved_tool(&mut screen, cx);
    assert_eq!(tool.rules, BTreeMap::from([(work, ASK_FOR_ALL)]));
    assert_eq!(tool.no_group_rules, GitRules::DENY);

    screen.choose("GitLab for No Group: Deny", "Always allow", cx);
    let (_, tool) = saved_tool(&mut screen, cx);
    assert_eq!(tool.no_group_rules, ALLOW_ALL);

    screen.choose("GitLab for Work: Ask", "Deny", cx);
    let (_, tool) = saved_tool(&mut screen, cx);
    assert!(tool.rules.is_empty());
}

#[gpui_kit::test]
fn a_group_gets_a_rule_for_each_action(cx: &mut TestAppContext) {
    let (mut screen, _, work) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.click("Choose what Work may do with GitLab", cx);
    screen.choose("Everything: Deny", "Always allow", cx);
    screen.choose("Push: Always allow", "Ask once for each branch", cx);
    screen.choose("Delete a branch or tag: Always allow", "Ask", cx);
    assert!(screen.sees("Clone and fetch: Always allow", cx));
    assert!(screen.sees("Everything: Chosen for each action", cx));
    screen.click("Save", cx);

    let (_, tool) = saved_tool(&mut screen, cx);
    let rules = GitRules {
        fetch: Rule::Allow,
        push: PushRule::AskOnceForBranch,
        delete: Rule::Ask,
    };
    assert_eq!(tool.rules, BTreeMap::from([(work, rules)]));
    assert!(!has_dialog(&screen, cx));
    assert!(screen.sees("GitLab for Work: Chosen for each action", cx));
}

#[gpui_kit::test]
fn a_tool_is_saved_after_its_token_and_denied_to_every_group(cx: &mut TestAppContext) {
    let (_, of_work) = group("Work");
    let settings = [new_network(), of_work].concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);
    assert!(screen.sees("Activity", cx));
    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);

    let (forge, address, answer) = asked_to_check(&mut screen, cx);
    assert_eq!((forge, address.as_str()), (Forge::GitLab, GITLAB));
    answer.send(checked()).unwrap();
    let kept = keep_token(&mut screen, cx);
    let (id, tool) = saved_tool(&mut screen, cx);
    assert_eq!(id, kept);
    let expected = GitTool {
        forge: Forge::GitLab,
        address: GITLAB.to_owned(),
        ssh_addresses: BTreeSet::from(["git@git.example.com:".to_owned()]),
        rules: BTreeMap::new(),
        no_group_rules: GitRules::DENY,
    };
    assert_eq!(tool, expected);
    assert!(!has_dialog(&screen, cx));
    assert!(screen.sees("More for GitLab", cx));
}

#[gpui_kit::test]
fn a_new_tool_gets_the_rules_that_were_chosen(cx: &mut TestAppContext) {
    let (work, of_work) = group("Work");
    let settings = [new_network(), of_work].concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);
    screen.click("Add a tool", cx);
    screen.choose("Tool: GitLab", "GitHub", cx);
    enter_token(&screen, cx);
    screen.choose("Work: Deny", "Ask", cx);
    screen.click("Add", cx);

    let (forge, address, answer) = asked_to_check(&mut screen, cx);
    assert_eq!((forge, address.as_str()), (Forge::GitHub, GITHUB));
    answer.send(checked()).unwrap();
    keep_token(&mut screen, cx);
    let (_, tool) = saved_tool(&mut screen, cx);
    assert_eq!(tool.rules, BTreeMap::from([(work, ASK_FOR_ALL)]));
    assert_eq!(tool.no_group_rules, GitRules::DENY);
}

#[gpui_kit::test]
fn a_token_that_the_server_refuses_is_not_kept(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    screen.click("Add", cx);
    assert!(screen.sees("Enter an access token", cx));

    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    let refusal = refused_for(ErrorReason::SignInNeeded, "401");
    answer.send(refusal).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees(REFUSED, cx));

    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    answer.send(refused("The server does not answer")).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("The server does not answer", cx));
    assert!(!screen.sees(REFUSED, cx));
}

#[gpui_kit::test]
fn nothing_is_kept_after_the_dialog_is_closed(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    screen.click("Cancel", cx);
    drop(answer.send(checked()));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn only_the_address_of_a_server_is_taken(cx: &mut TestAppContext) {
    let (mut screen, ..) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    let only_server = "Enter only the address of the server, such as https://git.example.com";
    let wrong = [
        (
            "http://git.example.com",
            "Enter an address that starts with https://",
        ),
        ("https://git.example.com/sam/harvest", only_server),
        ("https://sam@git.example.com", only_server),
    ];
    for (address, error) in wrong {
        screen.click("Address", cx);
        screen.press("ctrl-a", cx);
        screen.write(address, cx);
        screen.click("Add", cx);
        assert!(screen.asked(cx).is_empty());
        assert!(screen.sees(error, cx), "{address}");
    }

    screen.click("Address", cx);
    screen.press("ctrl-a", cx);
    screen.write("https://git.example.com/", cx);
    screen.click("Add", cx);
    let (_, address, _answer) = asked_to_check(&mut screen, cx);
    assert_eq!(address, OWN_SERVER);
}

fn replace(screen: &Screen, field: &str, text: &str, cx: &mut TestAppContext) {
    screen.click(field, cx);
    screen.press("ctrl-a", cx);
    match text {
        "" => screen.press("backspace", cx),
        _ => screen.write(text, cx),
    }
}

#[gpui_kit::test]
fn a_new_tool_is_saved_together_with_its_name(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    replace(&screen, "Name", "  Willow GitLab ", cx);
    screen.choose("Tool: GitLab", "GitHub", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    answer.send(checked()).unwrap();
    let id = keep_token(&mut screen, cx);

    let saved = screen.saved(cx);
    let GitTools(tools) = read(&saved, &tools_id());
    assert_eq!(tools[&id].forge, Forge::GitHub);
    let GitToolNames(names) = read(&saved, &names_id());
    assert_eq!(names, BTreeMap::from([(id, "Willow GitLab".to_owned())]));
    assert!(screen.sees("More for Willow GitLab", cx));
}

#[gpui_kit::test]
fn the_name_follows_the_kind_of_tool_until_one_is_typed(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    screen.choose("Tool: GitLab", "GitHub", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    answer.send(checked()).unwrap();
    let id = keep_token(&mut screen, cx);
    let GitToolNames(names) = read(&screen.saved(cx), &names_id());
    assert_eq!(names, BTreeMap::from([(id, "GitHub".to_owned())]));
}

#[gpui_kit::test]
fn a_second_token_for_one_server_gets_a_number_and_rules_of_its_own(cx: &mut TestAppContext) {
    let (mut screen, first, work) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    screen.choose("Work: Deny", "Ask", cx);
    screen.click("Add", cx);
    let (_, address, answer) = asked_to_check(&mut screen, cx);
    assert_eq!(address, GITLAB);
    answer.send(checked()).unwrap();
    let second = keep_token(&mut screen, cx);

    let saved = screen.saved(cx);
    let GitTools(tools) = read(&saved, &tools_id());
    assert_eq!(tools[&first].rules, BTreeMap::new());
    assert_eq!(tools[&second].rules, BTreeMap::from([(work, ASK_FOR_ALL)]));
    let GitToolNames(names) = read(&saved, &names_id());
    assert_eq!(names, BTreeMap::from([(second, "GitLab 2".to_owned())]));
    for label in ["GitLab for Work: Deny", "GitLab 2 for Work: Ask"] {
        let tool = label.split(" for").next().unwrap();
        screen.click_link(tool, cx);
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    answer.send(checked()).unwrap();
    let third = keep_token(&mut screen, cx);
    let GitToolNames(names) = read(&screen.saved(cx), &names_id());
    assert_eq!(names[&third], "GitLab 3");
}

#[gpui_kit::test]
fn the_chosen_kind_of_tool_gets_the_next_free_number(cx: &mut TestAppContext) {
    let (hub, details) = tool(Forge::GitHub, GITHUB);
    let names = saved_names(&[(hub, "github")]);
    let settings = [new_network(), saved_tools(&[(hub, details)]), names].concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);
    screen.click("Add a tool", cx);
    screen.choose("Tool: GitLab", "GitHub", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (.., answer) = asked_to_check(&mut screen, cx);
    answer.send(checked()).unwrap();
    let second = keep_token(&mut screen, cx);
    let GitToolNames(names) = read(&screen.saved(cx), &names_id());
    assert_eq!(names[&second], "GitHub 2");
}

/// Two tools at one address, which the group Work may use with different rules.
fn two_at_gitlab(page: Page, cx: &mut TestAppContext) -> (Screen, [(GitToolId, GitTool); 2]) {
    let (work, of_work) = group("Work");
    let both = [ASK_FOR_ALL, ALLOW_ALL].map(|rules| {
        let (id, mut tool) = tool(Forge::GitLab, GITLAB);
        tool.rules.insert(work, rules);
        (id, tool)
    });
    let names = saved_names(&[(both[0].0, "Harbour"), (both[1].0, "Willow")]);
    let settings = [new_network(), of_work, saved_tools(&both), names].concat();
    (Screen::open(page, settings, cx), both)
}

#[gpui_kit::test]
fn a_group_has_rules_for_each_tool_at_one_address(cx: &mut TestAppContext) {
    let (mut screen, both) = two_at_gitlab(Page::Groups, cx);
    screen.click_link("Work", cx);
    assert!(screen.sees("Willow: Always allow", cx));
    screen.choose("Harbour: Ask", "Deny", cx);
    let GitTools(tools) = read(&screen.saved(cx), &tools_id());
    assert!(tools[&both[0].0].rules.is_empty());
    assert_eq!(tools[&both[1].0], both[1].1);
}

#[gpui_kit::test]
fn one_of_two_tools_at_one_address_is_replaced_and_removed_alone(cx: &mut TestAppContext) {
    let (mut screen, both) = two_at_gitlab(Page::Tools, cx);
    screen.choose("More for Harbour", "Replace token", cx);
    replace_token(&mut screen, both[0].0, cx);
    let GitTools(tools) = read(&screen.saved(cx), &tools_id());
    assert_eq!(tools[&both[1].0], both[1].1);

    screen.choose("More for Harbour", "Remove", cx);
    screen.click("Remove", cx);
    let saved = screen.saved(cx);
    let GitTools(tools) = read(&saved, &tools_id());
    assert_eq!(tools, BTreeMap::from([both[1].clone()]));
    let GitToolNames(names) = read(&saved, &names_id());
    assert_eq!(names, BTreeMap::from([(both[1].0, "Willow".to_owned())]));
}

#[gpui_kit::test]
fn a_tool_needs_a_name_that_no_other_has(cx: &mut TestAppContext) {
    let (willow, details) = tool(Forge::GitLab, OWN_SERVER);
    let settings = [
        new_network(),
        saved_tools(&[(willow, details)]),
        saved_names(&[(willow, "Willow GitLab")]),
    ]
    .concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);
    screen.click("Add a tool", cx);
    enter_token(&screen, cx);
    let too_long = "a".repeat(101);
    let wrong = [
        ("", "Enter a name"),
        (
            "willow gitlab",
            "There is already a tool called Willow GitLab. Enter another name",
        ),
        (too_long.as_str(), "Enter a name of at most 100 characters"),
    ];
    for (name, error) in wrong {
        replace(&screen, "Name", name, cx);
        screen.click("Add", cx);
        assert!(screen.asked(cx).is_empty());
        assert!(screen.sees(error, cx), "{name}");
    }
}

#[gpui_kit::test]
fn a_tool_without_a_name_gets_one_and_keeps_it_until_it_is_removed(cx: &mut TestAppContext) {
    let (mut screen, gitlab, _) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.choose("More for GitLab", "Rename", cx);
    screen.press("ctrl-a", cx);
    replace(&screen, "Name", "Willow GitLab", cx);
    screen.click("Save", cx);
    let saved = screen.saved(cx);
    assert_eq!(saved.len(), 1, "only the names");
    let GitToolNames(names) = read(&saved, &names_id());
    assert_eq!(
        names,
        BTreeMap::from([(gitlab, "Willow GitLab".to_owned())])
    );
    for label in ["More for Willow GitLab", "Willow GitLab for Work: Deny"] {
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.choose("More for Willow GitLab", "Remove", cx);
    assert!(screen.sees("Remove Willow GitLab?", cx));
    screen.click("Remove", cx);
    let saved = screen.saved(cx);
    let GitTools(tools) = read(&saved, &tools_id());
    assert!(tools.is_empty());
    let GitToolNames(names) = read(&saved, &names_id());
    assert!(names.is_empty());
}

#[gpui_kit::test]
fn tools_with_the_same_name_are_told_apart_by_their_addresses(cx: &mut TestAppContext) {
    let own = tool(Forge::GitLab, OWN_SERVER);
    let public = tool(Forge::GitLab, GITLAB);
    let hub = tool(Forge::GitHub, GITHUB);
    let names = saved_names(&[
        (own.0, "Harbour"),
        (hub.0, "Harbour"),
        (GitToolId::generate(), "GitLab"),
    ]);
    let settings = [new_network(), saved_tools(&[own, public, hub]), names].concat();
    let screen = Screen::open(Page::Tools, settings, cx);
    for name in [
        "Harbour (git.example.com)",
        "Harbour (github.com)",
        "GitLab",
    ] {
        assert!(screen.sees(name, cx), "{name}");
    }
}

#[gpui_kit::test]
fn a_setting_from_a_newer_version_does_not_stop_a_change_to_tools(cx: &mut TestAppContext) {
    let (gitlab, details) = tool(Forge::GitLab, GITLAB);
    let newer = SettingId::Named("from_a_newer_version".to_owned());
    let settings = [
        new_network(),
        saved_tools(&[(gitlab, details)]),
        vec![set(newer, &BTreeMap::from([("willow", "Willow GitLab")]))],
    ]
    .concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);
    screen.choose("More for GitLab", "Remove", cx);
    screen.click("Remove", cx);
    let saved = screen.saved(cx);
    assert_eq!(saved.len(), 1);
    let GitTools(tools) = read(&saved, &tools_id());
    assert!(tools.is_empty());
}

#[gpui_kit::test]
fn a_typed_address_stays_when_another_kind_is_chosen(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    screen.click("Address", cx);
    screen.press("ctrl-a", cx);
    screen.write(OWN_SERVER, cx);
    screen.choose("Tool: GitLab", "GitHub", cx);
    enter_token(&screen, cx);
    screen.click("Add", cx);
    let (forge, address, _answer) = asked_to_check(&mut screen, cx);
    assert_eq!((forge, address.as_str()), (Forge::GitHub, OWN_SERVER));
}

#[gpui_kit::test]
fn the_page_for_a_new_token_is_filled_in(cx: &mut TestAppContext) {
    let screen = Screen::open(Page::Tools, new_network(), cx);
    screen.click("Add a tool", cx);
    screen.click("Create one on GitLab", cx);
    let page = "https://gitlab.com/-/user_settings/personal_access_tokens?name=Mycelium%20Runtime&description=Git%20for%20the%20chats%20of%20Mycelium%20Runtime&scopes=write_repository,read_api";
    assert_eq!(cx.opened_url().as_deref(), Some(page));

    screen.choose("Tool: GitLab", "GitHub", cx);
    screen.click("Create one on GitHub", cx);
    let page = "https://github.com/settings/tokens/new?description=Mycelium%20Runtime&scopes=repo,workflow";
    assert_eq!(cx.opened_url().as_deref(), Some(page));
}

/// Enters a token in the open dialog, and has the server take it.
fn replace_token(screen: &mut Screen, gitlab: GitToolId, cx: &mut TestAppContext) {
    assert!(!screen.sees("Address", cx));
    enter_token(screen, cx);
    screen.click("Save", cx);
    let (forge, address, answer) = asked_to_check(screen, cx);
    assert_eq!((forge, address.as_str()), (Forge::GitLab, GITLAB));
    answer.send(checked()).unwrap();
    assert_eq!(keep_token(screen, cx), gitlab);
}

#[gpui_kit::test]
fn an_expired_login_is_renewed_with_another_token(cx: &mut TestAppContext) {
    let (mut screen, gitlab, _) = with_gitlab(Page::Tools, ToolState::LoginExpired, cx);
    screen.click("Sign in", cx);
    replace_token(&mut screen, gitlab, cx);
    let (id, tool) = saved_tool(&mut screen, cx);
    assert_eq!(id, gitlab);
    assert_eq!(tool.ssh_addresses.len(), 1);
    assert!(!has_dialog(&screen, cx));

    screen.choose("More for GitLab", "Replace token", cx);
    replace_token(&mut screen, gitlab, cx);
    assert!(screen.asked(cx).is_empty(), "its settings stay as they are");
}

#[gpui_kit::test]
fn a_removed_tool_is_gone_after_a_question(cx: &mut TestAppContext) {
    let (mut screen, ..) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    screen.choose("More for GitLab", "Remove", cx);
    assert!(screen.asked(cx).is_empty());
    screen.click("Remove", cx);
    let GitTools(tools) = read(&screen.saved(cx), &tools_id());
    assert!(tools.is_empty());
    assert!(!screen.sees("More for GitLab", cx));
}

#[gpui_kit::test]
fn activity_is_listed_and_narrowed_down(cx: &mut TestAppContext) {
    let (mut screen, gitlab, work) = with_gitlab(Page::Tools, ToolState::SignedIn, cx);
    let branch = GitRef::Branch("main".to_owned());
    let mut push = action(1, gitlab, Action::Push, vec![branch]);
    push.group = Some(work);
    push.outcome = Outcome::Rejected;
    let tag = GitRef::Tag("v1.2".to_owned());
    screen.runtime.actions = vec![
        action(3, gitlab, Action::Clone, Vec::new()),
        action(2, gitlab, Action::Delete, vec![tag]),
        push,
    ];
    screen.click_link("Activity", cx);
    assert!(screen.asked(cx).is_empty());
    let clone = "Thu 1 Jan 00:00:00 UTC, GitLab, Clone, sam/harvest, No Group, atlas, Done";
    let delete =
        "Thu 1 Jan 00:00:00 UTC, GitLab, Delete, sam/harvest, tag v1.2, No Group, atlas, Done";
    let push =
        "Thu 1 Jan 00:00:00 UTC, GitLab, Push, sam/harvest, main, Work, atlas, Rejected by you";
    for label in [clone, delete, push] {
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.choose("Group: All groups", "Work", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees(clone, cx));
    assert!(screen.sees(push, cx));
}

#[gpui_kit::test]
fn the_page_of_a_group_has_its_access_to_each_tool(cx: &mut TestAppContext) {
    let (mut screen, _, work) = with_gitlab(Page::Groups, ToolState::SignedIn, cx);
    screen.click_link("Work", cx);
    screen.choose("GitLab: Deny", "Ask", cx);
    let (_, tool) = saved_tool(&mut screen, cx);
    assert_eq!(tool.rules, BTreeMap::from([(work, ASK_FOR_ALL)]));

    screen.click("Choose what Work may do with GitLab", cx);
    assert!(screen.sees("Everything: Ask", cx));
}

#[gpui_kit::test]
fn a_new_group_can_copy_the_access_to_tools(cx: &mut TestAppContext) {
    let (mut screen, _, work) = with_gitlab(Page::Groups, ToolState::SignedIn, cx);
    screen.click_link("Work", cx);
    screen.choose("GitLab: Deny", "Ask", cx);
    screen.saved(cx);
    screen.click("New group", cx);
    screen.click("Name", cx);
    screen.write("Home", cx);
    screen.click("Copy access from: Nothing allowed", cx);
    screen.act(cx, |window, cx| {
        let named = window.find_all_by_label("Work").into_iter();
        let mut items = named.filter(|named| named.role() == Some(Role::MenuItem));
        let place = items.next().unwrap().bounds().center();
        window.drag(place, place, cx);
    });
    assert!(screen.sees("Copy access from: Work", cx));
    screen.click("Create group", cx);

    let changes = screen.saved(cx);
    let (SettingId::Group(Some(home)), _) = changes[0] else {
        panic!("not a group");
    };
    let GitTools(tools) = read(&changes, &tools_id());
    let rules = BTreeMap::from([(work, ASK_FOR_ALL), (home, ASK_FOR_ALL)]);
    assert_eq!(tools.into_values().next().unwrap().rules, rules);
}

#[gpui_kit::test]
fn deleting_a_group_deletes_its_access_to_tools(cx: &mut TestAppContext) {
    let (mut screen, _, work) = with_gitlab(Page::Groups, ToolState::SignedIn, cx);
    screen.click_link("Work", cx);
    screen.choose("GitLab: Deny", "Ask", cx);
    screen.saved(cx);
    screen.choose("More for Work", "Delete", cx);
    screen.click("Delete", cx);

    let changes = screen.saved(cx);
    assert!(changes.contains(&(SettingId::Group(Some(work)), None)));
    let GitTools(tools) = read(&changes, &tools_id());
    assert!(tools.into_values().next().unwrap().rules.is_empty());
}

fn start_at(id: GitToolId, screen: &mut Screen, cx: &mut TestAppContext) {
    let start = Start::from_arguments(&["tools".to_owned(), id.to_string()]).unwrap();
    let view = screen.view.clone();
    screen.act(cx, |window, cx| {
        view.update(cx, |view, cx| view.show(start, window, cx));
    });
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn a_tool_that_another_app_asks_for_opens(cx: &mut TestAppContext) {
    let tools = [tool(Forge::GitHub, GITHUB), tool(Forge::GitLab, GITLAB)];
    let settings = [new_network(), saved_tools(&tools)].concat();
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    for ((id, _), more) in tools.iter().zip(["More for GitHub", "More for GitLab"]) {
        start_at(*id, &mut screen, cx);
        assert!(screen.sees(more, cx), "{more}");
    }

    start_at(GitToolId::generate(), &mut screen, cx);
    assert!(screen.sees("The tool you opened was removed", cx));
}

#[test]
fn something_else_than_the_id_of_a_tool_is_refused() {
    let arguments = ["tools".to_owned(), "GitLab".to_owned()];
    let error = Start::from_arguments(&arguments).unwrap_err();
    assert!(error.to_string().contains("Give an ID after tools"));
}

#[gpui_kit::test]
fn a_machine_that_may_not_change_settings_only_shows_tools(cx: &mut TestAppContext) {
    let machine = Machine {
        name: "atlas".to_owned(),
        role: MachineRole::ControlPlane,
        can_change_settings: false,
        vnc: false,
    };
    let (gitlab, details) = tool(Forge::GitLab, GITLAB);
    let settings = [
        vec![
            set(SettingId::Machine(atlas()), &machine),
            set(SettingId::Group(None), &no_group()),
        ],
        saved_tools(&[(gitlab, details)]),
    ]
    .concat();
    let expired = status(gitlab, ToolState::LoginExpired);
    let screen = Screen::open_with(Page::Tools, settings, |it| it.git_tools = vec![expired], cx);
    assert!(screen.sees("Login expired", cx));
    assert!(screen.sees("GitLab for No Group: Deny", cx));
    let changing = [
        "Sign in",
        "Add a tool",
        "More for GitLab",
        "Choose what No Group may do with GitLab",
    ];
    for label in changing {
        assert!(!screen.sees(label, cx), "{label}");
    }
}

#[gpui_kit::test]
fn a_tool_and_its_dialogs_fit_the_smallest_window_and_wide_ones(cx: &mut TestAppContext) {
    let (mut screen, ..) = with_gitlab(Page::Tools, ToolState::LoginExpired, cx);
    let controls = |screen: &Screen, labels: &[&str], cx: &mut TestAppContext| {
        for width in [px(360.), px(1280.)] {
            let window = VisualTestContext::from_window(screen.window, cx);
            window.simulate_resize(size(width, px(900.)));
            screen.act(cx, |window, _| {
                for label in labels {
                    let place = window.find_by_label(label).bounds();
                    let fits = place.left() >= px(0.) && place.right() <= width;
                    assert!(fits, "{label} at {width}: {place:?}");
                }
            });
        }
    };
    let page = [
        "Sign in",
        "More for GitLab",
        "Address: gitlab.com",
        "GitLab for Work: Deny",
        "Choose what Work may do with GitLab",
    ];
    controls(&screen, &page, cx);

    screen.click("Choose what Work may do with GitLab", cx);
    let rules = ["Everything: Deny", "Push: Deny", "Cancel", "Save"];
    controls(&screen, &rules, cx);
    screen.click("Cancel", cx);

    screen.click("Add a tool", cx);
    let form = [
        "Tool: GitLab",
        "Name",
        "Address",
        "Create one on GitLab",
        "Work: Deny",
        "Add",
    ];
    controls(&screen, &form, cx);
    screen.click("Cancel", cx);

    screen.click_link("Activity", cx);
    assert!(screen.asked(cx).is_empty());
    controls(&screen, &["Group: All groups", "Node: All nodes"], cx);
}

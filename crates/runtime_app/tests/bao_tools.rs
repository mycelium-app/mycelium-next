#![allow(clippy::unwrap_used)]

mod screen;

use std::collections::BTreeMap;

use gpui_kit::{
    Role, TestAppContext, VisualTestContext,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{
    network::{Changes, set},
    window::Page,
};
use runtime_client::Answer;
use runtime_protocol::{
    bao::{
        self, Action, BAO_TOOLS, BaoRules, BaoTool, BaoTools, CheckedToken, RecordedAction,
        ToolStatus,
    },
    command::{Command, ErrorReason, Reply, SecretChange},
    git::{
        self, Forge, GIT_TOOL_NAMES, GIT_TOOLS, GitRules, GitTool, GitToolNames, GitTools,
        ToolState,
    },
    id::{BaoToolId, ChatId, GitToolId, GroupId, Timestamp},
    mcp::{Outcome, Secret},
    settings::{Group, Rule, SettingId},
};
use screen::{Screen, atlas, new_network, no_group, read, refused_for};

const ADDRESS: &str = "https://bao.example.com";
const TOKEN: &str = "placeholder-token";
/// 31 March 2099, 12:00 UTC.
const IN_2099: Timestamp = Timestamp(4_078_641_600_000);

fn tools_id() -> SettingId {
    SettingId::Named(BAO_TOOLS.to_owned())
}

fn group(name: &str) -> (GroupId, Changes) {
    let id = GroupId::generate();
    let group = Group {
        name: name.to_owned(),
        ..no_group()
    };
    (id, vec![set(SettingId::Group(Some(id)), &group)])
}

fn saved_tools(tools: &[(BaoToolId, BaoTool)]) -> Changes {
    let tools = BaoTools(tools.iter().cloned().collect());
    vec![set(tools_id(), &tools)]
}

fn status(tool: BaoToolId, state: ToolState) -> ToolStatus {
    ToolStatus {
        tool,
        state,
        policies: Vec::new(),
        renewed_at: None,
        expires_at: None,
        last_used_at: None,
    }
}

/// Two tools at one address, and the group Work, which may read with one of them.
struct Two {
    screen: Screen,
    work: GroupId,
    studio: (BaoToolId, BaoTool),
    harbour: (BaoToolId, BaoTool),
}

fn two(page: Page, state: ToolState, cx: &mut TestAppContext) -> Two {
    let (work, of_work) = group("Work");
    let tool = |name: &str| {
        let tool = BaoTool {
            name: name.to_owned(),
            address: ADDRESS.to_owned(),
            rules: BTreeMap::new(),
            no_group_rules: BaoRules::DENY,
        };
        (BaoToolId::generate(), tool)
    };
    let (studio, mut harbour) = (tool("Studio"), tool("Harbour"));
    harbour.1.rules.insert(work, BaoRules::same(Rule::Allow));
    let both = saved_tools(&[studio.clone(), harbour.clone()]);
    let settings = [new_network(), of_work, both].concat();
    let told = vec![status(harbour.0, state)];
    let screen = Screen::open_with(page, settings, |it| it.bao_tools = told, cx);
    Two {
        screen,
        work,
        studio,
        harbour,
    }
}

/// Every tool that the app saves, and that it saves nothing else.
#[track_caller]
fn saved(screen: &mut Screen, cx: &mut TestAppContext) -> BTreeMap<BaoToolId, BaoTool> {
    let changes = screen.saved(cx);
    assert_eq!(changes.len(), 1);
    read::<BaoTools>(&changes, &tools_id()).0
}

fn replace(screen: &Screen, field: &str, text: &str, cx: &mut TestAppContext) {
    screen.click(field, cx);
    screen.press("ctrl-a", cx);
    screen.write(text, cx);
}

/// Has the server answer a check of the token that was typed.
#[track_caller]
fn check(screen: &mut Screen, answer: Answer, cx: &mut TestAppContext) {
    let (command, sender) = screen.asked_one(cx);
    let Command::Bao(bao::Request::CheckToken { address, token }) = command else {
        panic!("not a check");
    };
    assert_eq!(address, ADDRESS);
    assert!(token == Secret::new(TOKEN));
    sender.send(answer).unwrap();
}

/// The server takes the token that was typed, and Runtime keeps it.
#[track_caller]
fn keep_token(screen: &mut Screen, cx: &mut TestAppContext) -> BaoToolId {
    let checked = CheckedToken {
        policies: vec!["work-agents".to_owned()],
        expires_at: None,
    };
    check(screen, Ok(Reply::Bao(bao::Reply::Checked(checked))), cx);
    let (command, sender) = screen.asked_one(cx);
    let Command::SetSecret(SecretChange::BaoTool { tool, token }) = command else {
        panic!("not a token");
    };
    assert!(token == Some(Secret::new(TOKEN)));
    sender.send(Ok(Reply::Done)).unwrap();
    tool
}

fn has_dialog(screen: &Screen, cx: &mut TestAppContext) -> bool {
    screen.act(cx, |window, cx| window.has_active_dialog(cx))
}

#[gpui_kit::test]
fn a_tool_shows_what_its_token_may_do_and_how_old_it_is(cx: &mut TestAppContext) {
    let Two {
        mut screen,
        harbour,
        ..
    } = two(Page::Tools, ToolState::SignedIn, cx);
    assert!(screen.sees("Signed in", cx));
    assert!(screen.sees("Address: bao.example.com", cx));
    for unknown in ["Policies:", "Token:", "Last used:"] {
        let is_told = screen.act(cx, |window, _| {
            let mut elements = window.elements().into_iter();
            elements.any(|it| it.label().is_some_and(|label| label.starts_with(unknown)))
        });
        assert!(!is_told, "{unknown}");
    }

    let renewed = ToolStatus {
        policies: vec!["work-agents".to_owned(), "default".to_owned()],
        renewed_at: Some(Timestamp(0)),
        last_used_at: Some(Timestamp(0)),
        ..status(harbour.0, ToolState::SignedIn)
    };
    screen.runtime.bao_tools = vec![renewed.clone()];
    screen.read_again(cx);
    let told = [
        "Policies: work-agents, default",
        "Token: Renewed Thu 1 Jan 00:00 UTC",
        "Last used: Thu 1 Jan 00:00:00 UTC",
    ];
    for label in told {
        assert!(screen.sees(label, cx), "{label}");
    }

    screen.runtime.bao_tools = vec![ToolStatus {
        expires_at: Some(IN_2099),
        ..renewed
    }];
    screen.read_again(cx);
    assert!(screen.sees("Token: Expires 31 March 2099, 12:00 UTC", cx));
}

#[gpui_kit::test]
fn a_tool_that_needs_a_new_token_takes_one(cx: &mut TestAppContext) {
    let Two {
        mut screen,
        harbour,
        ..
    } = two(Page::Tools, ToolState::LoginExpired, cx);
    assert!(screen.sees("Chats can't use Harbour until you sign in again.", cx));
    screen.click("Sign in", cx);
    for absent in ["Address", "Create one on OpenBao"] {
        assert!(!screen.sees(absent, cx), "{absent}");
    }

    replace(&screen, "Access token", TOKEN, cx);
    screen.click("Save", cx);
    assert_eq!(keep_token(&mut screen, cx), harbour.0);
    assert!(screen.sees("Signed in", cx));
    assert!(screen.sees("Policies: work-agents", cx));
    assert!(screen.asked(cx).is_empty(), "its settings stay as they are");
    assert!(!has_dialog(&screen, cx));
}

#[gpui_kit::test]
fn a_group_gets_a_rule_for_everything_or_for_each_action(cx: &mut TestAppContext) {
    let Two {
        mut screen,
        work,
        studio,
        harbour,
    } = two(Page::Tools, ToolState::SignedIn, cx);
    screen.click("Choose what Work may do with Harbour", cx);
    assert!(screen.sees("Harbour for Work", cx));
    screen.choose("Write and sign: Always allow", "Ask", cx);
    screen.choose("Delete: Always allow", "Deny", cx);
    assert!(screen.sees("Read and list: Always allow", cx));
    assert!(screen.sees("Everything: Chosen for each action", cx));
    screen.click("Save", cx);
    let tools = saved(&mut screen, cx);
    let rules = BaoRules {
        read: Rule::Allow,
        write: Rule::Ask,
        delete: Rule::Deny,
    };
    assert_eq!(tools[&harbour.0].rules, BTreeMap::from([(work, rules)]));
    assert_eq!(tools[&studio.0], studio.1);

    screen.choose("Harbour for Work: Chosen for each action", "Deny", cx);
    assert!(saved(&mut screen, cx)[&harbour.0].rules.is_empty());
    screen.choose("Harbour for No Group: Deny", "Ask", cx);
    let no_group = saved(&mut screen, cx)[&harbour.0].no_group_rules;
    assert_eq!(no_group, BaoRules::same(Rule::Ask));
}

#[gpui_kit::test]
fn a_new_tool_can_have_the_address_of_another(cx: &mut TestAppContext) {
    let Two {
        mut screen, work, ..
    } = two(Page::Tools, ToolState::SignedIn, cx);
    screen.click("Add a tool", cx);
    screen.choose("Tool: GitLab", "OpenBao", cx);
    assert!(!screen.sees("Create one on GitLab", cx));
    replace(&screen, "Access token", TOKEN, cx);
    screen.click("Add", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Enter an address that starts with https://", cx));

    replace(&screen, "Address", "https://bao.example.com/ui", cx);
    screen.click("Add", cx);
    let only = "Enter only the address of the server, such as https://bao.example.com";
    assert!(screen.sees(only, cx));

    replace(&screen, "Address", ADDRESS, cx);
    screen.choose("Work: Deny", "Always allow", cx);
    screen.click("Add", cx);
    let refusal = refused_for(ErrorReason::SignInNeeded, "403");
    check(&mut screen, refusal, cx);
    assert!(screen.asked(cx).is_empty());
    let refused = "OpenBao refuses this token. Check it, or create another";
    assert!(screen.sees(refused, cx));

    screen.click("Add", cx);
    let id = keep_token(&mut screen, cx);
    let tools = saved(&mut screen, cx);
    assert_eq!(tools.len(), 3);
    let expected = BaoTool {
        name: "OpenBao".to_owned(),
        address: ADDRESS.to_owned(),
        rules: BTreeMap::from([(work, BaoRules::same(Rule::Allow))]),
        no_group_rules: BaoRules::DENY,
    };
    assert_eq!(tools[&id], expected);
    assert!(!has_dialog(&screen, cx));
    assert!(screen.sees("More for OpenBao", cx));
}

#[gpui_kit::test]
fn a_name_is_taken_by_a_tool_of_any_kind(cx: &mut TestAppContext) {
    let gitlab = GitToolId::generate();
    let tool = GitTool {
        forge: Forge::GitLab,
        address: "https://git.example.com".to_owned(),
        ssh_addresses: Default::default(),
        rules: BTreeMap::new(),
        no_group_rules: GitRules::DENY,
    };
    let names = GitToolNames([(gitlab, "Willow".to_owned())].into());
    let names_id = SettingId::Named(GIT_TOOL_NAMES.to_owned());
    let git = vec![
        set(
            SettingId::Named(GIT_TOOLS.to_owned()),
            &GitTools([(gitlab, tool)].into()),
        ),
        set(names_id.clone(), &names),
    ];
    let bao = BaoTool {
        name: "Harbour".to_owned(),
        address: ADDRESS.to_owned(),
        rules: BTreeMap::new(),
        no_group_rules: BaoRules::DENY,
    };
    let bao_id = BaoToolId::generate();
    let settings = [new_network(), git, saved_tools(&[(bao_id, bao)])].concat();
    let mut screen = Screen::open(Page::Tools, settings, cx);

    screen.choose("More for Harbour", "Rename", cx);
    replace(&screen, "Name", "willow", cx);
    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
    let taken = "There is already a tool called Willow. Enter another name";
    assert!(screen.sees(taken, cx));
    replace(&screen, "Name", "Studio", cx);
    screen.click("Save", cx);
    assert_eq!(saved(&mut screen, cx)[&bao_id].name, "Studio");
    assert!(screen.sees("More for Studio", cx));

    screen.click_link("Willow", cx);
    screen.choose("More for Willow", "Rename", cx);
    replace(&screen, "Name", "studio", cx);
    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
    let taken = "There is already a tool called Studio. Enter another name";
    assert!(screen.sees(taken, cx));
}

#[gpui_kit::test]
fn a_tool_is_removed_alone_after_a_question(cx: &mut TestAppContext) {
    let Two {
        mut screen, studio, ..
    } = two(Page::Tools, ToolState::SignedIn, cx);
    screen.choose("More for Harbour", "Remove", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Remove Harbour?", cx));
    screen.click("Remove", cx);
    assert_eq!(saved(&mut screen, cx), BTreeMap::from([studio]));
    assert!(screen.sees("More for Studio", cx));
}

#[gpui_kit::test]
fn a_group_is_copied_and_deleted_with_its_access(cx: &mut TestAppContext) {
    let Two {
        mut screen,
        work,
        harbour,
        ..
    } = two(Page::Groups, ToolState::SignedIn, cx);
    screen.click_link("Work", cx);
    screen.choose("Studio: Deny", "Ask", cx);
    saved(&mut screen, cx);

    screen.click("New group", cx);
    replace(&screen, "Name", "Home", cx);
    screen.click("Copy access from: Nothing allowed", cx);
    screen.act(cx, |window, cx| {
        let named = window.find_all_by_label("Work").into_iter();
        let mut items = named.filter(|named| named.role() == Some(Role::MenuItem));
        let place = items.next().unwrap().bounds().center();
        window.drag(place, place, cx);
    });
    screen.click("Create group", cx);
    let changes = screen.saved(cx);
    let (SettingId::Group(Some(home)), _) = changes[0] else {
        panic!("not a group");
    };
    let BaoTools(tools) = read(&changes, &tools_id());
    let allowed = BaoRules::same(Rule::Allow);
    let both = BTreeMap::from([(work, allowed), (home, allowed)]);
    assert_eq!(tools[&harbour.0].rules, both);

    screen.click_link("Work", cx);
    screen.choose("More for Work", "Delete", cx);
    screen.click("Delete", cx);
    let changes = screen.saved(cx);
    let BaoTools(tools) = read(&changes, &tools_id());
    assert!(tools.values().all(|tool| !tool.rules.contains_key(&work)));
    assert!(tools[&harbour.0].rules.contains_key(&home));
}

#[gpui_kit::test]
fn activity_of_both_kinds_is_one_list_with_the_newest_first(cx: &mut TestAppContext) {
    let Two {
        mut screen,
        work,
        harbour,
        ..
    } = two(Page::Tools, ToolState::SignedIn, cx);
    let second = |seconds: u64| Timestamp(seconds * 1000);
    let did = |id, action, path: &str, outcome| RecordedAction {
        id,
        at: second(id),
        chat: ChatId::generate(),
        group: Some(work),
        worker: atlas(),
        tool: harbour.0,
        tool_name: "Harbour".to_owned(),
        action,
        path: path.to_owned(),
        asked: false,
        outcome,
        node: atlas(),
    };
    screen.runtime.bao_actions = vec![
        did(
            4,
            Action::Write,
            "ssh-client-signer/sign/agents",
            Outcome::Rejected,
        ),
        did(2, Action::Read, "secret/data/harvest", Outcome::Succeeded),
    ];
    screen.runtime.actions = vec![git::RecordedAction {
        id: 3,
        at: second(3),
        chat: ChatId::generate(),
        group: None,
        worker: atlas(),
        tool: GitToolId::generate(),
        tool_name: "GitLab".to_owned(),
        action: git::Action::Fetch,
        repository: "sam/harvest".to_owned(),
        refs: Vec::new(),
        asked: false,
        outcome: Outcome::Succeeded,
        node: atlas(),
    }];
    screen.click_link("Activity", cx);
    assert!(screen.asked(cx).is_empty());
    let rows = [
        "Thu 1 Jan 00:00:04 UTC, Harbour, Write, ssh-client-signer/sign/agents, Work, atlas, Rejected by you",
        "Thu 1 Jan 00:00:03 UTC, GitLab, Fetch, sam/harvest, No Group, atlas, Done",
        "Thu 1 Jan 00:00:02 UTC, Harbour, Read, secret/data/harvest, Work, atlas, Done",
    ];
    let places = screen.act(cx, |window, _| {
        rows.map(|row| window.find_by_label(row).bounds().top())
    });
    assert!(places.is_sorted(), "{places:?}");

    screen.choose("Group: All groups", "No Group", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees(rows[0], cx));
    assert!(screen.sees(rows[1], cx));
}

#[gpui_kit::test]
fn a_tool_and_its_dialogs_fit_the_smallest_window_and_wide_ones(cx: &mut TestAppContext) {
    let Two { screen, .. } = two(Page::Tools, ToolState::LoginExpired, cx);
    let fit = |labels: &[&str], cx: &mut TestAppContext| {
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
        "More for Harbour",
        "Address: bao.example.com",
        "Harbour for Work: Always allow",
        "Choose what Work may do with Harbour",
    ];
    fit(&page, cx);

    screen.click("Choose what Work may do with Harbour", cx);
    let rules = [
        "Everything: Always allow",
        "Write and sign: Always allow",
        "Cancel",
        "Save",
    ];
    fit(&rules, cx);
    screen.click("Cancel", cx);

    screen.click("Add a tool", cx);
    screen.choose("Tool: GitLab", "OpenBao", cx);
    let form = ["Tool: OpenBao", "Name", "Address", "Work: Deny", "Add"];
    fit(&form, cx);
}

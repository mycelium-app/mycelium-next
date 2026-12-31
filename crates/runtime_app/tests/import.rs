#![allow(clippy::unwrap_used)]

mod screen;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    TestAppContext, VisualTestContext, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{network::set, window::Page};
use runtime_client::Answer;
use runtime_protocol::{
    account::SignInPage,
    command::{Command, HarnessState, HarnessSummary, Reply},
    id::{ChatId, GroupId, HarnessId, Timestamp},
    import::{
        Collection, FILES, Found, ImportedRules, OpenedTools, PICTURES, Place, Problem,
        ProblemKind, QUEUED_MESSAGES, Request, RuleCollection, RuleProblem, RuleProblemKind, Run,
        RunState, SignIn, Source, Start, Status, TOOL_OUTPUTS, UNKNOWN_QUEUE,
    },
    mcp::Secret,
    settings::{Group, SettingId},
};
use screen::{Asked, Screen, new_network, no_group, refused};
use serde_json::Value;

const ADDRESS: &str = "https://mycelium.example.com";
/// 28 December 2026, 12:00 UTC.
const NOON: u64 = 1_798_459_200_000;

/// Opens the dialog on a machine whose Runtime says this about its imports.
fn dialog(status: Status, cx: &mut TestAppContext) -> Screen {
    let screen = page(status, cx);
    screen.click("Import chats", cx);
    screen
}

/// Opens the dialog of the rules, through the menu beside "Import chats".
fn rules_dialog(status: Status, cx: &mut TestAppContext) -> Screen {
    let screen = page(status, cx);
    screen.click("More to import", cx);
    screen.click("Import rules", cx);
    screen
}

fn group_rules(
    group: GroupId,
    name: &str,
    is_new: bool,
    rules: usize,
    servers: usize,
) -> RuleCollection {
    let place = Place::Group {
        group,
        name: name.to_owned(),
        is_new,
    };
    RuleCollection {
        place,
        rules,
        servers,
    }
}

fn our_rules(rules: usize) -> RuleCollection {
    RuleCollection {
        place: Place::NoGroup,
        rules,
        servers: 0,
    }
}

fn page(status: Status, cx: &mut TestAppContext) -> Screen {
    let prepare = |runtime: &mut screen::Runtime| runtime.import = status;
    Screen::open_with(Page::Backup, new_network(), prepare, cx)
}

fn signed_in() -> Status {
    Status {
        sign_in: SignIn::SignedIn {
            address: ADDRESS.to_owned(),
        },
        ..Status::default()
    }
}

fn found(id: impl ToString, title: &str) -> Found {
    Found {
        id: id.to_string(),
        title: title.to_owned(),
        last_used: Some(Timestamp(NOON)),
    }
}

fn group(name: &str, is_new: bool, chats: Vec<Found>) -> Collection {
    let place = Place::Group {
        group: GroupId::generate(),
        name: name.to_owned(),
        is_new,
    };
    Collection { place, chats }
}

fn request(asked: Asked) -> (Request, tokio::sync::oneshot::Sender<Answer>) {
    match asked {
        (Command::ImportChats(request), answer) => (request, answer),
        (command, _) => panic!("not about an import: {command:?}"),
    }
}

fn offer(screen: &mut Screen, source: Source, chats: Vec<Collection>, cx: &mut TestAppContext) {
    let (asked, answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::Find(source));
    answer.send(Ok(Reply::ChatsToImport(chats))).unwrap();
    assert!(screen.asked(cx).is_empty());
}

fn found_rules(screen: &mut Screen, rules: Vec<RuleCollection>, cx: &mut TestAppContext) {
    let (asked, answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::FindRules);
    answer.send(Ok(Reply::RulesToImport(rules))).unwrap();
    assert!(screen.asked(cx).is_empty());
}

/// Runtime has this to say from now on, and the app reads it.
fn now_says(screen: &mut Screen, status: Status, cx: &mut TestAppContext) {
    screen.runtime.import = status;
    cx.executor().advance_clock(Duration::from_secs(11));
    screen.act(cx, |_, _| ());
    assert!(screen.asked(cx).is_empty());
}

fn tick(screen: &Screen, label: &str, cx: &mut TestAppContext) -> (Option<bool>, Option<bool>) {
    screen.act(cx, |window, _| {
        let tick = window.find_by_label(label);
        (tick.checked(), tick.indeterminate())
    })
}

fn running(done: usize) -> Run {
    Run {
        total: 244,
        done,
        imported: done,
        state: RunState::Running,
        problems: Vec::new(),
    }
}

fn with_run(run: Run) -> Status {
    Status {
        run: Some(run),
        ..Status::default()
    }
}

#[gpui_kit::test]
fn a_person_signs_in_to_mycelium_with_the_browser(cx: &mut TestAppContext) {
    let mut screen = dialog(Status::default(), cx);
    screen.click("Sign in", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Enter the address of Mycelium", cx));

    screen.click("Address", cx);
    screen.write(ADDRESS, cx);
    screen.press("enter", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    let sign_in = Request::SignIn {
        address: ADDRESS.to_owned(),
    };
    assert_eq!(asked, sign_in);
    let page = SignInPage {
        address: Secret::new(format!("{ADDRESS}/device")),
        code: Some(Secret::new("WXYZ-1234")),
        gives_code: false,
    };
    let waiting = Status {
        sign_in: SignIn::Waiting(page),
        ..Status::default()
    };
    screen.runtime.import = waiting.clone();
    answer.send(Ok(Reply::ChatImport(waiting))).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Open sign-in page", cx));
    assert!(screen.sees("WXYZ-1234", cx));
    assert!(!screen.sees("Sign in", cx));

    screen.runtime.import = signed_in();
    cx.executor().advance_clock(Duration::from_secs(2));
    screen.act(cx, |_, _| ());
    offer(&mut screen, Source::Mycelium, Vec::new(), cx);
    assert!(screen.sees("From: Mycelium, mycelium.example.com", cx));
}

#[gpui_kit::test]
fn a_refused_sign_in_says_why_and_can_be_tried_again(cx: &mut TestAppContext) {
    let refused = SignIn::Failed("The sign-in was refused".to_owned());
    let status = Status {
        sign_in: refused,
        ..Status::default()
    };
    let screen = dialog(status, cx);
    assert!(screen.sees("The sign-in was refused", cx));
    assert!(screen.sees("Sign in", cx));
}

#[gpui_kit::test]
fn closing_the_dialog_before_an_import_gives_up_the_login(cx: &mut TestAppContext) {
    let mut screen = dialog(signed_in(), cx);
    let chats = vec![found(ChatId::generate(), "Bake bread")];
    let work = group("Work", false, chats);
    offer(&mut screen, Source::Mycelium, vec![work], cx);
    screen.click("Cancel", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::CancelSignIn);
}

#[gpui_kit::test]
fn escape_gives_up_the_login_too(cx: &mut TestAppContext) {
    let mut screen = dialog(signed_in(), cx);
    let chats = vec![found(ChatId::generate(), "Bake bread")];
    let work = group("Work", false, chats);
    offer(&mut screen, Source::Mycelium, vec![work], cx);
    screen.press("escape", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::CancelSignIn);
}

#[gpui_kit::test]
fn closing_the_dialog_ends_the_search_for_chats_of_an_agent(cx: &mut TestAppContext) {
    let status = Status {
        agents: vec![HarnessId::new("claude")],
        ..Status::default()
    };
    let mut screen = dialog(status, cx);
    screen.choose("From: Mycelium", "claude on atlas", cx);
    let (asked, _unanswered) = request(screen.asked_one(cx));
    assert_eq!(
        asked,
        Request::Find(Source::Agent(HarnessId::new("claude")))
    );

    screen.click("Cancel", cx);

    let (asked, _answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::CancelSignIn);
}

#[gpui_kit::test]
fn a_source_without_chats_offers_only_to_close_the_dialog(cx: &mut TestAppContext) {
    let mut screen = dialog(signed_in(), cx);
    offer(&mut screen, Source::Mycelium, Vec::new(), cx);
    assert!(screen.sees("There are no chats here", cx));
    assert!(!screen.sees("Cancel", cx));

    screen.click("Close", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::CancelSignIn);
    assert!(!screen.sees("There are no chats here", cx));
}

#[gpui_kit::test]
fn whole_groups_and_single_chats_are_chosen(cx: &mut TestAppContext) {
    let ids: Vec<ChatId> = (0..3).map(|_| ChatId::generate()).collect();
    let work = vec![found(ids[0], "Plan the garden"), found(ids[1], "")];
    let offered = vec![
        group("Work", true, work),
        group("Personal", false, vec![found(ids[2], "Bake bread")]),
    ];
    let mut screen = dialog(signed_in(), cx);
    offer(&mut screen, Source::Mycelium, offered, cx);
    screen.act(cx, |window, cx| window.click("start", cx));
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Choose at least one chat", cx));

    screen.click("Work", cx);
    assert_eq!(tick(&screen, "Work", cx).0, Some(true));
    assert!(screen.sees("Import 2 chats", cx));
    screen.click("Choose single chats of Work", cx);
    screen.click("Untitled chat", cx);
    screen.click("Use these chats", cx);
    assert_eq!(tick(&screen, "Work", cx).1, Some(true));
    assert_eq!(tick(&screen, "Personal", cx).0, Some(false));

    screen.click("Import 1 chat", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    let chats = BTreeSet::from([ids[0]]);
    assert_eq!(asked, Request::Start(Start::Mycelium { chats }));
    answer.send(refused("Another import runs")).unwrap();
    assert!(screen.sees("Another import runs", cx));
}

#[gpui_kit::test]
fn going_back_to_the_groups_keeps_what_is_ticked(cx: &mut TestAppContext) {
    let chats = vec![
        found(ChatId::generate(), "Plan the garden"),
        found(ChatId::generate(), "Bake bread"),
    ];
    let mut screen = dialog(signed_in(), cx);
    offer(
        &mut screen,
        Source::Mycelium,
        vec![group("Work", false, chats)],
        cx,
    );
    screen.click("Choose single chats of Work", cx);
    screen.click("Bake bread", cx);
    screen.click("Back to the groups", cx);
    assert!(screen.sees("Import 1 chat", cx));
}

#[gpui_kit::test]
fn chats_of_an_agent_go_into_one_group(cx: &mut TestAppContext) {
    let claude = HarnessId::new("claude");
    let personal = GroupId::generate();
    let shown = Group {
        name: "Personal".to_owned(),
        ..no_group()
    };
    let settings = [
        new_network(),
        vec![set(SettingId::Group(Some(personal)), &shown)],
    ];
    let prepare = |runtime: &mut screen::Runtime| {
        runtime.import.agents = vec![claude.clone()];
        runtime.harnesses = vec![HarnessSummary {
            harness: claude.clone(),
            account: None,
            sandboxed: false,
            name: "Claude Code".to_owned(),
            state: HarnessState::Ready,
            takes_images: true,
            models: Vec::new(),
        }];
    };
    let mut screen = Screen::open_with(Page::Backup, settings.concat(), prepare, cx);
    screen.click("Import chats", cx);
    screen.choose("From: Mycelium", "Claude Code on atlas", cx);
    let folder = Collection {
        place: Place::Folder("/srv/garden".to_owned()),
        chats: vec![found("one", "Plan the garden"), found("two", "Bake bread")],
    };
    let source = Source::Agent(claude.clone());
    offer(&mut screen, source, vec![folder], cx);

    screen.choose("Into group: No Group", "Personal", cx);
    screen.click("/srv/garden", cx);
    screen.click("Import 2 chats", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    let start = Start::Agent {
        harness: claude,
        sessions: BTreeSet::from(["one".to_owned(), "two".to_owned()]),
        group: Some(personal),
    };
    assert_eq!(asked, Request::Start(start));
}

#[gpui_kit::test]
fn chats_that_cannot_be_listed_are_looked_for_again(cx: &mut TestAppContext) {
    let mut screen = dialog(signed_in(), cx);
    let (_, answer) = request(screen.asked_one(cx));
    answer.send(refused("Mycelium did not answer")).unwrap();
    assert!(screen.sees("Mycelium did not answer", cx));
    screen.click("Try again", cx);
    offer(&mut screen, Source::Mycelium, Vec::new(), cx);
    assert!(!screen.sees("Mycelium did not answer", cx));
}

#[gpui_kit::test]
fn the_dialog_content_group_is_named_after_the_live_import_title(cx: &mut TestAppContext) {
    let mut screen = page(with_run(running(86)), cx);
    VisualTestContext::from_window(screen.window, cx).simulate_accessibility_activation();
    screen.click("Importing 86 of 244", cx);
    let check = |screen: &Screen, name: &str, cx: &mut TestAppContext| {
        let tree = screen.act(cx, |window, _| window.debug_a11y_tree_json());
        let tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
        let nodes = &tree["nodes"];
        let mut all = nodes.as_object().unwrap().values();
        let dialog = all.find(|node| node["aria"]["role"] == "Dialog").unwrap();

        let mut inside = vec![dialog];
        while let Some(node) = inside.pop() {
            if node["aria"]["role"] == "Group" && node["aria"]["label"] == name {
                return;
            }

            let children = node["children"].as_array().into_iter().flatten();
            inside.extend(children.map(|id| &nodes[id.as_str().unwrap()]));
        }

        panic!("no group {name:?} in the dialog");
    };

    check(&screen, "Importing chats", cx);
    let finished = Run {
        state: RunState::Finished,
        ..running(244)
    };

    now_says(&mut screen, with_run(finished), cx);
    check(&screen, "244 of 244 chats imported", cx);
}

#[gpui_kit::test]
fn an_import_goes_on_in_the_background_until_it_is_stopped(cx: &mut TestAppContext) {
    let mut screen = page(with_run(running(86)), cx);
    screen.click("Importing 86 of 244", cx);
    assert!(screen.sees("86 of 244 chats", cx));
    screen.click("Continue in the background", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("86 of 244 chats", cx));

    now_says(&mut screen, with_run(running(90)), cx);
    screen.click("Importing 90 of 244", cx);
    screen.click("Stop", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::Stop);
    answer.send(refused("Runtime is busy")).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Runtime is busy", cx));
}

#[gpui_kit::test]
fn the_result_names_only_chats_that_failed_or_lost_something(cx: &mut TestAppContext) {
    let problem = |title: &str, kind| Problem {
        id: title.to_owned(),
        title: title.to_owned(),
        kind,
    };
    let left_out = |counts: &[(&str, usize)]| {
        let counts = counts
            .iter()
            .map(|(kind, count)| ((*kind).to_owned(), *count));
        ProblemKind::LeftOut(counts.collect::<BTreeMap<_, _>>())
    };
    let lost = left_out(&[(TOOL_OUTPUTS, 31), (QUEUED_MESSAGES, 2)]);
    let unknown = left_out(&[(FILES, 2), (PICTURES, 1), (UNKNOWN_QUEUE, 1)]);
    let run = Run {
        done: 244,
        imported: 243,
        state: RunState::Finished,
        problems: vec![
            problem("Plan the garden", ProblemKind::AlreadyHereAndDifferent),
            problem("Bake bread", lost),
            problem("Paint the shed", unknown),
        ],
        ..running(0)
    };
    let mut screen = page(with_run(run), cx);
    screen.click("Import chats", cx);

    for result in [
        "Plan the garden: Already here and different",
        "Bake bread: Left out 2 queued messages, 31 tool outputs",
        "Paint the shed: Left out 1 picture, 2 files. May have left out queued messages",
    ] {
        assert!(screen.sees(result, cx), "{result}");
    }

    screen.click("Done", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::Dismiss);
    screen.runtime.import = Status::default();
    answer
        .send(Ok(Reply::ChatImport(Status::default())))
        .unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Done", cx));
}

#[gpui_kit::test]
fn an_import_that_could_not_go_on_says_why(cx: &mut TestAppContext) {
    let reason = "Runtime restarted, which ended the sign-in. Sign in again to go on";
    let run = Run {
        state: RunState::Failed(reason.to_owned()),
        ..running(86)
    };
    let screen = page(with_run(run), cx);
    screen.click("Import chats", cx);
    assert!(screen.sees(reason, cx));
}

#[gpui_kit::test]
fn the_menu_beside_import_chats_opens_the_dialog_of_the_rules(cx: &mut TestAppContext) {
    let mut screen = page(Status::default(), cx);
    screen.click("More to import", cx);
    screen.click("Import rules", cx);
    assert!(screen.sees("From: Mycelium", cx));
    assert!(screen.sees("Address", cx));
    assert!(screen.sees("Sign in", cx));
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn the_dialog_lists_what_each_group_has_and_counts_the_ticked_rules(cx: &mut TestAppContext) {
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![
        group_rules(GroupId::generate(), "Work", false, 38, 4),
        group_rules(GroupId::generate(), "Personal", true, 9, 1),
        our_rules(3),
    ];
    found_rules(&mut screen, offered, cx);

    for counts in [
        "38 rules, 4 servers",
        "New group, 9 rules, 1 server",
        "3 rules",
    ] {
        assert!(screen.sees(counts, cx), "{counts}");
    }

    screen.click("Work", cx);
    assert!(screen.sees("Import 38 rules", cx));
    screen.click("No Group", cx);
    assert!(screen.sees("Import 41 rules", cx));
}

#[gpui_kit::test]
fn nothing_ticked_asks_for_a_group_and_asks_runtime_for_nothing(cx: &mut TestAppContext) {
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(GroupId::generate(), "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.act(cx, |window, cx| window.click("start", cx));
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Choose at least one group", cx));
}

#[gpui_kit::test]
fn the_ticked_groups_are_the_ones_that_are_imported(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(work, "Work", false, 38, 4), our_rules(3)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("No Group", cx);
    screen.click("Import 41 rules", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work), None]);
    assert_eq!(asked, Request::ImportRules { groups });
}

#[gpui_kit::test]
fn a_refused_import_says_why_and_keeps_what_is_ticked(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(work, "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("Import 38 rules", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work)]);
    assert_eq!(asked, Request::ImportRules { groups });
    answer.send(refused("Another import runs")).unwrap();
    assert!(screen.sees("Another import runs", cx));
    assert_eq!(tick(&screen, "Work", cx).0, Some(true));
    assert!(screen.sees("Import 38 rules", cx));
}

#[gpui_kit::test]
fn the_result_says_what_was_imported_and_what_became_of_each_rule(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let personal = GroupId::generate();
    let place = |group: GroupId, name: &str| Place::Group {
        group,
        name: name.to_owned(),
        is_new: false,
    };
    let problem = |group: GroupId, name: &str, server: &str, kind, rules| RuleProblem {
        place: place(group, name),
        server: server.to_owned(),
        kind,
        rules,
    };
    let imported = ImportedRules {
        total: 50,
        imported: 40,
        opened: Vec::new(),
        problems: vec![
            problem(work, "Work", "Tracker", RuleProblemKind::NoServer, 4),
            problem(work, "Work", "Notes", RuleProblemKind::SeveralServers, 3),
            problem(work, "Work", "Search", RuleProblemKind::AddressShortened, 2),
            problem(work, "Work", "Calendar", RuleProblemKind::KeptHere, 1),
            problem(
                personal,
                "Personal",
                "Mail",
                RuleProblemKind::FieldLimits,
                2,
            ),
            problem(
                personal,
                "Personal",
                "Chat",
                RuleProblemKind::EditedAnswers,
                5,
            ),
            problem(
                personal,
                "Personal",
                "Recipes",
                RuleProblemKind::KindsOfModel,
                1,
            ),
        ],
    };
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(work, "Work", false, 50, 2)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("Import 50 rules", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work)]);
    assert_eq!(asked, Request::ImportRules { groups });
    answer.send(Ok(Reply::RulesImported(imported))).unwrap();
    assert!(screen.sees("40 of 50 rules imported", cx));

    for said in [
        "Work, Tracker: Left out 4 rules: add the server first",
        "Work, Notes: Left out 3 rules: several servers here match",
        "Work, Search: Left out 2 rules: Mycelium hides part of the address",
        "Work, Calendar: Kept the level set here for 1 tool",
        "Personal, Mail: Made 2 rules stricter: Mycelium limits a field",
        "Personal, Chat: Denied 5 tools: Runtime can't show you a response before the agent gets it",
        "Personal, Recipes: Made 1 rule stricter: Mycelium blocks some models",
    ] {
        assert!(screen.sees(said, cx), "{said}");
    }
}

#[gpui_kit::test]
fn the_result_names_every_tool_that_is_no_longer_denied_first(cx: &mut TestAppContext) {
    let opened = |server: &str, tools: &[&str], other_tools| OpenedTools {
        place: Place::NoGroup,
        server: server.to_owned(),
        tools: tools.iter().map(ToString::to_string).collect(),
        other_tools,
    };
    let left_out = RuleProblem {
        place: Place::NoGroup,
        server: "Mail".to_owned(),
        kind: RuleProblemKind::NoServer,
        rules: 1,
    };
    let imported = ImportedRules {
        total: 9,
        imported: 8,
        opened: vec![
            opened("Tracker", &["merge", "delete_branch", "push"], false),
            opened("Notes", &["erase"], false),
            opened("Search", &["index", "forget"], true),
            opened("Calendar", &[], true),
        ],
        problems: vec![left_out],
    };
    let mut screen = rules_dialog(signed_in(), cx);
    found_rules(&mut screen, vec![our_rules(9)], cx);
    screen.click("No Group", cx);
    screen.click("Import 9 rules", cx);
    let (_, answer) = request(screen.asked_one(cx));
    answer.send(Ok(Reply::RulesImported(imported))).unwrap();
    assert!(screen.asked(cx).is_empty());

    let lines = [
        "No Group, Tracker: 3 tools no longer denied: merge, delete_branch, push",
        "No Group, Notes: 1 tool no longer denied: erase",
        "No Group, Search: 2 tools no longer denied: index, forget and its other tools",
        "No Group, Calendar: Its tools are no longer denied",
        "No Group, Mail: Left out 1 rule: add the server first",
    ];
    let tops = screen.act(cx, |window, _| {
        lines.map(|line| window.find_by_label(line).bounds().top())
    });
    assert!(tops.is_sorted(), "{tops:?}");
}

#[gpui_kit::test]
fn many_names_of_tools_do_not_run_into_the_next_line_of_the_result(cx: &mut TestAppContext) {
    let tools: Vec<String> = (0..40).map(|it| format!("delete_branch_{it}")).collect();
    let first = format!(
        "No Group, Tracker: 40 tools no longer denied: {}",
        tools.join(", ")
    );
    let opened = |server: &str, tools: Vec<String>| OpenedTools {
        place: Place::NoGroup,
        server: server.to_owned(),
        other_tools: tools.is_empty(),
        tools,
    };
    let others = (0..12).map(|it| opened(&format!("Notes {it}"), Vec::new()));
    let imported = ImportedRules {
        total: 9,
        imported: 9,
        opened: std::iter::once(opened("Tracker", tools))
            .chain(others)
            .collect(),
        problems: Vec::new(),
    };
    let mut screen = rules_dialog(signed_in(), cx);
    found_rules(&mut screen, vec![our_rules(9)], cx);
    screen.click("No Group", cx);
    screen.click("Import 9 rules", cx);
    let (_, answer) = request(screen.asked_one(cx));
    answer.send(Ok(Reply::RulesImported(imported))).unwrap();
    assert!(screen.asked(cx).is_empty());

    let next = "No Group, Notes 0: Its tools are no longer denied";
    let (end, start) = screen.act(cx, |window, _| {
        let end = window.find_by_label(&first).bounds().bottom();
        (end, window.find_by_label(next).bounds().top())
    });
    assert!(end <= start, "{end:?} is below {start:?}");
}

#[gpui_kit::test]
fn done_closes_the_dialog_and_asks_nothing_more(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(work, "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("Import 38 rules", cx);
    let (asked, answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work)]);
    assert_eq!(asked, Request::ImportRules { groups });
    let imported = ImportedRules {
        total: 38,
        imported: 38,
        opened: Vec::new(),
        problems: Vec::new(),
    };
    answer.send(Ok(Reply::RulesImported(imported))).unwrap();
    assert!(screen.sees("38 of 38 rules imported", cx));

    screen.click("Done", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(!screen.sees("Done", cx));
}

#[gpui_kit::test]
fn closing_the_dialog_of_the_rules_gives_up_the_login(cx: &mut TestAppContext) {
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(GroupId::generate(), "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.click("Cancel", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    assert_eq!(asked, Request::CancelSignIn);
}

#[gpui_kit::test]
fn escape_leaves_a_running_import_to_runtime(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let mut screen = rules_dialog(signed_in(), cx);
    let offered = vec![group_rules(work, "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("Import 38 rules", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work)]);
    assert_eq!(asked, Request::ImportRules { groups });

    screen.press("escape", cx);
    assert!(screen.asked(cx).is_empty());
}

#[gpui_kit::test]
fn an_import_of_chats_does_not_keep_the_rules_from_being_imported(cx: &mut TestAppContext) {
    let work = GroupId::generate();
    let status = Status {
        run: Some(running(86)),
        ..signed_in()
    };
    let mut screen = rules_dialog(status, cx);
    let offered = vec![group_rules(work, "Work", false, 38, 4)];
    found_rules(&mut screen, offered, cx);
    screen.click("Work", cx);
    screen.click("Import 38 rules", cx);
    let (asked, _answer) = request(screen.asked_one(cx));
    let groups = BTreeSet::from([Some(work)]);
    assert_eq!(asked, Request::ImportRules { groups });
}

#[gpui_kit::test]
fn a_small_and_a_wide_window_cut_off_nothing_of_the_import_of_rules(cx: &mut TestAppContext) {
    for (width, height) in [(760., 480.), (1280., 720.)] {
        let work = GroupId::generate();
        let mut screen = page(signed_in(), cx);
        cx.simulate_window_resize(screen.window, size(px(width), px(height)));
        let cut_off = |screen: &Screen, labels: &[&'static str], cx: &mut TestAppContext| {
            screen.act(cx, |window, _| {
                let is_cut = |label: &&&str| {
                    let bounds = window.find_by_label(label).bounds();
                    let is_wide = bounds.left() < px(0.) || bounds.right() > px(width);
                    is_wide || bounds.top() < px(0.) || bounds.bottom() > px(height)
                };
                labels.iter().filter(is_cut).copied().collect::<Vec<_>>()
            })
        };
        screen.click("More to import", cx);
        assert_eq!(cut_off(&screen, &["Import rules"], cx), [""; 0], "{width}");

        screen.click("Import rules", cx);
        let name = "Everything for the harbour and its many visitors";
        let offered = vec![group_rules(work, name, true, 38, 4), our_rules(3)];
        found_rules(&mut screen, offered, cx);
        screen.click(name, cx);
        let choice = [
            "From: Mycelium, mycelium.example.com",
            name,
            "New group, 38 rules, 4 servers",
            "Cancel",
            "Import 38 rules",
        ];
        assert_eq!(cut_off(&screen, &choice, cx), [""; 0], "{width}");

        screen.click("Import 38 rules", cx);
        let (_, answer) = request(screen.asked_one(cx));
        let problem = |number: usize| RuleProblem {
            place: Place::NoGroup,
            server: format!("Tracker {number}"),
            kind: RuleProblemKind::EditedAnswers,
            rules: 2,
        };
        let imported = ImportedRules {
            total: 38,
            imported: 38,
            opened: Vec::new(),
            problems: (0..20).map(problem).collect(),
        };
        answer.send(Ok(Reply::RulesImported(imported))).unwrap();
        assert!(screen.asked(cx).is_empty());
        let first = "No Group, Tracker 0: Denied 2 tools: Runtime can't show you a response before the agent gets it";
        assert_eq!(cut_off(&screen, &[first, "Done"], cx), [""; 0], "{width}");
    }
}

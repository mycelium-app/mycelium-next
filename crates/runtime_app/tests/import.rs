#![allow(clippy::unwrap_used)]

mod screen;

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    TestAppContext, VisualTestContext,
    test::{TestQueryExt, TestWindowExt},
};
use runtime_app::{network::set, window::Page};
use runtime_client::Answer;
use runtime_protocol::{
    account::SignInPage,
    command::{Command, HarnessState, HarnessSummary, Reply},
    id::{ChatId, GroupId, HarnessId, Timestamp},
    import::{
        Collection, FILES, Found, PICTURES, Place, Problem, ProblemKind, QUEUED_MESSAGES, Request,
        Run, RunState, SignIn, Source, Start, Status, TOOL_OUTPUTS, UNKNOWN_QUEUE,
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

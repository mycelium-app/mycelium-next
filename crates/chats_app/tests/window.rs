#![allow(clippy::unwrap_used)]

#[path = "../../ui_chat/tests/support/mod.rs"]
mod support;

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use chats_app::window::{self, ChatsWindow};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, BackGestureEvent, BackGesturePhase, Bounds, ClipboardEntry,
    ClipboardItem, Decorations, Entity, Image, ImageFormat, LongPressEvent, Pixels, PlatformInput,
    Role, ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, Tiling, TouchPhase,
    VisualTestContext, Window,
    base::Root,
    component::WindowExt,
    point, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use jiff::ZonedDateTime;
use runtime_client::{Answer, Lost, Remedy, Request, Update};
use runtime_protocol::{
    account::{Login, OfferedModel},
    client::RequestError,
    command::{
        ChatProgress, ChatSummary, Command, CommandError, Earlier, ErrorReason, FollowFrom,
        FromServer, HarnessState, HarnessSummary, MachineSummary, ProgressAmount, Reply, StartChat,
    },
    git::{Forge, GIT_TOOLS, GitRules, GitTool, GitTools, PushRule},
    id::{
        AccountId, ChatId, GitToolId, GroupId, HarnessId, MachineId, Mark, ModelId, PolicyId,
        Position, PromptId, RouteId, Tag, Term, Timestamp,
    },
    log::{
        AcpMessage, AcpSide, AgentChoice, AgentExited, AgentStarting, ChatCreated, ChatFolder,
        ChatMoved, ChatNotShortened, ChatPaused, Entry, Event, ExitCause, LimitsChanged,
        MoveReason, PlaceChanged, PromptAccepted, PromptQueued, PromptWithdrawn, RouteChanged,
        Status, SummaryWritten, TurnEnded, TurnOutcome, WithdrawnBy,
    },
    notifications::Request as Notification,
    raw::RawJson,
    search::{Extract, Found, Source},
    settings::{
        Group, GroupPolicy, Internet, Limit, LimitChoices, Limits, Machine, PlaceChoice, Policy,
        Role as MachineRole, Route, RouteChoice, RouteStep, Rule, SettingId,
    },
    updates::{Installed, UpdateState, UpdateStatus},
};
use serde_json::{Value, json};
use support::{Runtime, red_image, refused, summary};
use tempfile::TempDir;
use tokio::sync::oneshot;
use ui_appearance::Times;
use ui_chat::{chats::Chats, images::Message, rows::when, touch, view::SIZES};

struct Screen {
    runtime: Runtime,
    window: AnyWindowHandle,
    _look: TempDir,
}

impl Screen {
    fn new(width: Pixels, cx: &mut TestAppContext) -> Self {
        let (runtime, chats) = Runtime::new(cx);
        Self::open(runtime, chats, width, cx)
    }

    fn on_phone(cx: &mut TestAppContext) -> Self {
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            touch::init(MachineId::new("phone-id"), cx);
        });
        Self::new(px(360.), cx)
    }

    /// Returns whether the window took the back gesture, and did not leave it to Android.
    fn go_back(&self, cx: &mut TestAppContext) -> bool {
        let back = |phase| BackGestureEvent {
            phase,
            ..BackGestureEvent::default()
        };
        self.act(cx, |window, cx| {
            let started = window.dispatch_event(
                PlatformInput::BackGesture(back(BackGesturePhase::Started)),
                cx,
            );
            if started.default_prevented {
                let committed = back(BackGesturePhase::Committed);
                window.dispatch_event(PlatformInput::BackGesture(committed), cx);
            }

            started.default_prevented
        })
    }

    fn open(
        runtime: Runtime,
        chats: Entity<Chats>,
        width: Pixels,
        cx: &mut TestAppContext,
    ) -> Self {
        Self::with_settings(runtime, chats, "/nowhere/runtime_app".into(), width, cx)
    }

    fn with_settings(
        runtime: Runtime,
        chats: Entity<Chats>,
        settings: PathBuf,
        width: Pixels,
        cx: &mut TestAppContext,
    ) -> Self {
        let now = Rc::new(ZonedDateTime::now);
        Self::with_clock(runtime, chats, settings, now, width, cx)
    }

    fn with_clock(
        runtime: Runtime,
        chats: Entity<Chats>,
        settings: PathBuf,
        now: Rc<dyn Fn() -> ZonedDateTime>,
        width: Pixels,
        cx: &mut TestAppContext,
    ) -> Self {
        let look = tempfile::tempdir().unwrap();
        let file = look.path().join("appearance.json");
        cx.update(gpui_kit::init);
        cx.update(|cx| ui_appearance::init(file, SIZES, cx));
        cx.update(window::init);
        let window = cx.open_window(size(width, px(720.)), |window, cx| {
            let view = cx.new(|cx| ChatsWindow::new(chats, settings, now, "1.0.0", window, cx));
            Root::new(view, window, cx)
        });
        Self {
            runtime,
            window: window.into(),
            _look: look,
        }
    }

    /// Does something, and draws the window once everything has settled.
    fn act<R>(&self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        cx.run_until_parked();
        let result = cx.update_window(self.window, |_, window, cx| {
            window.render_frame(cx);
            act(window, cx)
        });
        cx.run_until_parked();
        result.unwrap()
    }

    fn sees(&self, label: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| !window.find_all_by_label(label).is_empty())
    }

    /// Moves to it with the Tab key.
    fn tab_to(&self, label: &str, cx: &mut TestAppContext) {
        for _ in 0..40 {
            let is_there = self.act(cx, |window, cx| {
                let there = window.find_by_label(label).focused() == Some(true);
                if !there {
                    window.press("tab", cx);
                }

                there
            });
            if is_there {
                return;
            }
        }

        panic!("Tab does not reach {label}");
    }

    fn click(&self, label: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            window.drag(place, place, cx);
        });
    }

    fn paste(&self, image: Image, cx: &mut TestAppContext) {
        cx.write_to_clipboard(ClipboardItem {
            entries: vec![ClipboardEntry::Image(image)],
        });
        self.act(cx, |window, cx| window.press("secondary-v", cx));
    }

    fn paste_text(&self, text: &str, cx: &mut TestAppContext) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        self.act(cx, |window, cx| window.press("secondary-v", cx));
    }

    /// Connects, and answers with these agents.
    fn offer(&mut self, harnesses: Vec<HarnessSummary>, cx: &mut TestAppContext) {
        self.runtime.updates.send(Update::Connected).unwrap();
        cx.run_until_parked();
        let _list = self.runtime.asked();
        let (_, answer) = self.runtime.asked();
        answer.send(Ok(Reply::Harnesses(harnesses))).unwrap();
        self.runtime.show_network(cx);
    }

    /// Simulates the person moving to another window.
    fn deactivate(&self, cx: &mut TestAppContext) {
        let mut window = VisualTestContext::from_window(self.window, cx);
        window.deactivate_window();
    }

    fn lose(&self, reason: &str, remedy: Option<Remedy>) {
        let reason = reason.to_owned();
        let lost = Update::Disconnected(Lost { reason, remedy });
        self.runtime.updates.send(lost).unwrap();
    }

    fn receive(&self, message: FromServer) {
        self.runtime.updates.send(Update::Message(message)).unwrap();
    }
}

fn permission(chat: ChatId) -> FromServer {
    acp(
        chat,
        AcpSide::Runtime,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "session/request_permission",
            "params": { "sessionId": "s", "title": "Run the tests", "options": [
                { "optionId": "yes", "name": "Allow", "kind": "allow_once" },
                { "optionId": "no", "name": "Reject", "kind": "reject_once" }
            ] }
        }),
    )
}

fn acp(chat: ChatId, from: AcpSide, message: Value) -> FromServer {
    let event = Event::from(AcpMessage {
        from,
        message: RawJson::of(&message).unwrap(),
    });
    entries(chat, 4, vec![event])
}

/// These events, after entries that show nothing.
fn entries(chat: ChatId, first: u64, events: Vec<Event>) -> FromServer {
    let before = (1..first).map(|position| Entry {
        position: Position(position),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: "of_a_later_version".to_owned(),
        data: RawJson::of(&json!({})).unwrap(),
    });
    FromServer::Entries {
        chat,
        entries: before.chain(log(first, events)).collect(),
    }
}

fn log(first: u64, events: Vec<Event>) -> Vec<Entry> {
    let entries = (first..).zip(events).map(|(position, event)| Entry {
        position: Position(position),
        term: Term::FIRST,
        at: Timestamp(0),
        kind: event.kind().to_owned(),
        data: event.data().unwrap(),
    });
    entries.collect()
}

fn starting() -> Event {
    let starting = AgentStarting {
        machine: None,
        account: None,
        moved: None,
        harness: HarnessId::new("claude"),
        model: None,
        folder: "/work".to_owned(),
        sandboxed: false,
    };
    starting.into()
}

#[gpui_kit::test]
fn a_message_shows_at_once_while_the_disk_does_not_finish(cx: &mut TestAppContext) {
    let unsent = tempfile::tempdir().unwrap();
    let (runtime, chats, _never_saved) = Runtime::with_slow_disk(unsent, cx);
    let mut screen = Screen::open(runtime, chats, px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);

    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });

    assert!(screen.sees("You: Hello", cx));
    let left = screen.act(cx, |window, _| {
        let field = window.find_by_label("Message");
        field.value().map(ToOwned::to_owned)
    });
    assert_eq!(left.unwrap_or_default(), "");
    assert!(matches!(screen.runtime.asked().0, Command::StartChat(_)));
}

#[gpui_kit::test]
fn the_window_tells_the_server_which_chat_it_has_in_front(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let activate = |screen: &mut Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.activate_window());

        screen.runtime.notifications()
    };

    let told = activate(&mut screen, cx);
    assert!(
        matches!(told[..], [Notification::InFront { chat: Some(_) }]),
        "{told:?}"
    );

    screen.deactivate(cx);
    assert_eq!(screen.runtime.notifications(), [Notification::NotInFront]);

    let again = activate(&mut screen, cx);
    assert!(
        matches!(again[..], [Notification::InFront { chat: Some(_) }]),
        "{again:?}"
    );

    screen.lose("The server was stopped", None);
    cx.run_until_parked();
    screen.runtime.updates.send(Update::Connected).unwrap();
    cx.run_until_parked();
    let back = screen.runtime.notifications();
    assert!(
        matches!(back[..], [Notification::InFront { chat: Some(_) }]),
        "{back:?}"
    );

    assert!(screen.runtime.notifications().is_empty());
}

#[gpui_kit::test]
fn enter_sends_the_message_and_empties_the_box(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);

    screen.act(cx, |window, cx| {
        window.input("Hello, José", cx);
        window.press("enter", cx);
    });

    assert!(screen.sees("You: Hello, José", cx));
    let left = screen.act(cx, |window, _| {
        window
            .find_by_label("Message")
            .value()
            .map(ToOwned::to_owned)
    });
    assert_eq!(left.unwrap_or_default(), "");
    assert!(matches!(screen.runtime.asked().0, Command::StartChat(_)));
}

/// Sends a message before Runtime has listed the routes.
fn send_early(screen: &mut Screen, cx: &mut TestAppContext) {
    describe_network(screen, &[routes().0]);
    screen.runtime.updates.send(Update::Connected).unwrap();
    cx.run_until_parked();
    let _list = screen.runtime.asked();
    let _agents = screen.runtime.asked();
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    assert!(screen.sees("Waiting for the list of routes", cx));
}

#[gpui_kit::test]
fn a_message_waits_for_the_list_of_routes(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    send_early(&mut screen, cx);

    screen.runtime.answer_all_about_network();

    assert!(screen.sees("You: Hello", cx));
    let Command::StartChat(start) = screen.runtime.asked().0 else {
        panic!("not a new chat");
    };
    assert_eq!(start.route, Some(routes().0));
}

#[gpui_kit::test]
fn a_waiting_message_that_is_changed_is_not_sent_until_enter(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    send_early(&mut screen, cx);

    screen.act(cx, |window, cx| window.input(" and more", cx));
    screen.runtime.answer_all_about_network();
    assert!(!screen.sees("You: Hello and more", cx));

    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.sees("You: Hello and more", cx));
}

/// Tells the app that the network changed, and returns where it wants to know
/// how its agents are.
fn network_changed(screen: &mut Screen, cx: &mut TestAppContext) -> oneshot::Sender<Answer> {
    screen.receive(FromServer::NetworkChanged);
    cx.run_until_parked();
    loop {
        let (command, answer) = screen.runtime.asked();
        if matches!(command, Command::ListHarnesses) {
            return answer;
        }
    }
}

#[gpui_kit::test]
fn a_code_block_can_be_copied(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.receive(acp(
        chat,
        AcpSide::Agent,
        json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "s", "update": {
                "sessionUpdate": "agent_message_chunk", "messageId": "m",
                "content": { "type": "text", "text": "Run\n```sh\ncargo test\n```\n" }
            } }
        }),
    ));

    screen.click("Copy code", cx);

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.unwrap().trim_end(), "cargo test");
}

#[gpui_kit::test]
fn a_draft_stays_with_its_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.runtime.connect(vec![summary("Older")], cx);

    screen.act(cx, |window, cx| window.input("Half a thought", cx));
    screen.click("Older", cx);
    let elsewhere = screen.act(cx, |window, _| {
        window
            .find_by_label("Message")
            .value()
            .map(ToOwned::to_owned)
    });
    screen.click("New chat", cx);
    let back = screen.act(cx, |window, _| {
        window
            .find_by_label("Message")
            .value()
            .map(ToOwned::to_owned)
    });

    assert_eq!(elsewhere.unwrap_or_default(), "");
    assert_eq!(back.as_deref(), Some("Half a thought"));
}

#[gpui_kit::test]
fn allowing_a_question_answers_the_agent(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    screen.receive(FromServer::StatusChanged {
        chat,
        status: Status::Waiting,
        waits_for: None,
        progress: None,
    });
    screen.receive(permission(chat));

    screen.click("Allow", cx);

    let (command, _answer) = screen.runtime.asked();
    let Command::AnswerAgent {
        request, result, ..
    } = command
    else {
        panic!("not an answer: {command:?}");
    };
    assert_eq!(request.position, Position(4));
    assert!(result.as_str().contains("\"yes\""));
    assert!(!screen.sees("Reject", cx));
}

/// Opens a chat whose agent asks for a permission with these options, each an ID,
/// a name and a kind.
fn asked_to_allow(options: &[(&str, &str, &str)], cx: &mut TestAppContext) -> Screen {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let status = Status::Waiting;
    screen.receive(FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    });
    screen.receive(asks_to_allow(chat, options));
    screen
}

fn asks_to_allow(chat: ChatId, options: &[(&str, &str, &str)]) -> FromServer {
    let options = options
        .iter()
        .map(|(id, name, kind)| json!({ "optionId": id, "name": name, "kind": kind }));
    let options: Vec<Value> = options.collect();
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "session/request_permission",
        "params": { "sessionId": "s", "title": "Create a note with Notes?", "options": options }
    });
    acp(chat, AcpSide::Runtime, request)
}

const FOR_A_TOOL: [(&str, &str, &str); 4] = [
    ("1", "Allow", "allow_once"),
    ("2", "Allow for this chat", "allow_always"),
    ("3", "Allow all of Notes in this chat", "allow_always"),
    ("4", "Deny", "reject_once"),
];

/// The agent got this option as its answer, and nothing else was asked.
fn assert_answered_with(screen: &mut Screen, option: &str, cx: &mut TestAppContext) {
    let (command, _answer) = screen.runtime.asked();
    let Command::AnswerAgent { result, .. } = command else {
        panic!("not an answer: {command:?}");
    };
    let result: Value = serde_json::from_str(result.as_str()).unwrap();
    assert_eq!(result["outcome"]["optionId"], option);
    assert!(screen.runtime.requests.try_recv().is_err());
    assert!(!screen.sees("More ways to allow", cx));
}

#[gpui_kit::test]
fn a_tool_is_allowed_once(cx: &mut TestAppContext) {
    let mut screen = asked_to_allow(&FOR_A_TOOL, cx);
    assert!(!screen.sees("Allow for this chat", cx));

    screen.click("Allow", cx);
    assert_answered_with(&mut screen, "1", cx);
}

#[gpui_kit::test]
fn a_tool_is_allowed_for_the_chat(cx: &mut TestAppContext) {
    let mut screen = asked_to_allow(&FOR_A_TOOL, cx);
    screen.click("More ways to allow", cx);
    screen.click("Allow for this chat", cx);
    assert_answered_with(&mut screen, "2", cx);
}

#[gpui_kit::test]
fn all_tools_of_a_server_are_allowed_with_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = asked_to_allow(&FOR_A_TOOL, cx);
    screen.tab_to("More ways to allow", cx);
    for key in ["enter", "down", "down", "enter"] {
        screen.act(cx, |window, cx| window.press(key, cx));
    }

    assert_answered_with(&mut screen, "3", cx);
    screen.act(cx, |window, cx| window.input("Hello", cx));
    let written = screen.act(cx, |window, _| {
        let field = window.find_by_label("Message");
        field.value().map(ToOwned::to_owned)
    });
    assert_eq!(written.as_deref(), Some("Hello"));
}

#[gpui_kit::test]
fn a_tool_is_denied_with_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = asked_to_allow(&FOR_A_TOOL, cx);
    screen.tab_to("Deny", cx);
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert_answered_with(&mut screen, "4", cx);
}

/// Opens a chat whose agent wants to call a tool with this.
fn asked_about_a_call(input: &Value, screen: Screen, cx: &mut TestAppContext) -> Screen {
    let question = json!({
        "sessionId": "s", "title": "Create an event with Calendar?",
        "subject": { "type": "tool_call", "toolCall": {
            "toolCallId": "a", "title": "create_event of Calendar", "rawInput": input
        } },
        "options": [
            { "optionId": "1", "name": "Allow", "kind": "allow_once" },
            { "optionId": "2", "name": "Deny", "kind": "reject_once" }
        ]
    });
    asked(&question, screen, cx)
}

/// Opens a chat whose agent asks this.
fn asked(question: &Value, mut screen: Screen, cx: &mut TestAppContext) -> Screen {
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    screen.receive(acp(
        chat,
        AcpSide::Runtime,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "session/request_permission",
            "params": question
        }),
    ));
    screen
}

#[gpui_kit::test]
fn a_call_shows_names_and_values_and_its_raw_text_on_request(cx: &mut TestAppContext) {
    let input = json!({ "start_time": "08:00", "place": { "room": 2 } });
    let screen = Screen::new(px(1120.), cx);
    let screen = asked_about_a_call(&input, screen, cx);
    assert!(screen.sees("Start time: 08:00", cx));
    assert!(screen.sees("Place: {\"room\":2}", cx));
    let raw = input.to_string();
    assert!(!screen.sees(&raw, cx));

    screen.tab_to("Allow", cx);
    for key in ["shift-tab", "enter"] {
        screen.act(cx, |window, cx| window.press(key, cx));
    }

    assert!(screen.sees(&raw, cx));

    screen.click("Raw details", cx);
    assert!(!screen.sees(&raw, cx));
}

#[gpui_kit::test]
fn a_screen_reader_gets_the_exact_name_and_input_of_a_call(cx: &mut TestAppContext) {
    let input = json!(["08:00", 2]);
    let screen = Screen::new(px(1120.), cx);
    let screen = asked_about_a_call(&input, screen, cx);
    for line in ["create_event of Calendar", "[\n  \"08:00\",\n  2\n]"] {
        assert!(screen.sees(line, cx), "{line}");
    }
}

#[gpui_kit::test]
fn a_screen_reader_gets_the_command_it_is_asked_about(cx: &mut TestAppContext) {
    let question = json!({
        "sessionId": "s", "title": "Run this command?",
        "description": "It removes the build folder",
        "subject": { "type": "command", "command": "rm -r build", "cwd": "/work" },
        "options": [{ "optionId": "1", "name": "Allow", "kind": "allow_once" }]
    });
    let screen = Screen::new(px(1120.), cx);
    let screen = asked(&question, screen, cx);
    for line in ["It removes the build folder", "rm -r build", "In /work"] {
        assert!(screen.sees(line, cx), "{line}");
    }
}

#[gpui_kit::test]
fn a_call_fits_a_phone_whatever_it_gets(cx: &mut TestAppContext) {
    let input = json!({
        "a_name_that_is_much_longer_than_its_column": "x".repeat(400),
        "note": "Bring flour\nAmount: 5"
    });
    let screen = Screen::on_phone(cx);
    let screen = asked_about_a_call(&input, screen, cx);
    screen.click("Raw details", cx);

    let long = format!(
        "A name that is much longer than its column: {}",
        "x".repeat(400)
    );
    for label in [&long, "Note: Bring flour\\n\nAmount: 5", &input.to_string()] {
        let place = screen.act(cx, |window, _| window.find_by_label(label).bounds());
        assert!(
            place.left() >= px(0.) && place.right() <= px(360.),
            "{place:?}"
        );
    }

    let lines = |label: &str, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            window.find_by_label(label).bounds().size.height
        })
    };
    assert!(lines(&long, cx) > lines("Note: Bring flour\\n\nAmount: 5", cx) * 3.);
}

#[gpui_kit::test]
fn without_other_answers_there_is_no_menu(cx: &mut TestAppContext) {
    let screen = asked_to_allow(&[FOR_A_TOOL[3], FOR_A_TOOL[0]], cx);
    assert!(!screen.sees("More ways to allow", cx));
    let left = |label: &str, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.find_by_label(label).bounds().left())
    };
    assert!(left("Allow", cx) < left("Deny", cx));
}

#[gpui_kit::test]
fn an_agent_keeps_the_names_of_its_own_options(cx: &mut TestAppContext) {
    let options = [
        ("never", "No, and never ask", "reject_always"),
        ("edits", "Yes, and accept edits", "allow_always"),
        ("no", "No, keep planning", "reject_once"),
        ("yes", "Yes, ask for each edit", "allow_once"),
        ("small", "Yes, small edits only", "allow_once"),
    ];
    let mut screen = asked_to_allow(&options, cx);
    assert!(screen.sees("Yes, ask for each edit", cx));
    assert!(screen.sees("No, keep planning", cx));
    assert!(!screen.sees("Yes, small edits only", cx));

    screen.click("More answers", cx);
    assert!(screen.sees("No, and never ask", cx));
    assert!(screen.sees("Yes, and accept edits", cx));
    screen.click("Yes, small edits only", cx);
    assert_answered_with(&mut screen, "small", cx);
}

#[gpui_kit::test]
fn an_agent_that_offers_no_single_permission_can_still_be_answered(cx: &mut TestAppContext) {
    let options = [
        ("always", "Always allow", "allow_always"),
        ("never", "Never allow", "reject_always"),
    ];
    let mut screen = asked_to_allow(&options, cx);
    screen.click("More answers", cx);
    screen.click("Never allow", cx);
    assert_answered_with(&mut screen, "never", cx);
}

#[gpui_kit::test]
fn a_form_is_sent_only_once_its_required_fields_are_filled_in(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    screen.receive(acp(
        chat,
        AcpSide::Agent,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "elicitation/create",
            "params": { "mode": "form", "sessionId": "s", "message": "Where should it run?",
                "requestedSchema": { "type": "object", "required": ["region"], "properties": {
                    "region": { "type": "string", "title": "Region", "enum": ["London", "Paris"] },
                    "contact": { "type": "string", "title": "Contact", "format": "email" }
                } } }
        }),
    ));

    screen.click("Submit", cx);
    assert!(screen.runtime.requests.try_recv().is_err());
    screen.click("Paris", cx);
    screen.click("Contact", cx);
    screen.act(cx, |window, cx| window.input("sam", cx));
    screen.click("Submit", cx);
    assert!(screen.runtime.requests.try_recv().is_err());
    screen.act(cx, |window, cx| window.input("@example.com", cx));
    screen.click("Submit", cx);

    let (command, _answer) = screen.runtime.asked();
    let Command::AnswerAgent { result, .. } = command else {
        panic!("not an answer: {command:?}");
    };
    let result: Value = result.read().unwrap();
    assert_eq!(result["action"], "accept");
    assert_eq!(
        result["content"],
        json!({ "region": "Paris", "contact": "sam@example.com" })
    );
    assert!(!screen.sees("Submit", cx));
}

#[gpui_kit::test]
fn a_link_that_a_browser_does_not_open_can_only_be_declined(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();

    screen.receive(acp(
        chat,
        AcpSide::Agent,
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "elicitation/create",
            "params": { "mode": "url", "sessionId": "s", "message": "Sign in",
                "elicitationId": "e", "url": "file:///etc/hosts" }
        }),
    ));

    assert!(screen.sees("Decline", cx));
    assert!(!screen.sees("Open link", cx));
}

#[gpui_kit::test]
fn a_lost_runtime_is_named_and_can_be_started(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let reason = "Mycelium Runtime is not running";
    screen.lose(reason, Some(Remedy::Start));

    assert!(screen.sees(reason, cx));
    screen.click("Start Runtime", cx);

    assert!(matches!(
        screen.runtime.requests.try_recv().unwrap(),
        Request::StartRuntime
    ));
    assert!(!screen.sees(reason, cx));
}

#[gpui_kit::test]
fn a_paused_chat_says_why_and_when_it_goes_on(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    let in_2100 = Timestamp(4_102_444_800_000);
    let paused = |until| {
        let paused = ChatPaused {
            until: Some(until),
            detail: "Every account has reached its limit".to_owned(),
            clone_failed: false,
        };
        vec![paused.into()]
    };
    let goes_on = |cx: &mut TestAppContext| {
        let when = cx.update(|cx| when(in_2100, &ZonedDateTime::now(), cx));
        format!("Every account has reached its limit. Runtime tries again {when}")
    };

    screen.receive(entries(chat, 1, paused(in_2100)));
    let status = |status| FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    };
    screen.receive(status(Status::Paused));
    assert!(screen.sees(&goes_on(cx), cx));
    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.times = Times::Absolute));
    assert!(screen.sees(&goes_on(cx), cx));

    screen.receive(entries(chat, 2, paused(Timestamp(0))));
    assert!(screen.sees("Every account has reached its limit", cx));

    screen.receive(status(Status::Working));
    assert!(!screen.sees("Every account has reached its limit", cx));
}

#[gpui_kit::test]
fn a_message_that_waits_says_what_for_until_it_starts(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    let reason = "This machine cannot reach the network's control plane";
    let status = |status, waits_for| FromServer::StatusChanged {
        chat,
        status,
        waits_for,
        progress: None,
    };

    screen.receive(status(Status::Idle, Some(reason.to_owned())));
    assert!(screen.sees(reason, cx));

    screen.receive(status(Status::Working, None));
    assert!(!screen.sees(reason, cx));
}

#[gpui_kit::test]
fn past_times_show_as_the_person_chose(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    let at = Timestamp(1_000_000_000_000);
    let outcome = TurnOutcome::OutOfUsage {
        resets_at: Some(at),
    };
    screen.receive(entries(
        chat,
        1,
        vec![
            TurnEnded {
                outcome,
                tokens: None,
            }
            .into(),
        ],
    ));
    let reset = |cx: &mut TestAppContext| {
        let when = cx.update(|cx| when(at, &ZonedDateTime::now(), cx));
        format!("Usage limit reached. It reset {when}")
    };
    assert!(screen.sees(&reset(cx), cx));

    cx.update(|cx| ui_appearance::change(cx, |chosen| chosen.times = Times::Absolute));
    assert!(screen.sees(&reset(cx), cx));
}

#[gpui_kit::test]
fn a_moved_chat_names_its_machine_and_the_files_left_behind(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let moved = ChatMoved {
        machine: MachineId::new("a-public-key"),
        folder: "/work".to_owned(),
        missing_files: vec!["video.mp4".to_owned(), "target/".to_owned()],
    };

    let orion = MachineSummary {
        machine: moved.machine.clone(),
        name: "Orion".to_owned(),
        is_this_machine: false,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
        updates: None,
    };

    screen.receive(entries(chat, 1, vec![moved.into()]));
    assert!(screen.sees("Moved to another machine without 2 files", cx));
    screen.runtime.machines = vec![orion];
    screen.receive(FromServer::NetworkChanged);
    screen.act(cx, |_, _| {});
    screen.runtime.answer_all_about_network();
    screen.click("Moved to Orion without 2 files", cx);

    assert!(screen.sees("video.mp4\ntarget/", cx));
}

fn moving(amount: Option<(u64, u64)>) -> Option<ChatProgress> {
    Some(ChatProgress {
        text: "Moving to orion".to_owned(),
        amount: amount.map(|(done, total)| ProgressAmount { done, total }),
        percent: None,
    })
}

/// What a screen reader is told about the only progress bar.
fn heard_of_bar(screen: &Screen, cx: &mut TestAppContext) -> Value {
    VisualTestContext::from_window(screen.window, cx).simulate_accessibility_activation();
    let tree = screen.act(cx, |window, _| window.debug_a11y_tree_json());
    let tree: Value = serde_json::from_str(&tree.unwrap()).unwrap();
    let nodes = tree["nodes"].as_object().unwrap().values();
    let mut bars = nodes.filter(|node| node["aria"]["role"] == "ProgressIndicator");
    let bar = bars.next().unwrap()["aria"].clone();
    assert!(bars.next().is_none());
    bar
}

#[gpui_kit::test]
fn a_moving_chat_shows_how_far_it_has_got_until_it_has_moved(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, false, cx).chat;
    let changed = |status, progress| FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress,
    };
    screen.receive(changed(Status::Working, None));
    assert!(screen.sees("Working", cx));

    let amount = (300_000_000, 1_200_000_000);
    screen.receive(changed(Status::Working, moving(Some(amount))));
    assert!(screen.sees("Moving to orion", cx));
    assert!(screen.sees("300 of 1,200 MB", cx));
    assert!(!screen.sees("Working", cx));
    let bar = heard_of_bar(&screen, cx);
    assert_eq!(bar["label"], "Moving to orion");
    assert_eq!(bar["numeric_value"], 25.);

    let small = (20_000, 340_500);
    screen.receive(changed(Status::Starting, moving(Some(small))));
    assert!(screen.sees("20 of 341 kB", cx));
    assert!(!screen.sees("Starting", cx));

    let moved = ChatMoved {
        machine: MachineId::new("a-public-key"),
        folder: "/work".to_owned(),
        missing_files: Vec::new(),
    };
    screen.receive(entries(chat, 1, vec![moved.into()]));
    screen.receive(changed(Status::Working, None));
    assert!(!screen.sees("Moving to orion", cx));
    assert!(screen.sees("Working", cx));
}

#[gpui_kit::test]
fn a_paused_chat_that_moves_shows_only_its_progress(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, false, cx).chat;
    let detail = "The machine went offline";
    let paused = ChatPaused {
        until: None,
        detail: detail.to_owned(),
        clone_failed: false,
    };
    screen.receive(entries(chat, 1, vec![paused.into()]));
    let changed = |progress| FromServer::StatusChanged {
        chat,
        status: Status::Paused,
        waits_for: None,
        progress,
    };
    screen.receive(changed(None));
    assert!(screen.sees(detail, cx));

    screen.receive(changed(moving(None)));

    assert!(screen.sees("Moving to orion", cx));
    assert!(!screen.sees(detail, cx));
}

/// Where the filled part of the bar begins and how wide it is.
fn filled(screen: &Screen, cx: &mut TestAppContext) -> (f32, f32) {
    screen.act(cx, |window, cx| {
        window.refresh();
        window.render_frame(cx);
        let line = window.find("progress-line").bounds();
        let line = line.scale(window.scale_factor());
        let accent = ui_appearance::palette(cx).accent;
        let quads = window.painted_quads().into_iter();
        let mut filled = quads.filter(|quad| {
            let is_in_line = line.contains(&quad.bounds.center());
            is_in_line && quad.background.as_solid() == Some(accent)
        });
        let bounds = filled.next().unwrap().bounds;
        (bounds.origin.x.as_f32(), bounds.size.width.as_f32())
    })
}

#[gpui_kit::test]
fn a_bar_without_an_amount_moves_unless_motion_is_reduced(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, false, cx).chat;
    screen.receive(FromServer::StatusChanged {
        chat,
        status: Status::Working,
        waits_for: None,
        progress: moving(None),
    });
    assert_eq!(heard_of_bar(&screen, cx)["numeric_value"], Value::Null);
    let draw_twice = |cx: &mut TestAppContext| {
        cx.executor().advance_clock(Duration::from_millis(300));
        let first = filled(&screen, cx);
        cx.executor().advance_clock(Duration::from_millis(300));
        (first, filled(&screen, cx))
    };

    let (first, later) = draw_twice(cx);
    assert_ne!(first, later);

    cx.update(|cx| cx.set_reduce_motion(true));
    let (first, later) = draw_twice(cx);
    assert_eq!(first, later);
}

#[gpui_kit::test]
fn the_bar_of_a_moving_chat_is_as_wide_as_a_phone(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(360.), cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    screen.click("Chats", cx);
    screen.click("Older", cx);
    let (command, answer) = screen.runtime.asked();
    let Command::Follow { chat, .. } = command else {
        panic!("not following: {command:?}");
    };
    answer
        .send(Ok(Reply::Following {
            newest: None,
            status: Status::Working,
            progress: None,
            context: None,
        }))
        .unwrap();
    let mut progress = moving(Some((49_999_000_000, 50_000_000_000)));
    progress.as_mut().unwrap().text = "Moving to the machine in the workshop".to_owned();
    screen.receive(FromServer::StatusChanged {
        chat,
        status: Status::Working,
        waits_for: None,
        progress,
    });
    let line = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.find("progress-line").bounds())
    };

    assert_eq!(line(&screen, cx).size.width, px(336.));
    let amount = screen.act(cx, |window, _| {
        window.find_by_label("49,999 of 50,000 MB").bounds()
    });
    assert_eq!(amount.right(), px(348.));
    assert!(amount.left() > px(12.));

    cx.simulate_window_resize(screen.window, size(px(1120.), px(720.)));
    assert_eq!(line(&screen, cx).size.width, px(340.));
}

#[gpui_kit::test]
fn a_clone_shows_how_far_it_is_in_percent(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, false, cx).chat;

    screen.receive(FromServer::StatusChanged {
        chat,
        status: Status::Working,
        waits_for: None,
        progress: Some(ChatProgress {
            text: "Cloning studio/harbour".to_owned(),
            amount: None,
            percent: Some(45),
        }),
    });

    assert!(screen.sees("Cloning studio/harbour", cx));
    assert!(screen.sees("45%", cx));
    assert_eq!(heard_of_bar(&screen, cx)["numeric_value"], 45.);
}

#[gpui_kit::test]
fn a_moving_chat_that_is_opened_again_shows_its_progress(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    screen.click("Older", cx);
    let (_, answer) = screen.runtime.asked();

    answer
        .send(Ok(Reply::Following {
            newest: None,
            status: Status::Working,
            progress: moving(Some((340_000_000, 1_200_000_000))),
            context: None,
        }))
        .unwrap();

    assert!(screen.sees("Moving to orion", cx));
    assert!(screen.sees("340 of 1,200 MB", cx));
}

#[gpui_kit::test]
fn a_message_to_a_moving_chat_looks_sent_and_can_be_taken_back(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let queued = queue_look(&mut screen, cx);
    assert!(screen.sees("Waiting for its turn", cx));

    screen.receive(FromServer::StatusChanged {
        chat: queued.0,
        status: Status::Working,
        waits_for: None,
        progress: moving(None),
    });

    assert!(!screen.sees("Waiting for its turn", cx));
    take_back(&mut screen, queued, "Take back", cx);
}

#[gpui_kit::test]
fn the_summary_of_a_shortened_chat_opens_by_keyboard_and_by_pointer(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let written = SummaryWritten {
        text: "We counted herons.".to_owned(),
        reason: Some(MoveReason::Compaction),
    };
    screen.receive(entries(chat, 1, vec![written.into()]));
    let line = "Chat shortened. View summary";
    assert!(screen.sees(line, cx));
    assert!(!screen.sees("We counted herons.", cx));

    screen.act(cx, |window, cx| window.press("shift-tab", cx));
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.sees("We counted herons.", cx));

    screen.click(line, cx);
    assert!(!screen.sees("We counted herons.", cx));
}

#[gpui_kit::test]
fn a_chat_that_could_not_be_shortened_says_why(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let failed = ChatNotShortened {
        detail: "the summary request timed out or was stopped".to_owned(),
    };

    screen.receive(entries(chat, 1, vec![failed.into()]));

    let text = "Couldn’t shorten this chat because the summary request timed out or was stopped.";
    assert!(screen.sees(text, cx));
    assert!(!screen.sees("Chat shortened. View summary", cx));
}

#[gpui_kit::test]
fn a_message_the_agent_refused_can_be_sent_again(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let refused = PromptId::generate();
    let content = RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap();
    let queued = PromptQueued {
        prompt: refused,
        content: content.clone(),
    };
    let withdrawn = PromptWithdrawn {
        prompt: refused,
        by: WithdrawnBy::Agent,
    };
    screen.receive(entries(chat, 1, vec![queued.into(), withdrawn.into()]));

    screen.click("Send again", cx);

    let (command, _answer) = screen.runtime.asked();
    let Command::SendPrompt {
        prompt,
        content: sent,
        ..
    } = command
    else {
        panic!("not a message: {command:?}");
    };
    assert_eq!(sent, content);
    assert_ne!(prompt, refused);
    assert!(!screen.sees("Send again", cx));

    screen.runtime.updates.send(Update::Connecting).unwrap();
    screen.click("Discard", cx);
    assert!(screen.sees("Send again", cx));
}

#[gpui_kit::test]
fn an_older_runtime_can_be_restarted(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.lose("Older", Some(Remedy::Restart));

    assert!(!screen.sees("Start Runtime", cx));
    screen.click("Restart Runtime", cx);

    assert!(matches!(
        screen.runtime.requests.try_recv().unwrap(),
        Request::RestartRuntime
    ));
}

/// Presses the button with this label by keyboard, and types on.
fn press_and_write(screen: &Screen, label: &str, cx: &mut TestAppContext) -> Option<String> {
    screen.tab_to(label, cx);
    screen.act(cx, |window, cx| window.press("enter", cx));
    screen.act(cx, |window, cx| window.input("Hello", cx));
    screen.act(cx, |window, _| {
        let field = window.find_by_label("Message");
        field.value().map(ToOwned::to_owned)
    })
}

#[gpui_kit::test]
fn the_keyboard_writes_a_message_after_restarting_runtime(cx: &mut TestAppContext) {
    let screen = Screen::new(px(1120.), cx);
    screen.lose("Older", Some(Remedy::Restart));

    let written = press_and_write(&screen, "Restart Runtime", cx);

    assert!(!screen.sees("Restart Runtime", cx));
    assert_eq!(written.as_deref(), Some("Hello"));
}

#[gpui_kit::test]
fn the_keyboard_writes_a_message_after_answering_a_question(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.receive(FromServer::StatusChanged {
        chat,
        status: Status::Waiting,
        waits_for: None,
        progress: None,
    });
    screen.receive(permission(chat));

    let written = press_and_write(&screen, "Allow", cx);

    assert!(!screen.sees("Allow", cx));
    assert_eq!(written.as_deref(), Some("Hello"));
}

#[gpui_kit::test]
fn another_runtime_can_be_used_and_be_restarted(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    let other = Update::OtherServer(Lost {
        reason: "Different".to_owned(),
        remedy: Some(Remedy::Restart),
    });
    screen.runtime.updates.send(other).unwrap();

    assert!(screen.sees("Different", cx));
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    assert!(matches!(screen.runtime.asked().0, Command::StartChat(_)));
    while screen.runtime.requests.try_recv().is_ok() {}

    screen.click("Restart Runtime", cx);
    assert!(matches!(
        screen.runtime.requests.try_recv().unwrap(),
        Request::RestartRuntime
    ));
    assert!(!screen.sees("Different", cx));
}

#[gpui_kit::test]
fn a_newer_runtime_is_left_alone(cx: &mut TestAppContext) {
    let screen = Screen::new(px(1120.), cx);
    screen.lose("Newer", None);

    assert!(screen.sees("Newer", cx));
    assert!(!screen.sees("Start Runtime", cx));
    assert!(!screen.sees("Restart Runtime", cx));
}

fn claude(account: Option<AccountId>, state: HarnessState) -> HarnessSummary {
    HarnessSummary {
        harness: HarnessId::new("claude"),
        account,
        sandboxed: false,
        name: "Claude Code".to_owned(),
        state,
        takes_images: true,
        models: Vec::new(),
    }
}

fn signed_out() -> HarnessState {
    HarnessState::SignedOut {
        command: "claude login".to_owned(),
    }
}

const SIGNED_OUT: &str = "Claude Code is signed out";

#[gpui_kit::test]
fn a_narrow_window_shows_the_list_or_the_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(420.), cx);
    screen.runtime.connect(vec![summary("Older")], cx);

    assert!(!screen.sees("New chat", cx) || screen.sees("Message", cx));
    screen.click("Chats", cx);
    assert!(!screen.sees("Message", cx));
    screen.click("Older", cx);

    assert!(screen.sees("Message", cx));
}

#[gpui_kit::test]
fn a_long_title_leaves_the_menu_of_the_chat_in_the_window(cx: &mut TestAppContext) {
    let title = "Retry failed webhooks with a growing delay and tell their sender ".repeat(5);
    let title = title.trim();
    let mut screen = Screen::new(px(360.), cx);
    screen.runtime.connect(vec![summary(title)], cx);
    screen.click("Chats", cx);
    screen.click(title, cx);

    for width in [px(360.), px(1280.)] {
        cx.simulate_window_resize(screen.window, size(width, px(720.)));
        let menu = screen.act(cx, |window, _| {
            window.find_by_label("More for this chat").bounds()
        });
        assert!(menu.size.width > px(0.));
        assert!(menu.right() <= width, "{menu:?} at {width:?}");
    }
}

#[gpui_kit::test]
fn a_message_is_sent_again_once_its_agent_is_signed_in(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    let prompt = PromptId::generate();
    let content = RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap();
    let queued = PromptQueued {
        prompt,
        content: content.clone(),
    };
    let exited = AgentExited {
        cause: ExitCause::SignedOut,
        detail: "Authentication required".to_owned(),
    };

    let failed = vec![queued.into(), starting(), exited.into()];
    screen.receive(entries(chat, 1, failed));
    cx.run_until_parked();
    let (command, agents) = screen.runtime.asked();
    assert!(matches!(command, Command::ListHarnesses));
    let offered = vec![claude(None, signed_out())];
    agents.send(Ok(Reply::Harnesses(offered))).unwrap();
    assert!(screen.sees(SIGNED_OUT, cx));

    let agents = network_changed(&mut screen, cx);
    let offered = vec![claude(None, HarnessState::Ready)];
    agents.send(Ok(Reply::Harnesses(offered))).unwrap();
    assert!(!screen.sees(SIGNED_OUT, cx));
    screen.click("Send again", cx);

    let (command, _answer) = screen.runtime.asked();
    let sent = Command::SendPrompt {
        chat,
        prompt,
        content,
    };
    assert_eq!(command, sent);
    assert!(!screen.sees("Send again", cx));
    screen.receive(entries(chat, 4, vec![starting()]));
    assert!(!screen.sees(SIGNED_OUT, cx));
}

/// Connects, in the network of `set_network`.
fn in_network(screen: &mut Screen, no_group_routes: &[RouteId], cx: &mut TestAppContext) {
    screen.offer(vec![claude(None, HarnessState::Ready)], cx);
    set_network(screen, no_group_routes, cx);
}

/// Puts this machine in a network, with a route for No Group and one that only
/// the group Studio may use.
fn set_network(screen: &mut Screen, no_group_routes: &[RouteId], cx: &mut TestAppContext) {
    describe_network(screen, no_group_routes);
    change_network(screen, cx);
    screen.runtime.answer_all_about_network();
    cx.run_until_parked();
}

/// Has the app read the network again.
fn change_network(screen: &mut Screen, cx: &mut TestAppContext) {
    screen.receive(FromServer::NetworkChanged);
    cx.run_until_parked();
    screen.runtime.answer_all_about_network();
    cx.run_until_parked();
}

fn describe_network(screen: &mut Screen, no_group_routes: &[RouteId]) {
    let (everyday, heavy) = routes();
    let account = AccountId::generate();
    let route = |name: &str, models: &[&str]| Route {
        name: name.to_owned(),
        steps: models
            .iter()
            .map(|model| RouteStep {
                choices: vec![RouteChoice {
                    harness: HarnessId::new("claude"),
                    model: ModelId::new(*model),
                    account,
                    effort: None,
                }],
            })
            .collect(),
    };
    let group = |name: &str, routes: &[RouteId]| Group {
        name: name.to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: BTreeSet::new(),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: routes.iter().copied().collect(),
        default_route: routes.first().copied(),
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    };
    let everyday_route = route("Everyday", &["small", "large"]);
    screen.runtime.settings = vec![
        (
            SettingId::Route(everyday),
            RawJson::of(&everyday_route).unwrap(),
        ),
        (
            SettingId::Route(heavy),
            RawJson::of(&route("Heavy work", &["large"])).unwrap(),
        ),
        (
            SettingId::Group(None),
            RawJson::of(&group("No Group", no_group_routes)).unwrap(),
        ),
        (
            SettingId::Group(Some(studio())),
            RawJson::of(&group("Studio", &[heavy])).unwrap(),
        ),
    ];
    screen.runtime.models = vec![OfferedModel {
        model: ModelId::new("large"),
        name: "Large".to_owned(),
        context_tokens: None,
        input_price: None,
        output_price: None,
        can_use_tools: None,
        efforts: Vec::new(),
        is_unconfirmed: false,
    }];
    screen.runtime.machines = vec![MachineSummary {
        machine: MachineId::new("atlas-id"),
        name: "atlas".to_owned(),
        is_this_machine: true,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: Default::default(),
        updates: None,
    }];
}

fn studio() -> GroupId {
    serde_json::from_value(json!("00000000-0000-7000-8000-000000000001")).unwrap()
}

fn routes() -> (RouteId, RouteId) {
    let id = |last: u32| {
        let id = json!(format!("00000000-0000-7000-8000-00000000000{last}"));
        serde_json::from_value(id).unwrap()
    };
    (id(2), id(3))
}

/// The one Git server that chats of No Group may clone from.
fn git_tools() -> (SettingId, RawJson) {
    let tool = GitTool {
        forge: Forge::GitHub,
        address: "https://github.com".to_owned(),
        ssh_addresses: BTreeSet::new(),
        rules: BTreeMap::new(),
        no_group_rules: GitRules {
            fetch: Rule::Allow,
            push: PushRule::Deny,
            delete: Rule::Deny,
        },
    };
    let tools = GitTools(BTreeMap::from([(GitToolId::generate(), tool)]));
    let setting = RawJson::of(&tools).unwrap();
    (SettingId::Named(GIT_TOOLS.to_owned()), setting)
}

/// Sends a message, and returns how the app starts the chat.
fn start(screen: &mut Screen, cx: &mut TestAppContext) -> StartChat {
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let Command::StartChat(start) = screen.runtime.asked().0 else {
        panic!("not a new chat");
    };
    start
}

#[gpui_kit::test]
fn a_new_chat_takes_the_default_route_of_its_group(cx: &mut TestAppContext) {
    let (everyday, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[everyday], cx);
    assert!(screen.sees("Route: Everyday", cx));

    screen.click("Group: No Group", cx);
    screen.click("Studio", cx);
    assert!(screen.sees("Route: Heavy work", cx));

    let start = start(&mut screen, cx);
    assert_eq!(start.group, Some(studio()));
    assert_eq!((start.route, start.agent), (Some(heavy), None));
}

#[gpui_kit::test]
fn a_new_chat_can_be_limited_to_one_model_of_its_route(cx: &mut TestAppContext) {
    let (everyday, _) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[everyday], cx);

    screen.click("Route: Everyday", cx);
    screen.click("Everyday: small", cx);
    screen.click("Large, Claude Code", cx);
    assert!(screen.sees("Route: Everyday, Large", cx));

    let start = start(&mut screen, cx);
    let model = Some(ModelId::new("large"));
    assert_eq!(
        (start.route, start.agent.unwrap().model),
        (Some(everyday), model)
    );
}

/// The text in the message box.
fn draft(screen: &Screen, cx: &mut TestAppContext) -> String {
    let draft = screen.act(cx, |window, _| {
        let field = window.find_by_label("Message");
        field.value().map(ToOwned::to_owned)
    });
    draft.unwrap_or_default()
}

#[gpui_kit::test]
fn a_message_is_kept_until_there_is_a_route(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.runtime.connect(Vec::new(), cx);
    assert!(screen.sees("There are no routes yet", cx));

    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let is_pointed_at = screen.act(cx, |window, _| {
        window.find_by_label("Set up routes").focused()
    });
    assert_eq!(is_pointed_at, Some(true));
    assert!(screen.runtime.requests.try_recv().is_err());

    set_network(&mut screen, &[routes().0], cx);
    assert!(!screen.sees("There are no routes yet", cx));
    assert!(screen.sees("Route: Everyday", cx));
    assert!(!screen.sees("You: Hello", cx));
    assert_eq!(draft(&screen, cx), "Hello");
    screen.click("Send", cx);
    assert!(screen.sees("You: Hello", cx));
}

#[gpui_kit::test]
fn a_group_without_routes_says_so(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[], cx);
    assert!(screen.sees("No Group has no routes yet", cx));

    screen.click("Group: No Group", cx);
    screen.click("Studio", cx);

    assert!(!screen.sees("Set up routes", cx));
    assert!(screen.sees("Route: Heavy work", cx));
}

#[gpui_kit::test]
fn a_held_message_is_not_sent_to_another_group_when_its_group_goes(cx: &mut TestAppContext) {
    let (everyday, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[everyday], cx);
    screen.click("Group: No Group", cx);
    screen.click("Studio", cx);
    for gone in [SettingId::Route(heavy), SettingId::Group(Some(studio()))] {
        screen.runtime.settings.retain(|(id, _)| *id != gone);
        screen.receive(FromServer::NetworkChanged);
        cx.run_until_parked();
        screen.runtime.answer_all_about_network();
        screen.act(cx, |window, cx| {
            if gone == SettingId::Route(heavy) {
                window.input("Hello", cx);
                window.press("enter", cx);
            }
        });
    }

    assert!(!screen.sees("You: Hello", cx));
    assert!(screen.sees("Route: Everyday", cx));
}

/// Opens a chat that was started when there were no routes.
fn open_without_route(screen: &mut Screen, cx: &mut TestAppContext) -> ChatId {
    let older = summary("Older");
    let chat = older.chat;
    let agent = AgentChoice {
        harness: HarnessId::new("claude"),
        model: None,
    };
    let created = ChatCreated {
        group: None,
        folder: older.folder.clone(),
        tags: BTreeSet::new(),
        route: None,
        agent: Some(agent),
        limits: Default::default(),
    };
    let content = RawJson::of(&json!([{ "type": "text", "text": "Earlier" }])).unwrap();
    let prompt = PromptId::generate();
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { .. }));
    let log = vec![created.into(), PromptQueued { prompt, content }.into()];
    screen.receive(entries(chat, 1, log));
    chat
}

#[gpui_kit::test]
fn a_chat_without_a_route_gets_one_before_its_next_message(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_without_route(&mut screen, cx);
    assert!(screen.sees("You: Earlier", cx));
    assert!(screen.sees("There are no routes yet", cx));
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    assert!(screen.runtime.requests.try_recv().is_err());
    assert_eq!(draft(&screen, cx), "Hello");

    describe_network(&mut screen, &[routes().0]);
    for (id, value) in &mut screen.runtime.settings {
        if *id == SettingId::Group(None) {
            let mut group: Group = value.read().unwrap();
            group.default_route = None;
            *value = RawJson::of(&group).unwrap();
        }
    }
    change_network(&mut screen, cx);
    screen.runtime.answer_all_about_network();
    assert!(!screen.sees("There are no routes yet", cx));
    screen.click("Send", cx);
    assert!(screen.sees("Choose a route to send this message", cx));
    assert!(screen.runtime.requests.try_recv().is_err());

    screen.click("Route: Choose a route", cx);
    screen.click("Everyday: small", cx);
    screen.click("First available", cx);
    let (expected, _) = set_route(chat, routes().0, None);
    let (command, _route_answer) = screen.runtime.asked();
    assert_eq!(command, expected);
    let (command, _answer) = screen.runtime.asked();
    assert!(matches!(command, Command::SendPrompt { chat: to, .. } if to == chat));
    assert!(screen.runtime.requests.try_recv().is_err());
    assert!(screen.sees("You: Hello", cx));
}

#[gpui_kit::test]
fn an_open_chat_names_its_route_and_model(cx: &mut TestAppContext) {
    let (everyday, _) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[everyday], cx);
    let start = start(&mut screen, cx);
    let created = ChatCreated {
        group: None,
        folder: start.folder,
        tags: start.tags,
        route: Some(everyday),
        agent: None,
        limits: Default::default(),
    };
    let settings = screen.runtime.settings[0].1.read::<Route>().unwrap();
    let choice = settings.steps[1].choices[0].clone();
    let starting = AgentStarting {
        machine: None,
        account: Some(choice.account),
        harness: choice.harness,
        model: Some(choice.model),
        folder: "/work".to_owned(),
        moved: None,
        sandboxed: true,
    };
    let log = vec![created.into(), starting.into()];
    screen.receive(entries(start.chat, 1, log));

    assert!(screen.sees("Everyday, Large", cx));
}

/// Opens a chat that last ran on the route Everyday and may also use Heavy work.
fn open_with_routes(screen: &mut Screen, cx: &mut TestAppContext) -> ChatId {
    let (everyday, heavy) = routes();
    in_network(screen, &[everyday, heavy], cx);
    let older = summary("Older");
    let chat = older.chat;
    let created = ChatCreated {
        group: None,
        folder: older.folder.clone(),
        tags: BTreeSet::new(),
        route: None,
        agent: None,
        limits: Default::default(),
    };
    screen.receive(FromServer::ChatChanged(older));
    screen.click("Older, No Group", cx);
    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { .. }));
    screen.receive(entries(chat, 1, vec![created.into(), starting()]));
    chat
}

fn set_route(chat: ChatId, route: RouteId, model: Option<&str>) -> (Command, Event) {
    let agent = model.map(|model| AgentChoice {
        harness: HarnessId::new("claude"),
        model: Some(ModelId::new(model)),
    });
    let changed = RouteChanged {
        route: Some(route),
        agent: agent.clone(),
    };
    let route = Some(route);
    (Command::SetRoute { chat, route, agent }, changed.into())
}

#[gpui_kit::test]
fn an_idle_chat_goes_on_with_the_route_that_is_chosen(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    assert!(!screen.sees("Group: No Group", cx));

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("First available", cx);
    assert!(screen.sees("Route: Heavy work", cx));
    let (expected, changed) = set_route(chat, heavy, None);
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, expected);

    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.sees("Route: Heavy work", cx));
    screen.receive(entries(chat, 3, vec![changed]));
    assert!(screen.sees("Route: Heavy work", cx));
    assert!(screen.sees("Everyday", cx));
    screen.receive(entries(chat, 4, vec![starting()]));
    assert!(screen.sees("Heavy work", cx));
    assert!(!screen.sees("Everyday", cx));

    let (_, changed_elsewhere) = set_route(chat, routes().0, None);
    screen.receive(entries(chat, 5, vec![changed_elsewhere]));
    assert!(screen.sees("Route: Everyday", cx));
}

#[gpui_kit::test]
fn a_running_turn_goes_on_when_another_route_is_chosen(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    let prompt = PromptId::generate();
    let content = RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap();
    let accepted = PromptAccepted {
        prompt,
        message_id: "1".to_owned(),
    };
    let turn = vec![PromptQueued { prompt, content }.into(), accepted.into()];
    screen.receive(entries(chat, 3, turn));
    let status = Status::Working;
    screen.receive(FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    });

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("Large, Claude Code", cx);
    let (expected, changed) = set_route(chat, heavy, Some("large"));
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, expected);
    answer.send(Ok(Reply::Done)).unwrap();
    screen.receive(entries(chat, 5, vec![changed]));

    assert!(screen.sees("Route: Heavy work, Large", cx));
    assert!(screen.sees("Everyday", cx));
    assert!(screen.sees("Stop", cx));
    assert!(screen.runtime.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn a_refused_route_says_why_and_leaves_the_old_one(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    let paused = ChatPaused {
        until: None,
        detail: "Every account has reached its limit".to_owned(),
        clone_failed: false,
    };
    screen.receive(entries(chat, 3, vec![paused.into()]));
    let status = |status| FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    };
    screen.receive(status(Status::Paused));

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("First available", cx);
    let (expected, changed) = set_route(chat, heavy, None);
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, expected);
    answer.send(refused("The group may not use it")).unwrap();
    assert!(screen.sees("Route: Everyday", cx));
    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, expected);
    answer.send(Ok(Reply::Done)).unwrap();
    screen.receive(entries(chat, 4, vec![changed, starting()]));
    screen.receive(status(Status::Working));
    assert!(screen.sees("Route: Heavy work", cx));
    assert!(!screen.sees("Every account has reached its limit", cx));
}

#[gpui_kit::test]
fn another_route_is_a_way_on_from_a_signed_out_agent(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    let exited = AgentExited {
        cause: ExitCause::SignedOut,
        detail: "Authentication required".to_owned(),
    };
    screen.receive(entries(chat, 3, vec![exited.into()]));
    cx.run_until_parked();
    let (command, agents) = screen.runtime.asked();
    assert!(matches!(command, Command::ListHarnesses));
    let offered = vec![claude(None, signed_out())];
    agents.send(Ok(Reply::Harnesses(offered))).unwrap();
    assert!(screen.sees(SIGNED_OUT, cx));

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("First available", cx);
    assert!(!screen.sees(SIGNED_OUT, cx));
    let (_, changed) = set_route(chat, routes().1, None);
    screen.receive(entries(chat, 4, vec![changed]));
    assert!(!screen.sees(SIGNED_OUT, cx));
}

#[gpui_kit::test]
fn the_keyboard_changes_the_route_and_writes_on(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);

    screen.tab_to("Route: Everyday", cx);
    for key in ["enter", "down", "down", "right", "enter"] {
        screen.act(cx, |window, cx| window.press(key, cx));
    }

    assert!(screen.sees("Route: Heavy work", cx));
    let (expected, _) = set_route(chat, heavy, None);
    assert_eq!(screen.runtime.asked().0, expected);
    let written = screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        let field = window.find_by_label("Message");
        field.value().map(ToOwned::to_owned)
    });
    assert_eq!(written.as_deref(), Some("Hello"));
}

#[gpui_kit::test]
fn a_chat_that_could_not_start_is_started_with_the_route_chosen_since(cx: &mut TestAppContext) {
    let (everyday, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[everyday, heavy], cx);
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let (_, answer) = screen.runtime.asked();
    let (_, _prompt) = screen.runtime.asked();
    answer.send(refused("The folder is gone")).unwrap();

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("First available", cx);
    assert!(screen.sees("Route: Heavy work", cx));
    assert!(screen.runtime.requests.try_recv().is_err());

    screen.click("Try again", cx);
    let Command::StartChat(start) = screen.runtime.asked().0 else {
        panic!("not a new chat");
    };
    assert_eq!(start.route, Some(heavy));
}

fn workshop() -> PolicyId {
    serde_json::from_value(json!("00000000-0000-7000-8000-000000000004")).unwrap()
}

/// Lets every group use three machines, of which willow is offline, and the
/// policy Workshop for chats without a folder.
fn describe_workshop(screen: &mut Screen) {
    let runtime = &mut screen.runtime;
    let atlas = runtime.machines[0].clone();
    for (name, is_online) in [("orion", true), ("willow", false)] {
        runtime.machines.push(MachineSummary {
            machine: MachineId::new(format!("{name}-id")),
            name: name.to_owned(),
            is_this_machine: false,
            is_online,
            is_resting: false,
            ..atlas.clone()
        });
    }

    for (id, value) in &mut runtime.settings {
        if matches!(id, SettingId::Group(_)) {
            let mut group: Group = value.read().unwrap();
            let machines = runtime.machines.iter();
            group.machines = machines.map(|known| known.machine.clone()).collect();
            group.throwaway_policy = GroupPolicy::Policy(workshop());
            *value = RawJson::of(&group).unwrap();
        }
    }

    for known in &runtime.machines {
        let machine = Machine {
            name: known.name.clone(),
            role: MachineRole::Worker,
            can_change_settings: true,
            vnc: false,
        };
        let id = SettingId::Machine(known.machine.clone());
        runtime.settings.push((id, RawJson::of(&machine).unwrap()));
    }

    let isolated = Policy::isolated();
    let policy = Policy {
        name: "Workshop".to_owned(),
        limits: Limits {
            internet: Limit {
                value: Internet::Off,
                choices: vec![Internet::Any],
            },
            local_network: Limit {
                value: false,
                choices: vec![true],
            },
            ..isolated.limits.clone()
        },
        ..isolated
    };
    let id = SettingId::Policy(workshop());
    runtime.settings.push((id, RawJson::of(&policy).unwrap()));
}

/// A new chat, in the network of `describe_workshop`.
fn write_in_workshop(screen: &mut Screen, cx: &mut TestAppContext) {
    in_network(screen, &[routes().0], cx);
    describe_workshop(screen);
    change_network(screen, cx);
}

/// A chat that has run, in the network of `describe_workshop`.
fn open_in_workshop(screen: &mut Screen, cx: &mut TestAppContext) -> ChatId {
    let chat = open_with_routes(screen, cx);
    describe_workshop(screen);
    change_network(screen, cx);
    chat
}

/// Clicks these one after the other.
fn choose(screen: &Screen, labels: &[&str], cx: &mut TestAppContext) {
    for label in labels {
        screen.click(label, cx);
    }
}

/// Whether the route menu has this.
fn route_menu_has(screen: &Screen, label: &str, cx: &mut TestAppContext) -> bool {
    screen.click("Route: Everyday", cx);
    let has_it = screen.sees(label, cx);
    screen.act(cx, |window, cx| window.press("escape", cx));
    has_it
}

#[gpui_kit::test]
fn a_chosen_machine_gets_a_control_until_it_is_any_again(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    write_in_workshop(&mut screen, cx);

    choose(&screen, &["Route: Everyday", "Machine: Any machine"], cx);
    assert!(screen.sees("atlas, This computer", cx));
    assert!(screen.sees("willow, Offline", cx));
    screen.click("orion", cx);
    assert!(screen.sees("Machine: orion", cx));
    assert!(!route_menu_has(&screen, "Machine: Any machine", cx));
    assert!(route_menu_has(&screen, "Sandbox: Workshop", cx));

    choose(&screen, &["Machine: orion", "Any machine"], cx);
    assert!(!screen.sees("Machine: orion", cx));
    assert!(route_menu_has(&screen, "Machine: Any machine", cx));
}

#[gpui_kit::test]
fn a_chosen_sandbox_gets_a_control_until_it_is_the_one_of_the_group(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    write_in_workshop(&mut screen, cx);

    choose(
        &screen,
        &["Route: Everyday", "Sandbox: Workshop", "Isolated"],
        cx,
    );
    assert!(screen.sees("Sandbox: Isolated", cx));
    assert!(!route_menu_has(&screen, "Sandbox: Workshop", cx));
    assert!(route_menu_has(&screen, "Machine: Any machine", cx));

    let own = "Workshop, No Group’s policy";
    choose(&screen, &["Sandbox: Isolated", own], cx);
    assert!(!screen.sees("Sandbox: Isolated", cx));
    assert!(route_menu_has(&screen, "Sandbox: Workshop", cx));
}

#[gpui_kit::test]
fn without_a_sandbox_only_web_search_can_be_changed(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    write_in_workshop(&mut screen, cx);
    let open = ["Route: Everyday", "Sandbox: Workshop"];
    choose(&screen, &open, cx);
    assert!(screen.sees("Local network, Off", cx));
    assert!(!screen.sees("Graphics card, Off", cx));

    screen.click("No sandbox", cx);
    assert!(route_menu_has(&screen, "Web search, On", cx));
    screen.click("Sandbox: No sandbox", cx);
    assert!(!screen.sees("Local network, Off", cx));
}

#[gpui_kit::test]
fn a_new_chat_starts_with_what_was_chosen_and_the_next_one_does_not(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    write_in_workshop(&mut screen, cx);
    let machine = ["Route: Everyday", "Machine: Any machine", "orion"];
    choose(&screen, &machine, cx);
    let network = ["Route: Everyday", "Sandbox: Workshop", "Local network, Off"];
    choose(&screen, &network, cx);
    choose(&screen, &["Route: Everyday", "Web search, On"], cx);

    let start = start(&mut screen, cx);
    let place = PlaceChoice {
        machine: Some(MachineId::new("orion-id")),
        policy: None,
    };
    let limits = LimitChoices {
        web_search: Some(false),
        local_network: Some(true),
        ..Default::default()
    };
    assert_eq!((start.place, start.limits), (place, limits));
    let controls = [
        "Machine: orion",
        "Sandbox: Workshop, 1 change",
        "No web search. Turn it on again",
    ];
    for control in controls {
        assert!(screen.sees(control, cx), "{control}");
    }

    screen.click("New chat", cx);
    for control in controls {
        assert!(!screen.sees(control, cx), "{control}");
    }
}

#[gpui_kit::test]
fn a_chat_that_could_not_start_keeps_only_what_its_new_sandbox_offers(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    write_in_workshop(&mut screen, cx);
    let network = ["Route: Everyday", "Sandbox: Workshop", "Local network, Off"];
    choose(&screen, &network, cx);
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let (_, answer) = screen.runtime.asked();
    let (_, _prompt) = screen.runtime.asked();
    answer.send(refused("The machine is full")).unwrap();

    let isolated = ["Sandbox: Workshop, 1 change", "Isolated"];
    choose(&screen, &isolated, cx);
    assert!(screen.sees("Sandbox: Isolated", cx));
    assert!(screen.runtime.requests.try_recv().is_err());
    screen.click("Try again", cx);
    let Command::StartChat(start) = screen.runtime.asked().0 else {
        panic!("not a new chat");
    };
    assert_eq!(start.place.policy, Some(GroupPolicy::Isolated));
    assert_eq!(start.limits, LimitChoices::default());
}

#[gpui_kit::test]
fn a_second_change_of_a_limit_keeps_the_first(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_in_workshop(&mut screen, cx);
    let web = LimitChoices {
        web_search: Some(false),
        ..Default::default()
    };
    let internet = LimitChoices {
        internet: Some(Internet::Any),
        ..Default::default()
    };
    let both = LimitChoices {
        internet: Some(Internet::Any),
        ..web.clone()
    };

    choose(&screen, &["Route: Everyday", "Web search, On"], cx);
    let (command, answer) = screen.runtime.asked();
    let limits = web.clone();
    assert_eq!(command, Command::SetLimits { chat, limits });
    answer.send(Ok(Reply::Done)).unwrap();
    let changed = LimitsChanged { limits: web };
    screen.receive(entries(chat, 3, vec![changed.into()]));
    assert!(!route_menu_has(&screen, "Web search, On", cx));

    let any_site = [
        "Route: Everyday",
        "Sandbox: Workshop",
        "Internet: Off",
        "Any site",
    ];
    choose(&screen, &any_site, cx);
    let (command, answer) = screen.runtime.asked();
    let limits = both.clone();
    assert_eq!(command, Command::SetLimits { chat, limits });
    answer.send(Ok(Reply::Done)).unwrap();
    let changed = LimitsChanged { limits: both };
    screen.receive(entries(chat, 4, vec![changed.into()]));
    assert!(screen.sees("Sandbox: Workshop, 1 change", cx));

    screen.click("No web search. Turn it on again", cx);
    let (command, _unanswered) = screen.runtime.asked();
    let limits = internet;
    assert_eq!(command, Command::SetLimits { chat, limits });
    assert!(!screen.sees("No web search. Turn it on again", cx));
}

#[gpui_kit::test]
fn a_refused_sandbox_says_why_and_leaves_the_old_one(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_in_workshop(&mut screen, cx);
    let none = ["Route: Everyday", "Sandbox: Workshop", "No sandbox"];
    choose(&screen, &none, cx);
    assert!(screen.sees("Sandbox: No sandbox", cx));
    let place = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::None),
    };
    let expected = Command::SetPlace { chat, place };
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, expected);

    let reason = "This machine cannot change settings";
    answer.send(refused(reason)).unwrap();
    assert!(!screen.sees("Sandbox: No sandbox", cx));
    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let (command, _unanswered) = screen.runtime.asked();
    assert_eq!(command, expected);
    assert!(screen.sees("Sandbox: No sandbox", cx));
}

#[gpui_kit::test]
fn a_chat_says_that_it_waits_for_its_offline_machine(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_in_workshop(&mut screen, cx);
    let place = PlaceChoice {
        machine: Some(MachineId::new("willow-id")),
        policy: None,
    };
    screen.receive(entries(chat, 3, vec![PlaceChanged { place }.into()]));
    assert!(screen.sees("Machine: willow", cx));
    let waits = "This chat waits for willow, which is offline";
    assert!(screen.sees(waits, cx));

    for machine in &mut screen.runtime.machines {
        machine.is_online = true;
    }

    change_network(&mut screen, cx);
    assert!(!screen.sees(waits, cx));
}

/// Opens a chat before Runtime has answered, as a link from another app does.
fn follow_link(
    screen: &mut Screen,
    chat: ChatId,
    cx: &mut TestAppContext,
) -> oneshot::Sender<Answer> {
    screen.act(cx, |window, cx| {
        let root = window.root::<Root>().flatten().unwrap();
        let view = root.read(cx).view().clone();
        let chats = view.downcast::<ChatsWindow>().unwrap();
        chats.update(cx, |chats, cx| chats.open(chat, window, cx));
    });
    screen.offer(vec![claude(None, HarnessState::Ready)], cx);
    let (command, answer) = screen.runtime.asked();
    let from = FollowFrom::Newest(200);
    assert_eq!(command, Command::Follow { chat, from });
    answer
}

#[gpui_kit::test]
fn a_link_opens_its_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let _following = follow_link(&mut screen, older.chat, cx);
    screen.receive(FromServer::ChatChanged(older));

    let title = screen.act(cx, |window, _| window.find_all_by_label("Older").len());
    assert!(title > 0);
}

#[gpui_kit::test]
fn a_link_to_a_deleted_chat_says_so(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let answer = follow_link(&mut screen, ChatId::generate(), cx);
    let gone = CommandError {
        reason: ErrorReason::ChatNotFound,
        message: "There is no such chat".to_owned(),
    };
    answer.send(Err(RequestError::Refused(gone))).unwrap();

    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);
}

const RUNS_ON: &str = "Everyday, deepseek-v4-1-flash-1017";
const LONG_TITLE: &str = "Retry failed webhooks with a growing delay";

/// Has Runtime say where a chat of `open_in_workshop` is.
fn put_in_folder(screen: &Screen, chat: ChatId, machine: &str, path: Option<&str>) {
    screen.receive(FromServer::ChatChanged(ChatSummary {
        chat,
        machine: Some(MachineId::new(machine)),
        path: path.map(ToOwned::to_owned),
        ..summary("Older")
    }));
}

#[gpui_kit::test]
fn the_folder_of_a_chat_opens_in_the_file_manager(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_in_workshop(&mut screen, cx);
    put_in_folder(&screen, chat, "atlas-id", Some("/chats/older"));
    let role = screen.act(cx, |window, _| window.find_by_label("Open folder").role());
    assert_eq!(role, Some(Role::Button));
    assert_eq!(cx.opened_path(), None);

    screen.click("Open folder", cx);
    assert_eq!(cx.opened_path(), Some(PathBuf::from("/chats/older")));
}

#[gpui_kit::test]
fn a_folder_that_is_elsewhere_or_not_known_cannot_be_opened(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_in_workshop(&mut screen, cx);
    put_in_folder(&screen, chat, "atlas-id", Some("/chats/older"));
    assert!(screen.sees("Open folder", cx));

    put_in_folder(&screen, chat, "orion-id", Some("/chats/older"));
    assert!(!screen.sees("Open folder", cx));
    put_in_folder(&screen, chat, "atlas-id", None);
    assert!(!screen.sees("Open folder", cx));
}

/// The narrowest window, with a chat that has a long title that runs on `RUNS_ON`.
fn open_narrow(archived: bool, cx: &mut TestAppContext) -> Screen {
    let mut screen = Screen::new(px(360.), cx);
    let tiling = Tiling::tiled();
    cx.simulate_window_decorations_change(screen.window, Decorations::Client { tiling });
    screen.click("Chats", cx);
    let chat = open_in_workshop(&mut screen, cx);
    let starting = AgentStarting {
        machine: None,
        account: None,
        moved: None,
        harness: HarnessId::new("claude"),
        model: Some(ModelId::new("deepseek-v4-1-flash-1017")),
        folder: "/chats/older".to_owned(),
        sandboxed: false,
    };
    screen.receive(entries(chat, 3, vec![starting.into()]));
    screen.receive(FromServer::ChatChanged(ChatSummary {
        chat,
        machine: Some(MachineId::new("atlas-id")),
        path: Some("/chats/older".to_owned()),
        archived,
        ..summary(LONG_TITLE)
    }));
    screen
}

fn width_of(screen: &Screen, label: &str, cx: &mut TestAppContext) -> Pixels {
    screen.act(cx, |window, _| {
        window.find_by_label(label).bounds().size.width
    })
}

/// These follow each other without an overlap, and end inside the window.
fn assert_fits(screen: &Screen, labels: &[&str], cx: &mut TestAppContext) {
    let mut end = px(0.);
    for label in labels {
        let place = screen.act(cx, |window, _| window.find_by_label(label).bounds());
        assert!(place.size.width > px(0.), "{label} has no room");
        assert!(place.left() >= end, "{label} is under what is before it");
        end = place.right();
    }

    let width = screen.act(cx, |window, _| window.viewport_size().width);
    assert!(end <= width, "the header ends at {end:?}");
}

#[gpui_kit::test]
fn a_narrow_window_leaves_room_for_the_title_beside_a_long_model(cx: &mut TestAppContext) {
    let screen = open_narrow(false, cx);
    let labels = [
        "Chats",
        LONG_TITLE,
        RUNS_ON,
        "Open folder",
        "More for this chat",
    ];
    let window_buttons = ["Minimize", "Maximize", "Close"];
    assert_fits(&screen, &[&labels[..], &window_buttons].concat(), cx);
    assert!(width_of(&screen, LONG_TITLE, cx) >= px(90.));

    let close = width_of(&screen, "Close", cx);
    let beside_only_close = size(px(360.) - close, px(720.));
    cx.simulate_window_decorations_change(screen.window, Decorations::Server);
    cx.simulate_window_resize(screen.window, beside_only_close);
    assert_fits(&screen, &labels, cx);
    assert!(width_of(&screen, LONG_TITLE, cx) >= px(90.));
    assert!(width_of(&screen, RUNS_ON, cx) <= px(96.));
}

#[gpui_kit::test]
fn a_model_without_room_is_left_out_for_the_title(cx: &mut TestAppContext) {
    let screen = open_narrow(false, cx);
    assert!(screen.sees(RUNS_ON, cx));

    cx.simulate_window_resize(screen.window, size(px(350.), px(720.)));
    assert!(!screen.sees(RUNS_ON, cx));
    assert!(width_of(&screen, LONG_TITLE, cx) >= px(90.));
}

#[gpui_kit::test]
fn a_narrow_window_leaves_out_the_model_of_an_archived_chat(cx: &mut TestAppContext) {
    let screen = open_narrow(true, cx);
    let labels = [
        "Chats",
        LONG_TITLE,
        "Restore",
        "Open folder",
        "More for this chat",
        "Minimize",
        "Maximize",
        "Close",
    ];
    assert_fits(&screen, &labels, cx);
    assert!(!screen.sees(RUNS_ON, cx));

    cx.simulate_window_resize(screen.window, size(px(1120.), px(720.)));
    assert!(screen.sees(RUNS_ON, cx));
}

const LONG_ROUTE: &str = "Everything that may take the whole night to do";
const LONG_MODEL: &str = "deepseek-v4-1-flash-1017-with-the-most-context";

/// Gives a route this name, and the model Large a long one.
fn name_long(screen: &mut Screen, route: RouteId, cx: &mut TestAppContext) {
    for (id, value) in &mut screen.runtime.settings {
        if *id == SettingId::Route(route) {
            let mut named: Route = value.read().unwrap();
            named.name = LONG_ROUTE.to_owned();
            *value = RawJson::of(&named).unwrap();
        }
    }

    screen.runtime.models[0].name = LONG_MODEL.to_owned();
    change_network(screen, cx);
}

#[gpui_kit::test]
fn a_click_on_a_route_in_the_menu_chooses_nothing_yet(cx: &mut TestAppContext) {
    let mut screen = open_narrow(false, cx);
    name_long(&mut screen, routes().1, cx);
    screen.runtime.answer_all_about_network();
    let beside = format!("{LONG_ROUTE}: {LONG_MODEL}");
    for (width, entry) in [(360., LONG_ROUTE), (700., &beside)] {
        cx.simulate_window_resize(screen.window, size(px(width), px(720.)));
        for share in [0.1, 0.3, 0.5, 0.7, 0.9] {
            screen.click("Route: Everyday", cx);
            screen.act(cx, |window, cx| {
                let entry = window.find_by_label(entry).bounds();
                let end = entry.right().min(window.viewport_size().width);
                let x = entry.left() + (end - entry.left()) * share;
                let place = point(x, entry.center().y);
                window.drag(place, place, cx);
            });
            if let Ok(request) = screen.runtime.requests.try_recv() {
                let command = match request {
                    Request::Command { command, .. } => Some(command),
                    _ => None,
                };
                panic!("a click at {share} of {width} px asked for {command:?}");
            }

            assert!(screen.sees(entry, cx), "it closed the menu");
            screen.act(cx, |window, cx| window.press("escape", cx));
        }
    }
}

#[gpui_kit::test]
fn the_last_route_is_chosen_from_one_list_in_a_narrow_window(cx: &mut TestAppContext) {
    let heavy = routes().1;
    let mut screen = open_narrow(false, cx);
    name_long(&mut screen, heavy, cx);

    let button = screen.act(cx, |window, _| {
        window.find_by_label("Route: Everyday").bounds()
    });
    assert!(
        button.top() > px(600.),
        "the message box is not at the bottom"
    );
    let last = format!("{LONG_ROUTE}, {LONG_MODEL}, Claude Code");
    choose(&screen, &["Route: Everyday", &last], cx);
    let (command, _answer) = screen.runtime.asked();
    let Command::SetRoute { route, agent, .. } = command else {
        panic!("not a route");
    };
    let model = agent.and_then(|agent| agent.model);
    assert_eq!((route, model), (Some(heavy), Some(ModelId::new("large"))));
}

#[gpui_kit::test]
fn a_narrow_menu_opens_at_its_top_and_ticks_the_route_in_use(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = open_narrow(false, cx);
    screen.click("Route: Everyday", cx);
    assert!(screen.sees("Everyday, First available, chosen", cx));
    screen.click("Heavy work, First available", cx);
    let (command, _answer) = screen.runtime.asked();
    assert!(matches!(command, Command::SetRoute { route: Some(route), .. } if route == heavy));

    screen.click("Route: Heavy work", cx);
    let labels = [
        "Everyday, First available",
        "Heavy work",
        "Heavy work, First available, chosen",
        "Machine",
        "Machine, Any machine, chosen",
        "Edit routes",
    ];
    let (menu, entries) = screen.act(cx, |window, _| {
        let menu = window.find_all_by_role(Role::Menu)[0].bounds();
        let entries = labels.map(|label| window.find_by_label(label).bounds());
        (menu, entries)
    });
    assert!(entries[0].top() > menu.top(), "it does not open at its top");
    assert!(entries.is_sorted_by(|one, next| one.bottom() <= next.top()));
}

#[gpui_kit::test]
fn one_line_is_between_two_groups_of_a_narrow_menu(cx: &mut TestAppContext) {
    let screen = open_narrow(false, cx);
    screen.click("Route: Everyday", cx);
    let groups = [
        ("Everyday, Large, Claude Code", "Heavy work"),
        ("Heavy work, Large, Claude Code", "Machine"),
    ];
    for (last, heading) in groups {
        let gap = screen.act(cx, |window, _| {
            let last = window.find_by_label(last).bounds();
            window.find_by_label(heading).bounds().top() - last.bottom()
        });
        let has_one_line = gap > px(4.) && gap < px(14.);
        assert!(has_one_line, "{gap:?} above {heading}");
    }
}

#[gpui_kit::test]
fn the_arrow_keys_skip_the_headings_of_a_narrow_menu(cx: &mut TestAppContext) {
    let (_, heavy) = routes();
    let mut screen = open_narrow(false, cx);
    screen.click("Route: Everyday", cx);
    let models_of_everyday = 2;
    for _ in 0..models_of_everyday + 2 {
        screen.act(cx, |window, cx| window.press("down", cx));
    }

    screen.act(cx, |window, cx| window.press("enter", cx));
    let (command, _answer) = screen.runtime.asked();
    let Command::SetRoute { route, agent, .. } = command else {
        panic!("not a route");
    };
    assert_eq!((route, agent), (Some(heavy), None));
}

#[gpui_kit::test]
fn a_menu_opens_beside_the_route_that_it_is_of(cx: &mut TestAppContext) {
    let mut screen = open_narrow(false, cx);
    name_long(&mut screen, routes().1, cx);
    let entry = format!("{LONG_ROUTE}: {LONG_MODEL}");
    for width in [640., 700., 1120.] {
        cx.simulate_window_resize(screen.window, size(px(width), px(720.)));
        screen.click("Route: Everyday", cx);
        let route = screen.act(cx, |window, _| window.find_by_label(&entry).bounds());
        screen.click(&entry, cx);
        let item = screen.act(cx, |window, _| {
            window.find_by_label("First available").bounds()
        });
        assert!(
            !route.intersects(&item),
            "it covers the route at {width} px"
        );
        screen.act(cx, |window, cx| window.press("escape", cx));
    }
}

#[gpui_kit::test]
fn a_long_route_leaves_room_to_attach_and_send(cx: &mut TestAppContext) {
    let mut screen = open_narrow(false, cx);
    name_long(&mut screen, routes().0, cx);
    let route = format!("Route: {LONG_ROUTE}");
    for width in [360., 1120.] {
        cx.simulate_window_resize(screen.window, size(px(width), px(720.)));
        assert_fits(&screen, &[&route, "Attach images", "Send"], cx);
    }
}

/// Opens a chat that Runtime lists as archived or not.
fn open_older(screen: &mut Screen, archived: bool, cx: &mut TestAppContext) -> ChatSummary {
    let older = ChatSummary {
        archived,
        ..summary("Older")
    };
    screen.runtime.connect(vec![older.clone()], cx);
    if archived {
        assert!(!screen.sees("Older", cx));
        screen.click("Archived", cx);
    }

    screen.click("Older", cx);
    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { .. }));
    older
}

fn choose_for_chat(screen: &Screen, item: &str, cx: &mut TestAppContext) {
    screen.click("More for this chat", cx);
    screen.click(item, cx);
}

#[gpui_kit::test]
fn a_chat_is_archived_and_restored(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = open_older(&mut screen, false, cx);
    let chat = older.chat;
    assert!(!screen.sees("Restore", cx));

    choose_for_chat(&screen, "Archive", cx);
    assert!(screen.sees("Restore", cx));
    let (command, answer) = screen.runtime.asked();
    let archived = true;
    assert_eq!(command, Command::SetArchived { chat, archived });
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.sees("Restore", cx));
    screen.receive(FromServer::ChatChanged(ChatSummary { archived, ..older }));
    assert!(screen.sees("Restore", cx));

    screen.click("More for this chat", cx);
    assert!(!screen.sees("Archive", cx));
    let offered = screen.act(cx, |window, cx| {
        let offered = window.find_all_by_label("Restore").len();
        window.press("escape", cx);
        offered
    });
    assert_eq!(offered, 2);

    screen.click("Restore", cx);
    assert!(!screen.sees("Restore", cx));
    let (command, _answer) = screen.runtime.asked();
    let archived = false;
    assert_eq!(command, Command::SetArchived { chat, archived });
}

#[gpui_kit::test]
fn a_chat_is_archived_and_restored_during_a_turn(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = open_older(&mut screen, false, cx);
    let chat = older.chat;
    let prompt = PromptId::generate();
    let content = RawJson::of(&json!([{ "type": "text", "text": "Hello" }])).unwrap();
    let accepted = PromptAccepted {
        prompt,
        message_id: "1".to_owned(),
    };
    let turn = vec![PromptQueued { prompt, content }.into(), accepted.into()];
    screen.receive(entries(chat, 1, turn));
    let status = Status::Working;
    screen.receive(FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    });
    let working = ChatSummary { status, ..older };

    choose_for_chat(&screen, "Archive", cx);
    screen.receive(FromServer::ChatChanged(working.clone()));
    assert!(screen.sees("Restore", cx));
    assert!(screen.sees("Stop", cx));
    let (_, answer) = screen.runtime.asked();
    let archived = ChatSummary {
        archived: true,
        ..working
    };
    screen.receive(FromServer::ChatChanged(archived.clone()));
    answer.send(Ok(Reply::Done)).unwrap();

    screen.click("Restore", cx);
    screen.receive(FromServer::ChatChanged(archived));
    assert!(!screen.sees("Restore", cx));
    assert!(screen.sees("Stop", cx));
}

fn refuse_archiving(was_archived: bool, cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, was_archived, cx).chat;
    let item = if was_archived { "Restore" } else { "Archive" };
    if was_archived {
        screen.click(item, cx);
    } else {
        choose_for_chat(&screen, item, cx);
    }

    assert_eq!(screen.sees("Restore", cx), !was_archived);
    let (command, answer) = screen.runtime.asked();
    answer.send(refused("The disk is full")).unwrap();
    assert_eq!(screen.sees("Restore", cx), was_archived);
    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);
    let what = if was_archived { "restored" } else { "archived" };
    let title = format!("The chat was not {what}");
    let reason = screen.act(cx, |window, _| {
        let notice = window.find_by_label(&title);
        notice.description().map(ToOwned::to_owned)
    });
    assert_eq!(reason.as_deref(), Some("The disk is full"));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    assert_eq!(screen.sees("Restore", cx), !was_archived);
    let archived = !was_archived;
    assert_eq!(command, Command::SetArchived { chat, archived });
    assert_eq!(screen.runtime.asked().0, command);
}

#[gpui_kit::test]
fn a_refused_archive_is_taken_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    refuse_archiving(false, cx);
}

#[gpui_kit::test]
fn a_refused_restore_is_taken_back_and_can_be_tried_again(cx: &mut TestAppContext) {
    refuse_archiving(true, cx);
}

#[gpui_kit::test]
fn a_question_of_its_agent_restores_an_archived_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = open_older(&mut screen, true, cx);
    let chat = older.chat;
    assert!(screen.sees("Restore", cx));

    let status = Status::Waiting;
    screen.receive(FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    });
    screen.receive(permission(chat));
    screen.receive(FromServer::ChatChanged(ChatSummary {
        archived: false,
        status,
        ..older
    }));

    assert!(!screen.sees("Restore", cx));
    assert!(screen.sees("Allow", cx));
}

#[gpui_kit::test]
fn an_archived_chat_can_be_deleted(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_older(&mut screen, true, cx).chat;

    choose_for_chat(&screen, "Delete", cx);
    screen.click("Delete", cx);

    let (command, _answer) = screen.runtime.asked();
    assert_eq!(command, Command::DeleteChat { chat });
    assert!(!screen.sees("Older", cx));
    assert!(!screen.sees("Restore", cx));
}

#[gpui_kit::test]
fn a_chat_stays_when_the_question_to_delete_it_is_refused(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    open_older(&mut screen, true, cx);

    choose_for_chat(&screen, "Delete", cx);
    assert!(screen.sees("Delete “Older”?", cx));
    let starts_on_cancel = screen.act(cx, |window, _| {
        window.find_by_label("Cancel").focused() == Some(true)
    });
    assert!(starts_on_cancel);
    screen.act(cx, |window, cx| window.press("escape", cx));

    assert!(!screen.sees("Delete “Older”?", cx));
    assert!(screen.runtime.requests.try_recv().is_err());
    assert!(screen.sees("Restore", cx));
}

#[gpui_kit::test]
fn the_message_box_has_the_keyboard_after_the_question_to_delete_a_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    open_older(&mut screen, false, cx);
    let is_writing = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.find_by_label("Message").focused())
    };

    choose_for_chat(&screen, "Delete", cx);
    screen.act(cx, |window, cx| window.press("escape", cx));
    assert_eq!(is_writing(&screen, cx), Some(true));

    choose_for_chat(&screen, "Delete", cx);
    screen.click("Delete", cx);
    assert!(screen.sees("New chat", cx));
    assert_eq!(is_writing(&screen, cx), Some(true));
}

#[gpui_kit::test]
fn a_chat_that_could_not_start_cannot_be_archived(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let (_, answer) = screen.runtime.asked();
    answer.send(refused("The folder is gone")).unwrap();

    screen.click("More for this chat", cx);

    assert!(screen.sees("Delete", cx));
    assert!(!screen.sees("Archive", cx));
}

const ROUTE_DELETED: &str = "This chat's route was deleted. Choose another route to continue.";

/// Opens a chat that runs on the route Everyday, and then takes the route away.
fn lose_route(deleted: bool, during_a_turn: bool, cx: &mut TestAppContext) -> (Screen, ChatId) {
    let (everyday, heavy) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    let (_, on_everyday) = set_route(chat, everyday, None);
    screen.receive(entries(chat, 3, vec![on_everyday, starting()]));
    if during_a_turn {
        let prompt = PromptId::generate();
        let content = RawJson::of(&json!([{ "type": "text", "text": "Earlier" }])).unwrap();
        let accepted = PromptAccepted {
            prompt,
            message_id: "1".to_owned(),
        };
        let turn = vec![PromptQueued { prompt, content }.into(), accepted.into()];
        screen.receive(entries(chat, 5, turn));
        let status = Status::Working;
        screen.receive(FromServer::StatusChanged {
            chat,
            status,
            waits_for: None,
            progress: None,
        });
    }

    assert!(screen.sees("Route: Everyday", cx));
    assert!(screen.sees("Everyday", cx));
    describe_network(&mut screen, &[heavy]);
    if deleted {
        let gone = SettingId::Route(everyday);
        screen.runtime.settings.retain(|(id, _)| *id != gone);
    }

    change_network(&mut screen, cx);
    screen.runtime.answer_all_about_network();
    assert!(screen.sees("Route: Choose a route", cx));
    assert!(!screen.sees("Everyday", cx));
    assert!(screen.runtime.requests.try_recv().is_err());
    (screen, chat)
}

/// Sends a message, has Runtime hold it because of the route, and then chooses
/// another. The message goes out once.
fn send_and_choose_another(screen: &mut Screen, chat: ChatId, cx: &mut TestAppContext) {
    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });
    let (command, answer) = screen.runtime.asked();
    let Command::SendPrompt {
        prompt, content, ..
    } = command
    else {
        panic!("not a prompt");
    };
    answer.send(Ok(Reply::Done)).unwrap();
    let paused = ChatPaused {
        until: None,
        detail: ROUTE_DELETED.to_owned(),
        clone_failed: false,
    };
    let held = vec![PromptQueued { prompt, content }.into(), paused.into()];
    screen.receive(entries(chat, 10, held));
    let status = Status::Paused;
    screen.receive(FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    });
    assert!(screen.sees(ROUTE_DELETED, cx));
    assert!(screen.sees("You: Hello", cx));

    screen.click("Route: Choose a route", cx);
    screen.click("Heavy work: Large", cx);
    screen.click("First available", cx);
    let (expected, _) = set_route(chat, routes().1, None);
    let (command, _answer) = screen.runtime.asked();
    assert_eq!(command, expected);
    assert!(screen.sees("Route: Heavy work", cx));
    assert!(screen.runtime.requests.try_recv().is_err());
}

#[gpui_kit::test]
fn a_chat_whose_route_was_deleted_goes_on_with_the_one_chosen_next(cx: &mut TestAppContext) {
    let (mut screen, chat) = lose_route(true, false, cx);
    send_and_choose_another(&mut screen, chat, cx);
}

#[gpui_kit::test]
fn a_chat_whose_group_lost_the_route_goes_on_with_the_one_chosen_next(cx: &mut TestAppContext) {
    let (mut screen, chat) = lose_route(false, false, cx);
    send_and_choose_another(&mut screen, chat, cx);
}

#[gpui_kit::test]
fn a_turn_goes_on_when_the_route_of_its_chat_is_deleted(cx: &mut TestAppContext) {
    let (screen, _) = lose_route(true, true, cx);
    assert!(screen.sees("Stop", cx));
}

#[gpui_kit::test]
fn a_waiting_message_stays_when_the_route_of_its_chat_is_deleted(cx: &mut TestAppContext) {
    let (mut screen, chat) = lose_route(true, true, cx);
    send_and_choose_another(&mut screen, chat, cx);
}

/// A program that writes its arguments, one a line, to the pipe beside it.
fn settings_that_tell(folder: &Path) -> (PathBuf, PathBuf) {
    let asked = folder.join("asked");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &asked,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    let program = folder.join("runtime_app");
    let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", asked.display());
    std::fs::write(&program, script).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
    (program, asked)
}

#[gpui_kit::test]
fn the_settings_open_at_the_routes(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (program, asked) = settings_that_tell(folder.path());
    let (runtime, chats) = Runtime::new(cx);
    let mut screen = Screen::with_settings(runtime, chats, program, px(1120.), cx);
    in_network(&mut screen, &[], cx);

    screen.click("Set up routes", cx);

    assert_eq!(std::fs::read_to_string(asked).unwrap(), "routes\n");
}

#[gpui_kit::test]
fn a_signed_out_agent_is_signed_in_to_in_the_settings(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let (program, asked) = settings_that_tell(folder.path());
    let (runtime, chats) = Runtime::new(cx);
    let mut screen = Screen::with_settings(runtime, chats, program, px(1120.), cx);
    let chat = open_with_routes(&mut screen, cx);
    let exited = AgentExited {
        cause: ExitCause::SignedOut,
        detail: "Authentication required".to_owned(),
    };
    screen.receive(entries(chat, 3, vec![exited.into()]));
    cx.run_until_parked();
    let (_, agents) = screen.runtime.asked();
    let offered = vec![claude(None, signed_out())];
    agents.send(Ok(Reply::Harnesses(offered))).unwrap();

    screen.click("Open Runtime settings to sign in to Claude Code", cx);

    let asked = std::fs::read_to_string(asked).unwrap();
    let login: Login = serde_json::from_str(asked.strip_prefix("sign-in\n").unwrap()).unwrap();
    let expected = Login {
        machine: None,
        harness: HarnessId::new("claude"),
        account: None,
        sandboxed: false,
    };
    assert_eq!(login, expected);
}

#[gpui_kit::test]
fn settings_that_cannot_open_say_why(cx: &mut TestAppContext) {
    let screen = Screen::new(px(1120.), cx);
    screen.click("Runtime settings", cx);
    let shown = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(shown, 1);
}

#[gpui_kit::test]
fn pasted_images_go_out_before_the_text(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.paste(red_image(ImageFormat::Bmp), cx);
    screen.act(cx, |window, cx| window.input("Compare these", cx));
    assert!(screen.sees("Remove image 2", cx));

    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.sees("You, with 2 images: Compare these", cx));
    assert!(!screen.sees("Remove image 1", cx));
    let (start, _start_answer) = screen.runtime.asked();
    assert!(matches!(start, Command::StartChat(_)));
    let (Command::SendPrompt { content, .. }, _answer) = screen.runtime.asked() else {
        panic!("not a prompt");
    };
    let message = Message::read(&content);
    let formats: Vec<_> = message.images.iter().map(|image| image.format()).collect();
    assert_eq!(formats, [ImageFormat::Png; 2]);

    screen.click("Open image 2 of 2", cx);
    screen.act(cx, |window, _| {
        let group = window.find_by_label("Image at full size");
        assert_eq!(group.role(), Some(Role::Group));
        assert!(window.find("close-image").path().starts_with(group.path()));
        let image = window.find_by_label("Image 2 of 2");
        assert_eq!(image.role(), Some(Role::Image));
        assert!(image.path().starts_with(group.path()));
    });
}

#[gpui_kit::test]
fn a_pasted_link_stays_text_where_the_app_has_no_repositories(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.offer(vec![claude(None, HarnessState::Ready)], cx);
    describe_network(&mut screen, &[routes().0]);
    screen.runtime.settings.push(git_tools());
    change_network(&mut screen, cx);

    let link = "https://github.com/studio/harbour";
    screen.act(cx, |window, cx| window.input("Look at ", cx));
    screen.paste_text(link, cx);
    assert!(!screen.sees("Remove studio/harbour", cx), "no chip");

    screen.act(cx, |window, cx| window.press("enter", cx));
    let (Command::StartChat(start), _start_answer) = screen.runtime.asked() else {
        panic!("not a new chat");
    };
    assert!(start.repository.is_none());
    let (Command::SendPrompt { content, .. }, _prompt_answer) = screen.runtime.asked() else {
        panic!("not a prompt");
    };
    assert_eq!(Message::read(&content).text, format!("Look at {link}"));
}

#[gpui_kit::test]
fn images_can_be_chosen_from_files(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    let folder = tempfile::tempdir().unwrap();
    let chart = folder.path().join("chart.png");
    std::fs::write(&chart, &red_image(ImageFormat::Png).bytes).unwrap();
    let notes = folder.path().join("notes.txt");
    std::fs::write(&notes, "Three sales").unwrap();

    screen.click("Attach images", cx);
    cx.simulate_path_prompt_response(|options| options.multiple.then(|| vec![chart, notes]));
    cx.run_until_parked();
    assert!(screen.sees("Remove image 1", cx));
    assert!(!screen.sees("Remove image 2", cx));
    let problems = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(problems, 1);

    screen.click("Send", cx);
    assert!(screen.sees("You, with an image: ", cx));
}

#[gpui_kit::test]
fn images_chosen_after_the_message_was_sent_go_to_the_next(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    let folder = tempfile::tempdir().unwrap();
    let chart = folder.path().join("chart.png");
    std::fs::write(&chart, &red_image(ImageFormat::Png).bytes).unwrap();

    screen.click("Attach images", cx);
    screen.act(cx, |window, cx| {
        window.input("Look", cx);
        window.press("enter", cx);
    });
    assert!(screen.sees("You: Look", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![chart]));
    cx.run_until_parked();
    assert!(screen.sees("Remove image 1", cx));
}

#[gpui_kit::test]
fn an_image_can_be_removed_and_sent_without_text(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.click("Remove image 1", cx);
    assert!(!screen.sees("Remove image 1", cx));
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.runtime.requests.try_recv().is_err());

    screen.paste(red_image(ImageFormat::Png), cx);
    screen.click("Send", cx);
    assert!(screen.sees("You, with an image: ", cx));
}

#[gpui_kit::test]
fn an_image_that_cannot_be_sent_stays_until_it_is_removed(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.paste(Image::from_bytes(ImageFormat::Tiff, vec![0; 9]), cx);
    screen.act(cx, |window, cx| {
        window.input("Look", cx);
        window.press("enter", cx);
    });
    let problem = "The image can't be read. Remove it, and copy it again";
    assert!(screen.sees(problem, cx));
    assert!(!screen.sees("You, with an image: Look", cx));

    screen.click("Remove image 1", cx);
    assert!(!screen.sees(problem, cx));
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.sees("You: Look", cx));
}

#[gpui_kit::test]
fn pasted_images_stay_with_the_draft_of_their_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    screen.paste(red_image(ImageFormat::Png), cx);

    screen.click("Older", cx);
    assert!(!screen.sees("Remove image 1", cx));
    screen.click("New chat", cx);
    assert!(screen.sees("Remove image 1", cx));
}

fn tool(id: &str, title: &str, kind: &str, status: &str) -> Event {
    let message = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "s", "update": {
                "sessionUpdate": "tool_call_update", "toolCallId": id,
                "title": title, "kind": kind, "status": status
            } }
    });
    let message = AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(&message).unwrap(),
    };
    message.into()
}

#[gpui_kit::test]
fn finished_steps_become_one_line_that_opens(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    let read = tool("1", "Read webhooks.rs", "read", "completed");
    screen.receive(entries(chat, 1, vec![read]));
    assert!(screen.sees("Read webhooks.rs, Done", cx));

    let more = vec![
        tool("2", "Edit webhooks.rs", "edit", "completed"),
        tool("3", "Edit webhooks.rs", "edit", "completed"),
        tool("4", "cargo test", "execute", "in_progress"),
    ];
    screen.receive(entries(chat, 2, more));
    assert!(screen.sees("Read 1 file, edited 1 file", cx));
    assert!(!screen.sees("Read webhooks.rs, Done", cx));
    assert!(screen.sees("cargo test, Running", cx));

    let failed = tool("4", "cargo test", "execute", "failed");
    screen.receive(entries(chat, 5, vec![failed]));
    let all = "Read 1 file, edited 1 file, 1 failed";
    assert!(!screen.sees("cargo test, Failed", cx));
    screen.click(all, cx);
    assert!(screen.sees("Read webhooks.rs, Done", cx));
    assert!(screen.sees("cargo test, Failed", cx));

    screen.click(all, cx);
    assert!(!screen.sees("cargo test, Failed", cx));
}

#[gpui_kit::test]
fn a_chat_names_its_group_once_there_are_groups(cx: &mut TestAppContext) {
    let (everyday, _) = routes();
    let mut screen = Screen::new(px(1120.), cx);
    let own = ChatSummary {
        group: Some(studio()),
        ..summary("Webhooks")
    };
    screen.runtime.updates.send(Update::Connected).unwrap();
    cx.run_until_parked();
    let (_, answer) = screen.runtime.asked();
    let list = vec![own, summary("Tablets")];
    answer.send(Ok(Reply::Chats(list))).unwrap();
    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::ListHarnesses));
    assert!(screen.sees("Webhooks", cx));
    assert!(screen.sees("Tablets", cx));

    set_network(&mut screen, &[everyday], cx);
    assert!(screen.sees("Webhooks, Studio", cx));
    assert!(screen.sees("Tablets, No Group", cx));

    screen
        .runtime
        .settings
        .retain(|(id, _)| *id != SettingId::Group(Some(studio())));
    screen.receive(FromServer::NetworkChanged);
    cx.run_until_parked();
    screen.runtime.answer_all_about_network();
    assert!(screen.sees("Webhooks", cx));
}

/// A window whose clock stands still at `now` until it is set.
fn at_clock(now: &str, cx: &mut TestAppContext) -> (Screen, Rc<RefCell<ZonedDateTime>>) {
    let (runtime, chats) = Runtime::new(cx);
    let clock = Rc::new(RefCell::new(now.parse::<ZonedDateTime>().unwrap()));
    let now = {
        let clock = clock.clone();
        Rc::new(move || clock.borrow().clone())
    };
    let settings = "/nowhere/runtime_app".into();
    let screen = Screen::with_clock(runtime, chats, settings, now, px(1120.), cx);
    (screen, clock)
}

fn last_active(title: &str, at: &str) -> ChatSummary {
    let at: jiff::Timestamp = at.parse().unwrap();
    ChatSummary {
        last_active: Timestamp(at.as_millisecond().try_into().unwrap()),
        ..summary(title)
    }
}

fn is_listed(screen: &Screen, label: &str, cx: &mut TestAppContext) -> bool {
    screen.act(cx, |window, _| {
        let mut found = window.find_all_by_label(label).into_iter();
        found.any(|element| element.role() == Some(Role::TreeItem))
    })
}

/// Looks at the side of the window, from top to bottom.
fn assert_in_order(screen: &Screen, labels: &[&str], cx: &mut TestAppContext) {
    let places: Vec<Pixels> = screen.act(cx, |window, _| {
        let labels = labels.iter();
        let places = labels.map(|label| {
            let mut found = window.find_all_by_label(label).into_iter();
            let found = found.find(|element| element.role() != Some(Role::Heading));
            found.unwrap().bounds().top()
        });
        places.collect()
    });
    assert!(places.is_sorted(), "{labels:?}: {places:?}");
}

#[gpui_kit::test]
fn chats_are_listed_by_age_in_the_zone_of_the_computer(cx: &mut TestAppContext) {
    let (mut screen, _) = at_clock("2026-06-17T10:00:00+02:00[+02:00]", cx);
    let list = vec![
        last_active("Tablets", "2025-12-31T21:00:00Z"),
        last_active("Webhooks", "2026-06-16T22:30:00Z"),
        last_active("Allotment", "2026-06-16T21:30:00Z"),
        last_active("Boat", "2026-04-02T12:00:00Z"),
    ];
    screen.runtime.connect(list, cx);

    let shown = [
        "Today",
        "Webhooks",
        "Yesterday",
        "Allotment",
        "April",
        "Boat",
        "December 2025",
        "Tablets",
        "Archived",
        "Appearance",
        "Runtime settings",
    ];
    assert_in_order(&screen, &shown, cx);
    assert!(!screen.sees("Previous 7 days", cx));
    assert!(!screen.sees("Previous 30 days", cx));
}

#[gpui_kit::test]
fn the_ages_of_chats_change_at_midnight(cx: &mut TestAppContext) {
    let (mut screen, clock) = at_clock("2026-06-17T23:59:30+00:00[UTC]", cx);
    let list = vec![last_active("Webhooks", "2026-06-17T12:00:00Z")];
    screen.runtime.connect(list, cx);
    assert!(screen.sees("Today", cx));

    clock.replace("2026-06-18T00:00:00+00:00[UTC]".parse().unwrap());
    cx.background_executor
        .advance_clock(Duration::from_secs(30));
    assert!(screen.sees("Yesterday", cx));
    assert!(!screen.sees("Today", cx));
}

#[gpui_kit::test]
fn a_message_moves_its_chat_to_today(cx: &mut TestAppContext) {
    let (mut screen, _) = at_clock("2026-06-17T12:00:00+00:00[UTC]", cx);
    let list = vec![
        last_active("Webhooks", "2026-06-16T12:00:00Z"),
        last_active("Tablets", "2026-06-15T12:00:00Z"),
    ];
    screen.runtime.connect(list, cx);
    screen.click("Tablets", cx);
    assert!(!screen.sees("Today", cx));

    screen.act(cx, |window, cx| {
        window.input("Hello", cx);
        window.press("enter", cx);
    });

    assert!(!screen.sees("Previous 7 days", cx));
    assert_in_order(&screen, &["Today", "Tablets", "Yesterday", "Webhooks"], cx);
}

#[gpui_kit::test]
fn the_archived_chats_have_a_list_of_their_own(cx: &mut TestAppContext) {
    let (mut screen, _) = at_clock("2026-06-17T12:00:00+00:00[UTC]", cx);
    let archived = |title: &str, at: &str| ChatSummary {
        archived: true,
        ..last_active(title, at)
    };
    let list = vec![
        last_active("Webhooks", "2026-06-17T10:00:00Z"),
        archived("Heat pumps", "2026-05-01T10:00:00Z"),
        archived("Invoices", "2026-06-16T10:00:00Z"),
    ];
    screen.runtime.connect(list, cx);
    assert!(!screen.sees("Invoices", cx));

    screen.tab_to("Archived", cx);
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(!screen.sees("Webhooks", cx));
    assert!(!screen.sees("Runtime settings", cx));
    assert_in_order(&screen, &["Yesterday", "Invoices", "May", "Heat pumps"], cx);

    screen.click("Invoices", cx);
    assert!(screen.sees("Heat pumps", cx));
    screen.click("Restore", cx);
    assert!(!is_listed(&screen, "Invoices", cx));
    screen.click("Back to chats", cx);
    assert_in_order(&screen, &["Webhooks", "Invoices"], cx);
}

#[gpui_kit::test]
fn the_last_of_many_chats_can_be_reached_above_the_entries_at_the_bottom(cx: &mut TestAppContext) {
    let (mut screen, _) = at_clock("2026-06-17T12:00:00+00:00[UTC]", cx);
    let list = (0..200).map(|index| ChatSummary {
        last_active: Timestamp(1_781_000_000_000 - index * 60_000),
        ..summary(&format!("Chat {index}"))
    });
    screen.runtime.connect(list.collect(), cx);
    let place = |label: &str, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.find_by_label(label).bounds())
    };
    let bottom = place("Archived", cx);

    screen.act(cx, |window, cx| {
        let far_down = ScrollDelta::Pixels(point(px(0.), px(-100_000.)));
        window.scroll("chats", far_down, cx);
    });

    let last = place("Chat 199", cx);
    assert!(last.top() > px(54.) && last.bottom() <= bottom.top());
    assert_eq!(place("Archived", cx), bottom);
    screen.click("Chat 199", cx);
    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { .. }));
}

#[gpui_kit::test]
fn the_look_is_chosen_in_the_app(cx: &mut TestAppContext) {
    let screen = Screen::new(px(1120.), cx);
    screen.click("Appearance", cx);
    screen.click("Light", cx);
    let is_dark = cx.update(|cx| ui_appearance::palette(cx).dark);
    assert!(!is_dark);

    screen.click("Close", cx);
    assert!(!screen.act(cx, |window, cx| window.has_active_dialog(cx)));
}

#[gpui_kit::test]
fn a_first_message_goes_back_to_the_message_box_with_its_image(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.act(cx, |window, cx| {
        window.input("Look", cx);
        window.press("enter", cx);
    });
    screen.runtime.updates.send(Update::Connecting).unwrap();

    screen.click("Edit", cx);
    assert!(!screen.sees("You, with an image: Look", cx));
    assert!(screen.sees("Remove image 1", cx));
}

/// Sends "Look" with an image in a chat, where it waits for its turn.
fn queue_look(screen: &mut Screen, cx: &mut TestAppContext) -> (ChatId, PromptId) {
    let chat = open_with_routes(screen, cx);
    screen.click("Message", cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.act(cx, |window, cx| window.input("Look", cx));
    screen.act(cx, |window, cx| window.press("enter", cx));
    let (command, answer) = screen.runtime.asked();
    let Command::SendPrompt {
        prompt, content, ..
    } = command
    else {
        panic!("not a message: {command:?}");
    };
    answer.send(Ok(Reply::Done)).unwrap();
    let queued = PromptQueued { prompt, content };
    screen.receive(entries(chat, 3, vec![queued.into()]));
    assert_eq!(draft(screen, cx), "");
    assert!(!screen.sees("Remove image 1", cx));
    (chat, prompt)
}

/// Asks for the message of `queue_look` back, and returns where to answer.
fn take_back(
    screen: &mut Screen,
    (chat, prompt): (ChatId, PromptId),
    label: &str,
    cx: &mut TestAppContext,
) -> oneshot::Sender<Answer> {
    screen.click(label, cx);
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, Command::WithdrawPrompt { chat, prompt });
    answer
}

#[gpui_kit::test]
fn a_message_taken_back_can_be_changed_and_sent_again(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (chat, prompt) = queue_look(&mut screen, cx);
    let answer = take_back(&mut screen, (chat, prompt), "Take back", cx);
    assert!(!screen.sees("You, with an image: Look", cx));

    let by = WithdrawnBy::Person;
    screen.receive(entries(
        chat,
        4,
        vec![PromptWithdrawn { prompt, by }.into()],
    ));
    answer.send(Ok(Reply::Done)).unwrap();
    assert_eq!(draft(&screen, cx), "Look");
    assert!(screen.sees("Remove image 1", cx));
    assert!(!screen.sees("Remove image 2", cx));

    screen.act(cx, |window, cx| window.press("enter", cx));
    let (command, _answer) = screen.runtime.asked();
    let Command::SendPrompt { content, .. } = command else {
        panic!("not a message: {command:?}");
    };
    let sent = Message::read(&content);
    assert_eq!((sent.text.as_str(), sent.images.len()), ("Look", 1));
}

#[gpui_kit::test]
fn a_message_taken_back_goes_above_what_is_written(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let queued = queue_look(&mut screen, cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.act(cx, |window, cx| window.input("And this", cx));

    let answer = take_back(&mut screen, queued, "Take back", cx);
    answer.send(Ok(Reply::Done)).unwrap();
    assert_eq!(draft(&screen, cx), "Look\n\nAnd this");
    assert!(screen.sees("Remove image 2", cx));
    assert!(!screen.sees("Remove image 3", cx));
}

#[gpui_kit::test]
fn a_message_taken_back_waits_in_its_own_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let queued = queue_look(&mut screen, cx);
    let answer = take_back(&mut screen, queued, "Take back", cx);
    screen.click("New chat", cx);
    answer.send(Ok(Reply::Done)).unwrap();
    assert_eq!(draft(&screen, cx), "");
    assert!(!screen.sees("Remove image 1", cx));

    screen.click("Older, No Group", cx);
    assert_eq!(draft(&screen, cx), "Look");
    assert!(screen.sees("Remove image 1", cx));
}

#[gpui_kit::test]
fn a_message_that_the_agent_accepted_is_not_put_back(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (chat, prompt) = queue_look(&mut screen, cx);
    let answer = take_back(&mut screen, (chat, prompt), "Take back", cx);
    let accepted = PromptAccepted {
        prompt,
        message_id: "1".to_owned(),
    };
    screen.receive(entries(chat, 4, vec![accepted.into()]));
    answer.send(refused("The agent has it")).unwrap();

    assert!(screen.sees("You, with an image: Look", cx));
    assert_eq!(draft(&screen, cx), "");
    assert!(!screen.sees("Remove image 1", cx));
}

fn assert_put_back_only_by_trying_again(failed: Answer, cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let queued = queue_look(&mut screen, cx);
    let answer = take_back(&mut screen, queued, "Take back", cx);
    assert_eq!(draft(&screen, cx), "");
    answer.send(failed).unwrap();
    assert!(screen.sees("Take back", cx));
    assert_eq!(draft(&screen, cx), "");
    assert!(!screen.sees("Remove image 1", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    let answer = take_back(&mut screen, queued, "Try again", cx);
    answer.send(Ok(Reply::Done)).unwrap();
    assert_eq!(draft(&screen, cx), "Look");
    assert!(screen.sees("Remove image 1", cx));
}

#[gpui_kit::test]
fn a_message_that_runtime_keeps_is_not_put_back(cx: &mut TestAppContext) {
    assert_put_back_only_by_trying_again(refused("Not now"), cx);
}

#[gpui_kit::test]
fn a_message_is_not_put_back_when_the_connection_is_lost(cx: &mut TestAppContext) {
    assert_put_back_only_by_trying_again(Err(RequestError::Disconnected), cx);
}

#[gpui_kit::test]
fn an_agent_that_takes_no_images_is_not_sent_any(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let agent = HarnessSummary {
        takes_images: false,
        ..claude(None, HarnessState::Ready)
    };
    screen.offer(vec![agent], cx);
    set_network(&mut screen, &[routes().0], cx);
    screen.click("Route: Everyday", cx);
    screen.click("Everyday: small", cx);
    screen.click("Large, Claude Code", cx);
    screen.paste(red_image(ImageFormat::Png), cx);
    screen.act(cx, |window, cx| {
        window.input("Look", cx);
        window.press("enter", cx);
    });
    let problem = "Claude Code doesn't take images. Remove them to send the message";
    assert!(screen.sees(problem, cx));

    screen.click("Remove image 1", cx);
    screen.act(cx, |window, cx| window.press("enter", cx));
    assert!(screen.sees("You: Look", cx));
}

fn found(chat: ChatId, source: Source, position: u64, extract: &str) -> Found {
    let start = extract.find("herons").unwrap();
    Found {
        chat,
        source,
        entry: Mark {
            position: Position(position),
            term: Term::FIRST,
        },
        at: Timestamp(0),
        extract: Extract {
            text: extract.to_owned(),
            matches: std::iter::once(start..start + "herons".len()).collect(),
        },
    }
}

fn searched(screen: &mut Screen, cx: &mut TestAppContext) -> oneshot::Sender<Answer> {
    cx.run_until_parked();
    let mut newest = None;
    while let Ok(request) = screen.runtime.requests.try_recv() {
        if let Request::Command {
            command: Command::SearchChats { .. },
            answer,
        } = request
        {
            newest = Some(answer);
        }
    }

    newest.unwrap()
}

fn search_for(screen: &mut Screen, text: &str, cx: &mut TestAppContext) -> oneshot::Sender<Answer> {
    screen.click("Search chats", cx);
    screen.act(cx, |window, cx| window.input(text, cx));
    searched(screen, cx)
}

fn answer_with(answer: oneshot::Sender<Answer>, finds: Vec<Found>) {
    answer.send(Ok(Reply::Found(finds))).unwrap();
}

fn two_chats(screen: &mut Screen, cx: &mut TestAppContext) -> (ChatId, ChatId) {
    let (older, newer) = (summary("Older"), summary("Newer"));
    let chats = (older.chat, newer.chat);
    screen.runtime.connect(vec![older, newer], cx);
    chats
}

#[gpui_kit::test]
fn finds_take_the_place_of_the_chats_until_the_search_is_cleared(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);

    let answer = search_for(&mut screen, "herons", cx);
    let finds = vec![
        found(older, Source::Person, 1, "count the herons"),
        found(older, Source::Agent, 2, "two herons"),
    ];
    answer_with(answer, finds);

    assert!(screen.sees("You: count the herons", cx));
    assert!(screen.sees("Agent: two herons", cx));
    assert!(!is_listed(&screen, "Newer", cx));
    screen.click("Clear search", cx);
    assert!(is_listed(&screen, "Newer", cx));
    assert!(!screen.sees("You: count the herons", cx));
}

fn tab_to_the_first_find(screen: &Screen, cx: &mut TestAppContext) {
    screen.tab_to("Clear search", cx);
    screen.act(cx, |window, cx| window.press("tab", cx));
    screen.act(cx, |window, cx| window.press("tab", cx));
}

fn escape_brings_the_list_back(go: fn(&Screen, &mut TestAppContext), cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);

    go(&screen, cx);
    screen.act(cx, |window, cx| window.press("escape", cx));

    assert!(is_listed(&screen, "Newer", cx));
    let field = screen.act(cx, |window, _| {
        window.find_by_label("Search chats").focused()
    });
    assert_eq!(field, Some(true));
}

#[gpui_kit::test]
fn escape_in_the_field_brings_the_list_back(cx: &mut TestAppContext) {
    escape_brings_the_list_back(|screen, cx| screen.tab_to("Search chats", cx), cx);
}

#[gpui_kit::test]
fn escape_on_a_find_brings_the_list_back(cx: &mut TestAppContext) {
    escape_brings_the_list_back(tab_to_the_first_find, cx);
}

#[gpui_kit::test]
fn an_older_search_that_is_answered_last_is_not_shown(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, newer) = two_chats(&mut screen, cx);
    let first = search_for(&mut screen, "her", cx);
    let second = search_for(&mut screen, "ons", cx);

    answer_with(second, vec![found(newer, Source::Person, 1, "new herons")]);
    cx.run_until_parked();
    answer_with(first, vec![found(older, Source::Person, 1, "old herons")]);

    assert!(screen.sees("You: new herons", cx));
    assert!(!screen.sees("You: old herons", cx));
}

#[gpui_kit::test]
fn a_search_answered_after_the_field_was_cleared_shows_nothing(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);

    screen.click("Clear search", cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);

    assert!(!screen.sees("You: herons", cx));
    assert!(is_listed(&screen, "Newer", cx));
}

#[gpui_kit::test]
fn the_finds_stay_until_the_next_search_is_answered(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, newer) = two_chats(&mut screen, cx);
    let first = search_for(&mut screen, "her", cx);
    assert!(is_listed(&screen, "Newer", cx));
    answer_with(first, vec![found(older, Source::Person, 1, "old herons")]);

    let second = search_for(&mut screen, "ons", cx);
    assert!(screen.sees("You: old herons", cx));
    answer_with(second, vec![found(newer, Source::Person, 1, "new herons")]);

    assert!(screen.sees("You: new herons", cx));
    assert!(!screen.sees("You: old herons", cx));
}

fn thirty_turns() -> Vec<Event> {
    let turns = (0..30).flat_map(|turn| {
        let prompt = PromptId::generate();
        let content = json!([{ "type": "text", "text": format!("question {turn}") }]);
        let chunk = json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "s", "update": {
                "sessionUpdate": "agent_message_chunk", "messageId": format!("m{turn}"),
                "content": { "type": "text", "text": "A line.\n\n".repeat(8) }
            } }
        });
        [
            Event::from(PromptQueued {
                prompt,
                content: RawJson::of(&content).unwrap(),
            }),
            Event::from(PromptAccepted {
                prompt,
                message_id: format!("u{turn}"),
            }),
            Event::from(AcpMessage {
                from: AcpSide::Agent,
                message: RawJson::of(&chunk).unwrap(),
            }),
            Event::from(TurnEnded {
                outcome: TurnOutcome::Finished,
                tokens: None,
            }),
        ]
    });
    turns.collect()
}

fn message_place(
    screen: &Screen,
    label: &str,
    cx: &mut TestAppContext,
) -> Option<(Pixels, Pixels)> {
    screen.act(cx, |window, _| {
        let mut found = window.find_all_by_label(label).into_iter();
        let message = found.find(|element| element.role() == Some(Role::Article))?;
        let bounds = message.bounds();
        Some((bounds.top(), bounds.bottom()))
    })
}

fn open_find(source: Source, position: u64, cx: &mut TestAppContext) -> Screen {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(older, source, position, "herons")]);
    let row = match source {
        Source::Person => "You: herons",
        _ => "Agent: herons",
    };
    screen.click(row, cx);
    let (command, answer) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { chat, .. } if chat == older));
    let mut history = thirty_turns();
    let newest = Mark {
        position: Position(history.len() as u64),
        term: Term::FIRST,
    };
    let following = Reply::Following {
        newest: Some(newest),
        status: Status::Idle,
        progress: None,
        context: None,
    };
    answer.send(Ok(following)).unwrap();
    let rest = history.split_off(20);
    screen.receive(entries(older, 1, history));
    cx.run_until_parked();
    screen.receive(entries(older, 21, rest));
    screen
}

#[gpui_kit::test]
fn a_find_of_the_person_opens_its_chat_at_that_message(cx: &mut TestAppContext) {
    let screen = open_find(Source::Person, 41, cx);

    let (top, _) = message_place(&screen, "You: question 10", cx).unwrap();

    assert!(top >= px(54.) && top < px(120.), "it is at {top:?}");
    assert!(message_place(&screen, "You: question 29", cx).is_none());
}

#[gpui_kit::test]
fn a_find_of_the_agent_opens_its_chat_at_that_message(cx: &mut TestAppContext) {
    let screen = open_find(Source::Agent, 43, cx);

    let (next, _) = message_place(&screen, "You: question 11", cx).unwrap();
    let before = message_place(&screen, "You: question 10", cx);

    assert!(next > px(54.) && next < px(500.), "it is at {next:?}");
    assert!(before.is_none_or(|(_, bottom)| bottom <= px(54.)));
}

#[gpui_kit::test]
fn an_archived_chat_is_found_and_opened(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let stored = ChatSummary {
        archived: true,
        ..summary("Stored")
    };
    let chat = stored.chat;
    screen.runtime.connect(vec![stored], cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(chat, Source::Person, 1, "herons")]);

    screen.click("You: herons", cx);

    let (command, _) = screen.runtime.asked();
    let from = FollowFrom::Newest(200);
    assert_eq!(command, Command::Follow { chat, from });
    assert!(screen.sees("Restore", cx));
}

#[gpui_kit::test]
fn the_finds_of_a_deleted_chat_go_away(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);
    assert!(screen.sees("You: herons", cx));

    screen.receive(FromServer::ChatGone { chat: older });

    assert!(!screen.sees("You: herons", cx));
    assert!(screen.sees("Nothing found for “herons”", cx));
}

#[gpui_kit::test]
fn a_find_of_a_chat_that_is_gone_says_that_it_cannot_be_opened(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);
    screen.click("You: herons", cx);
    let (_, following) = screen.runtime.asked();

    let gone = CommandError {
        reason: ErrorReason::ChatNotFound,
        message: "There is no such chat".to_owned(),
    };
    following.send(Err(RequestError::Refused(gone))).unwrap();

    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);
    assert!(screen.sees("New chat", cx));
    assert!(screen.sees("Message", cx));
}

#[gpui_kit::test]
fn a_find_of_a_chat_of_another_app_is_not_shown(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);

    let elsewhere = found(ChatId::generate(), Source::Person, 1, "herons");
    answer_with(answer, vec![elsewhere]);

    assert!(!screen.sees("You: herons", cx));
    assert!(screen.sees("Nothing found for “herons”", cx));
}

#[gpui_kit::test]
fn a_failed_search_says_why_and_can_be_tried_again(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer.send(refused("The index is being built")).unwrap();
    assert!(screen.sees("The search failed. The index is being built", cx));

    screen.click("Try again", cx);
    let again = searched(&mut screen, cx);
    answer_with(again, vec![found(older, Source::Person, 1, "herons")]);

    assert!(screen.sees("You: herons", cx));
}

#[gpui_kit::test]
fn a_find_can_be_searched_for_and_opened_with_the_keyboard(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let (older, _) = two_chats(&mut screen, cx);
    screen.tab_to("Message", cx);

    screen.act(cx, |window, cx| window.press("ctrl-f", cx));
    screen.act(cx, |window, cx| window.input("herons", cx));
    let answer = searched(&mut screen, cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);
    tab_to_the_first_find(&screen, cx);
    screen.act(cx, |window, cx| window.press("enter", cx));

    let (command, _) = screen.runtime.asked();
    assert!(matches!(command, Command::Follow { chat, .. } if chat == older));
    let find = screen.act(cx, |window, _| {
        window.find_by_label("You: herons").selected()
    });
    assert_eq!(find, Some(true));
}

#[gpui_kit::test]
fn a_narrow_window_finds_and_opens_a_chat_and_keeps_the_finds(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(360.), cx);
    let title = "Herons ".repeat(20).trim_end().to_owned();
    let chat = summary(&title);
    let id = chat.chat;
    screen.runtime.connect(vec![chat], cx);
    screen.tab_to("Message", cx);

    screen.act(cx, |window, cx| window.press("ctrl-f", cx));
    screen.act(cx, |window, cx| window.input("herons", cx));
    let answer = searched(&mut screen, cx);
    let extract = format!("herons{}", "x".repeat(150));
    let row = format!("You: {extract}");
    answer_with(answer, vec![found(id, Source::Person, 1, &extract)]);

    assert_fits(&screen, &[&row], cx);
    assert_fits(&screen, &[&title], cx);
    screen.click(&row, cx);
    assert!(!screen.sees(&row, cx));
    screen.click("Chats", cx);
    assert!(screen.sees(&row, cx));
}

#[gpui_kit::test]
fn the_list_is_where_it_was_after_a_search(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let list = (0..200).map(|index| ChatSummary {
        last_active: Timestamp(1_781_000_000_000 - index * 60_000),
        ..summary(&format!("Chat {index}"))
    });
    screen.runtime.connect(list.collect(), cx);
    screen.act(cx, |window, cx| {
        let down = ScrollDelta::Pixels(point(px(0.), px(-100_000.)));
        window.scroll("chats", down, cx);
    });
    let place = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| window.find_by_label("Chat 199").bounds())
    };
    let before = place(&screen, cx);

    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, Vec::new());
    assert!(screen.sees("Nothing found for “herons”", cx));
    screen.click("Clear search", cx);

    assert_eq!(place(&screen, cx), before);
}

#[gpui_kit::test]
fn a_slow_search_shows_that_it_is_waiting_after_half_a_second(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    two_chats(&mut screen, cx);
    let first = search_for(&mut screen, "her", cx);

    cx.executor().advance_clock(Duration::from_millis(499));
    assert!(!screen.sees("Searching", cx));
    cx.executor().advance_clock(Duration::from_millis(1));
    assert!(screen.sees("Searching", cx));

    let answer = search_for(&mut screen, "ons", cx);
    assert!(!screen.sees("Searching", cx));
    answer_with(first, Vec::new());
    cx.executor().advance_clock(Duration::from_millis(499));
    assert!(!screen.sees("Searching", cx));
    cx.executor().advance_clock(Duration::from_millis(1));
    assert!(screen.sees("Searching", cx));
    answer_with(answer, Vec::new());

    assert!(!screen.sees("Searching", cx));
}

#[gpui_kit::test]
fn a_search_asks_for_the_newest_finds_in_the_chats_of_this_app(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    two_chats(&mut screen, cx);

    screen.click("Search chats", cx);
    screen.act(cx, |window, cx| window.input("  herons ", cx));

    let (command, _) = screen.runtime.asked();
    let asked = Command::SearchChats {
        text: "herons".to_owned(),
        tags: [Tag::new("chat")].into(),
        limit: 200,
    };
    assert_eq!(command, asked);
}

#[gpui_kit::test]
fn back_closes_a_sheet_then_a_page_and_then_leaves_a_phone(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    assert!(screen.sees("Older", cx));

    choose(&screen, &["More", "Appearance", "Times: Relative"], cx);
    assert!(screen.sees("Absolute", cx));
    assert!(!screen.sees("Older", cx));

    assert!(screen.go_back(cx));
    assert!(!screen.sees("Absolute", cx));
    assert!(screen.sees("Times: Relative", cx));
    assert!(screen.go_back(cx));
    assert!(!screen.sees("Times: Relative", cx));
    assert!(screen.sees("Older", cx));
    assert!(!screen.go_back(cx));
}

#[gpui_kit::test]
fn a_chat_found_on_a_phone_goes_back_to_the_search(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let (older, _) = two_chats(&mut screen, cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(older, Source::Person, 1, "herons")]);
    screen.click("You: herons", cx);
    assert!(screen.sees("More for this chat", cx));

    screen.click("Back to the search", cx);
    assert!(!screen.sees("More for this chat", cx));
    assert!(screen.sees("You: herons", cx));
    screen.click("Back to chats", cx);
    assert!(screen.sees("New chat", cx));
}

/// Moves a finger sideways from the middle of this, in two steps, and lets go.
fn swipe(screen: &Screen, label: &str, by: f32, cx: &mut TestAppContext) {
    let middle = |window: &mut Window| window.find_by_label(label).bounds().center();
    let position = screen.act(cx, |window, _| middle(window));
    let steps = [
        (TouchPhase::Started, by.signum() * 10.),
        (TouchPhase::Moved, by),
        (TouchPhase::Ended, 0.),
    ];
    for (touch_phase, by) in steps {
        let finger = ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(by), px(0.))),
            touch_phase,
            source: ScrollSource::Touch,
            ..ScrollEvent::default()
        };
        screen.act(cx, |window, cx| {
            window.dispatch_event(PlatformInput::Scroll(finger), cx);
        });
        cx.executor().advance_clock(Duration::from_millis(200));
    }
}

#[gpui_kit::test]
fn a_finger_to_the_right_leaves_a_chat_on_a_phone(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    screen.click("Older", cx);
    assert!(!screen.sees("New chat", cx));

    swipe(&screen, "Message", 250., cx);

    assert!(screen.sees("New chat", cx));
    assert!(!screen.sees("More for this chat", cx));
}

#[gpui_kit::test]
fn a_chat_is_archived_to_the_left_on_a_phone_and_comes_back(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older.clone()], cx);

    swipe(&screen, "Older", -200., cx);
    let (command, answer) = screen.runtime.asked();
    let archived = true;
    assert_eq!(command, Command::SetArchived { chat, archived });
    answer.send(Ok(Reply::Done)).unwrap();
    screen.receive(FromServer::ChatChanged(ChatSummary { archived, ..older }));
    assert!(!screen.sees("Older", cx));

    screen.click("Undo", cx);
    let (command, _answer) = screen.runtime.asked();
    let archived = false;
    assert_eq!(command, Command::SetArchived { chat, archived });
    assert!(screen.sees("Older", cx));
    assert!(!screen.sees("Undo", cx));
}

#[gpui_kit::test]
fn a_held_chat_shows_its_menu_on_a_phone(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    screen.runtime.connect(vec![summary("Older")], cx);

    screen.act(cx, |window, cx| {
        let position = window.find_by_label("Older").bounds().center();
        let held = LongPressEvent {
            phase: TouchPhase::Started,
            start_position: position,
            position,
        };
        window.dispatch_event(PlatformInput::LongPress(held), cx);
    });

    assert!(screen.sees("Archive", cx));
    assert!(screen.sees("Delete", cx));
    assert!(screen.go_back(cx));
    assert!(!screen.sees("Delete", cx));
    assert!(screen.sees("New chat", cx));
}

/// Each of these is big enough for a finger, and none reaches over the side of the phone.
fn assert_for_fingers(screen: &Screen, labels: &[&str], cx: &mut TestAppContext) {
    for label in labels {
        let place = screen.act(cx, |window, _| window.find_by_label(label).bounds());
        assert!(place.size.width >= px(48.), "{label} is {:?}", place.size);
        assert!(place.size.height >= px(48.), "{label} is {:?}", place.size);
        assert!(
            place.left() >= px(0.),
            "{label} starts at {:?}",
            place.left()
        );
        assert!(
            place.right() <= px(360.),
            "{label} ends at {:?}",
            place.right()
        );
    }
}

#[gpui_kit::test]
fn what_a_finger_reaches_for_on_a_phone_is_big_enough_and_fits(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let archived = ChatSummary {
        archived: true,
        ..summary("Old plans")
    };
    let chats = vec![summary(LONG_TITLE), archived];
    screen.runtime.connect(chats, cx);
    let list = ["More", "Search chats", LONG_TITLE, "New chat"];
    assert_for_fingers(&screen, &list, cx);

    screen.click("More", cx);
    assert_for_fingers(&screen, &["Archived", "Appearance"], cx);
    screen.click("Archived", cx);
    let archived = ["Back to chats", "Old plans", "Restore Old plans"];
    assert_for_fingers(&screen, &archived, cx);
    screen.go_back(cx);

    choose(&screen, &["More", "Appearance"], cx);
    assert_for_fingers(&screen, &["Back to chats", "Times: Relative"], cx);
    screen.go_back(cx);

    screen.click("Search chats", cx);
    assert_for_fingers(&screen, &["Back to chats"], cx);
    screen.go_back(cx);

    screen.click(LONG_TITLE, cx);
    assert_for_fingers(&screen, &["Back to chats", "More for this chat"], cx);
}

#[gpui_kit::test]
fn the_sheet_of_the_route_on_a_phone_has_the_machine_and_the_sandbox(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    write_in_workshop(&mut screen, cx);
    screen.click("New chat", cx);

    screen.click("Route: Everyday", cx);
    assert!(screen.sees("willow, Offline", cx));
    assert!(!screen.sees("No sandbox", cx));
    screen.click("orion", cx);
    screen.click("Message", cx);
    let start = start(&mut screen, cx);

    assert_eq!(start.place.machine, Some(MachineId::new("orion-id")));
    assert_eq!(start.folder, ChatFolder::Throwaway);
}

#[gpui_kit::test]
fn a_phone_that_may_change_settings_chooses_the_sandbox(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    write_in_workshop(&mut screen, cx);
    let phone = Machine {
        name: "phone".to_owned(),
        role: MachineRole::Viewer,
        can_change_settings: true,
        vnc: false,
    };
    let id = SettingId::Machine(MachineId::new("phone-id"));
    screen
        .runtime
        .settings
        .push((id, RawJson::of(&phone).unwrap()));
    change_network(&mut screen, cx);

    choose(&screen, &["New chat", "Route: Everyday", "No sandbox"], cx);
    screen.click("Route: Everyday", cx);
    screen.click("Web search", cx);
    assert!(screen.sees("No sandbox", cx));
    screen.go_back(cx);
    screen.click("Message", cx);
    let start = start(&mut screen, cx);

    assert_eq!(start.place.policy, Some(GroupPolicy::None));
    assert_eq!(start.limits.web_search, Some(false));
}

#[gpui_kit::test]
fn a_chat_on_a_phone_goes_on_with_the_route_of_the_sheet(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let (everyday, heavy) = routes();
    in_network(&mut screen, &[everyday, heavy], cx);
    let older = summary("Older");
    let chat = older.chat;
    let created = ChatCreated {
        group: None,
        folder: older.folder.clone(),
        tags: BTreeSet::new(),
        route: None,
        agent: None,
        limits: Default::default(),
    };
    screen.receive(FromServer::ChatChanged(older));
    screen.click("Older, No Group", cx);
    screen.runtime.asked();
    screen.receive(entries(chat, 1, vec![created.into(), starting()]));

    screen.click("Route: Everyday", cx);
    screen.click("Heavy work, Large", cx);

    let (command, _answer) = screen.runtime.asked();
    assert_eq!(command, set_route(chat, heavy, None).0);
    assert!(screen.sees("Route: Heavy work", cx));
    assert!(!screen.sees("Heavy work, Large", cx));
}

#[gpui_kit::test]
fn a_tool_is_allowed_for_the_chat_from_a_sheet(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let older = summary("Older");
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    screen.click("Older", cx);
    screen.runtime.asked();
    screen.receive(asks_to_allow(chat, &FOR_A_TOOL));

    screen.click("More ways to allow", cx);
    screen.click("Allow for this chat", cx);

    assert_answered_with(&mut screen, "2", cx);
}

#[gpui_kit::test]
fn a_phone_without_a_connection_says_so_above_the_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    let reason = "No connection to your network";
    screen.lose(reason, None);
    assert!(screen.sees(reason, cx));
    screen.click("Older", cx);
    assert!(screen.sees(reason, cx));

    screen.runtime.updates.send(Update::Connected).unwrap();
    assert!(!screen.sees(reason, cx));
}

#[gpui_kit::test]
fn a_network_that_is_newer_than_the_phone_offers_the_new_app(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    screen.runtime.connect(vec![summary("Older")], cx);
    let reason = "Update this app";
    let newer = Update::OtherServer(Lost {
        reason: reason.to_owned(),
        remedy: None,
    });
    screen.runtime.updates.send(newer).unwrap();

    screen.click(reason, cx);

    let opened = cx.opened_url().unwrap();
    assert!(opened.ends_with("/mycelium-chats.apk"), "{opened}");
}

#[gpui_kit::test]
fn the_list_on_a_phone_offers_a_newer_app_that_is_out(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    in_network(&mut screen, &[routes().0], cx);
    screen.click("More", cx);
    assert!(!screen.sees("Update to 999.10.0", cx));

    let atlas = screen.runtime.machines.first_mut().unwrap();
    atlas.version = Some("999.9.0".to_owned());
    atlas.updates = Some(UpdateStatus {
        installed: Installed::Download,
        newer: Some("999.10.0".to_owned()),
        state: UpdateState::Idle,
    });
    change_network(&mut screen, cx);
    screen.click("Update to 999.10.0", cx);

    let opened = cx.opened_url().unwrap();
    assert!(opened.ends_with("/mycelium-chats.apk"), "{opened}");
}

#[gpui_kit::test]
fn an_archived_chat_is_restored_on_a_phone(cx: &mut TestAppContext) {
    let mut screen = Screen::on_phone(cx);
    let older = ChatSummary {
        archived: true,
        ..summary("Older")
    };
    let chat = older.chat;
    screen.runtime.connect(vec![older], cx);
    choose(&screen, &["More", "Archived", "Restore Older"], cx);

    let (command, _answer) = screen.runtime.asked();
    let archived = false;
    assert_eq!(command, Command::SetArchived { chat, archived });
    assert!(screen.sees("No archived chats", cx));
}

/// A node that holds a long chat, and sends of it what a client asks for.
struct LongChat {
    summary: ChatSummary,
    log: Vec<Entry>,
    /// The entries where what goes on for long began.
    beginnings: Vec<u64>,
    knows_parts: bool,
}

impl LongChat {
    fn new(log: Vec<Entry>) -> Self {
        Self {
            summary: summary("Older"),
            log,
            beginnings: Vec::new(),
            knows_parts: true,
        }
    }

    fn of_messages(count: usize) -> Self {
        Self::new(messages(1, count))
    }

    fn open(&self, screen: &mut Screen, cx: &mut TestAppContext) {
        screen.runtime.connect(vec![self.summary.clone()], cx);
        if !is_listed(screen, "Older", cx) {
            screen.click("Chats", cx);
        }

        screen.click("Older", cx);
    }

    fn newest(&self) -> Mark {
        self.log.last().unwrap().mark()
    }

    fn before(&self, end: usize, count: usize) -> (Vec<Entry>, runtime_protocol::command::Context) {
        let start = end.saturating_sub(count);
        let counts = |entry: &&Entry| {
            entry.kind == "chat_created" || self.beginnings.contains(&entry.position.0)
        };
        let context = runtime_protocol::command::Context {
            entries: self.log[..start].iter().filter(counts).cloned().collect(),
            has_earlier: start > 0,
        };
        (self.log[start..end].to_vec(), context)
    }

    /// Answers what the app asks for next about this chat. Calls `between` whenever the
    /// person could see something new.
    fn answer(
        &self,
        screen: &mut Screen,
        cx: &mut TestAppContext,
        mut between: impl FnMut(&Screen, &mut TestAppContext),
    ) -> Command {
        cx.run_until_parked();
        let (command, answer) = screen.runtime.asked();
        let chat = self.summary.chat;
        let following = |context| Reply::Following {
            newest: Some(self.newest()),
            status: Status::Idle,
            progress: None,
            context,
        };
        match command {
            Command::Follow {
                from: FollowFrom::Newest(count),
                ..
            } => {
                let count = usize::try_from(count).unwrap();
                let (entries, context) = self.before(self.log.len(), count);
                let context = self.knows_parts.then_some(context);
                answer.send(Ok(following(context))).unwrap();
                between(screen, cx);
                screen.receive(FromServer::Entries { chat, entries });
                between(screen, cx);
            }
            Command::Follow {
                from: FollowFrom::Start,
                ..
            } => {
                answer.send(Ok(following(None))).unwrap();
                for page in self.log.chunks(500) {
                    let entries = page.to_vec();
                    screen.receive(FromServer::Entries { chat, entries });
                    between(screen, cx);
                }
            }
            Command::ReadEarlier {
                before,
                count,
                back_to,
                ..
            } => {
                let end = usize::try_from(before.position.0).unwrap() - 1;
                let back =
                    back_to.map_or(0, |to| end + 1 - usize::try_from(to.position.0).unwrap());
                let count = usize::try_from(count).unwrap().max(back);
                let (entries, context) = self.before(end, count);
                let earlier = Earlier { entries, context };
                answer.send(Ok(Reply::Earlier(earlier))).unwrap();
                between(screen, cx);
            }
            _ => panic!("not about a chat: {command:?}"),
        }

        command
    }
}

fn created() -> Event {
    let created = ChatCreated {
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        agent: None,
        limits: Default::default(),
    };
    created.into()
}

/// How a chat with this many messages began. They take different heights.
fn messages(first: u64, count: usize) -> Vec<Entry> {
    let messages = (1..=count).flat_map(|number| {
        let prompt = PromptId::generate();
        let text = format!("Heron {number}{}", " and on".repeat(number * 37 % 90));
        let content = RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap();
        let message_id = format!("u{number}");
        let accepted = PromptAccepted { prompt, message_id };
        [
            Event::from(PromptQueued { prompt, content }),
            accepted.into(),
        ]
    });
    log(first, [created()].into_iter().chain(messages).collect())
}

/// The messages of a `LongChat` that the window shows, and where they are.
fn herons(screen: &Screen, cx: &mut TestAppContext) -> BTreeMap<usize, Bounds<Pixels>> {
    screen.act(cx, |window, _| {
        let rows = window.find_all_by_role(Role::Article).into_iter();
        let rows = rows.filter_map(|row| {
            let text = row.label()?.strip_prefix("You: Heron ")?;
            let number = text.split(' ').next()?.parse().ok()?;
            Some((number, row.bounds()))
        });
        rows.collect()
    })
}

fn scroll_messages(screen: &Screen, by: Pixels, cx: &mut TestAppContext) {
    screen.act(cx, |window, cx| scroll(window, by, cx));
}

fn scroll(window: &mut Window, by: Pixels, cx: &mut App) {
    let messages = ScrollEvent {
        position: point(window.viewport_size().width / 2., px(300.)),
        delta: ScrollDelta::Pixels(point(px(0.), by)),
        ..ScrollEvent::default()
    };
    window.dispatch_event(PlatformInput::Scroll(messages), cx);
}

/// Scrolls up until the app asks for something.
fn scroll_until_it_asks(screen: &Screen, cx: &mut TestAppContext) {
    for _ in 0..200 {
        cx.run_until_parked();
        if !screen.runtime.requests.is_empty() {
            return;
        }

        scroll_messages(screen, px(300.), cx);
    }

    panic!("nothing was asked for");
}

fn nothing(_: &Screen, _: &mut TestAppContext) {}

#[gpui_kit::test]
fn a_long_chat_opens_at_its_newest_message_in_one_step(cx: &mut TestAppContext) {
    for width in [360., 1120.] {
        let mut screen = Screen::new(px(width), cx);
        let chat = LongChat::of_messages(600);
        chat.open(&mut screen, cx);
        let mut drawn = Vec::new();

        chat.answer(&mut screen, cx, |screen, cx| {
            drawn.push(herons(screen, cx));
            cx.executor().advance_clock(Duration::from_millis(400));
        });

        let first = drawn.iter().find(|rows| !rows.is_empty()).unwrap();
        assert!(first.contains_key(&600), "{:?}", first.keys());
        let oldest = drawn.iter().filter_map(|rows| rows.keys().next()).min();
        assert!(oldest.unwrap() > &570, "{oldest:?}");
        assert!(screen.runtime.requests.is_empty());
    }
}

#[gpui_kit::test]
fn what_is_read_stays_in_place_while_older_messages_come(cx: &mut TestAppContext) {
    for width in [360., 1120.] {
        let mut screen = Screen::new(px(width), cx);
        let chat = LongChat::of_messages(260);
        chat.open(&mut screen, cx);
        chat.answer(&mut screen, cx, nothing);

        for first in [161, 61] {
            scroll_until_it_asks(&screen, cx);
            let before = herons(&screen, cx);
            assert!(before.keys().next().unwrap() >= &first);

            let asked = chat.answer(&mut screen, cx, nothing);
            let position = Position(2 * first as u64);
            assert!(
                matches!(asked, Command::ReadEarlier { before, count: 200, back_to: None, .. } if before.position == position),
                "{asked:?}"
            );
            assert_eq!(herons(&screen, cx), before);

            scroll_messages(&screen, px(50.), cx);
            let after = herons(&screen, cx);
            let moved = before.iter().filter_map(|(row, was)| {
                let now = after.get(row)?;
                Some(now.top() - was.top())
            });
            let moved: Vec<_> = moved.collect();
            assert!(!moved.is_empty());
            assert!(moved.iter().all(|by| *by == px(50.)), "{moved:?}");
        }

        for _ in 0..200 {
            scroll_messages(&screen, px(300.), cx);
        }

        assert!(herons(&screen, cx).contains_key(&1));
        assert!(screen.runtime.requests.is_empty());
    }
}

/// A test draws after everything that happens. Here the swipe comes before that, as it can on
/// a screen.
#[gpui_kit::test]
fn a_swipe_goes_on_while_older_messages_come(cx: &mut TestAppContext) {
    for width in [360., 1120.] {
        let (runtime, chats) = Runtime::new(cx);
        let mut screen = Screen::open(runtime, chats.clone(), px(width), cx);
        let chat = LongChat::of_messages(260);
        chat.open(&mut screen, cx);
        chat.answer(&mut screen, cx, nothing);

        for _ in 0..2 {
            scroll_until_it_asks(&screen, cx);
            let before = herons(&screen, cx);
            let window = screen.window;
            let swiped = Rc::new(Cell::new(px(0.)));
            let by = swiped.clone();
            let swipes = cx.update(|cx| {
                cx.observe(&chats, move |_, cx| {
                    let swipe = window.update(cx, |_, window, cx| scroll(window, px(40.), cx));
                    swipe.unwrap();
                    by.set(by.get() + px(40.));
                })
            });
            chat.answer(&mut screen, cx, nothing);
            cx.run_until_parked();
            drop(swipes);

            let after = herons(&screen, cx);
            let moved = before.iter().filter_map(|(row, was)| {
                let now = after.get(row)?;
                Some(now.top() - was.top())
            });
            let moved: Vec<_> = moved.collect();
            assert!(swiped.get() > px(0.));
            assert!(!moved.is_empty(), "{:?} {:?}", before.keys(), after.keys());
            assert!(moved.iter().all(|by| *by == swiped.get()), "{moved:?}");
        }
    }
}

#[gpui_kit::test]
fn a_chat_that_is_opened_again_shows_what_it_has_and_asks_for_what_is_new(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let mut chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    let before = herons(&screen, cx);

    screen.lose("The server was stopped", None);
    let still = herons(&screen, cx);
    assert!(before.keys().eq(still.keys()), "{still:?}");
    let after = chat.newest();
    screen.runtime.connect(vec![chat.summary.clone()], cx);
    let (command, _) = screen.runtime.asked();
    assert_eq!(
        command,
        Command::Follow {
            chat: chat.summary.chat,
            from: FollowFrom::After(after),
        }
    );
    chat.log = messages(1, 301);
    screen.receive(FromServer::Entries {
        chat: chat.summary.chat,
        entries: chat.log[601..].to_vec(),
    });

    assert!(herons(&screen, cx).contains_key(&301));
}

#[gpui_kit::test]
fn a_chat_that_lost_all_it_shows_opens_anew_at_its_newest_message(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);

    let id = chat.summary.chat;
    let to = Some(Position(101));
    screen.receive(FromServer::Rewound { chat: id, to });
    cx.run_until_parked();
    let (command, answer) = screen.runtime.asked();
    assert_eq!(command, Command::Unfollow { chat: id });
    answer.send(Ok(Reply::Done)).unwrap();
    let replaced = chat.log[101..].iter().cloned().map(|entry| Entry {
        term: Term(2),
        ..entry
    });
    let log = chat.log[..101].iter().cloned().chain(replaced).collect();
    let chat = LongChat { log, ..chat };
    let asked = chat.answer(&mut screen, cx, nothing);

    let from = FollowFrom::Newest(200);
    assert_eq!(asked, Command::Follow { chat: id, from });
    let shown = herons(&screen, cx);
    assert_eq!(shown.keys().next_back(), Some(&300));
    let refused = screen.act(cx, |window, _| window.find_all_by_role(Role::Alert).len());
    assert_eq!(refused, 0);
}

#[gpui_kit::test]
fn a_node_that_knows_no_parts_is_asked_for_the_whole_chat(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat {
        knows_parts: false,
        ..LongChat::of_messages(300)
    };
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);

    let asked = chat.answer(&mut screen, cx, nothing);
    let from = FollowFrom::Start;
    let id = chat.summary.chat;
    assert_eq!(asked, Command::Follow { chat: id, from });
    assert!(herons(&screen, cx).contains_key(&300));

    for _ in 0..200 {
        scroll_messages(&screen, px(600.), cx);
    }

    assert!(herons(&screen, cx).contains_key(&1));
    assert!(screen.runtime.requests.is_empty());
}

#[gpui_kit::test]
fn a_find_that_is_older_than_the_newest_messages_is_gone_to(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(400);
    let id = chat.summary.chat;
    screen.runtime.connect(vec![chat.summary.clone()], cx);
    let answer = search_for(&mut screen, "herons", cx);
    answer_with(answer, vec![found(id, Source::Person, 40, "herons")]);
    screen.click("You: herons", cx);
    chat.answer(&mut screen, cx, nothing);

    let asked = chat.answer(&mut screen, cx, nothing);

    let wanted = Mark {
        position: Position(40),
        term: Term::FIRST,
    };
    assert!(
        matches!(asked, Command::ReadEarlier { back_to: Some(to), .. } if to == wanted),
        "{asked:?}"
    );
    let shown = herons(&screen, cx);
    assert!(shown.contains_key(&20), "{:?}", shown.keys());
}

#[gpui_kit::test]
fn only_slow_loading_of_older_messages_shows(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    let loading = "Loading earlier messages";
    scroll_until_it_asks(&screen, cx);

    cx.executor().advance_clock(Duration::from_millis(499));
    assert!(!screen.sees(loading, cx));
    cx.executor().advance_clock(Duration::from_millis(1));
    assert!(screen.sees(loading, cx));

    chat.answer(&mut screen, cx, nothing);
    assert!(!screen.sees(loading, cx));
}

#[gpui_kit::test]
fn older_messages_that_could_not_be_loaded_are_asked_for_when_scrolling_on(
    cx: &mut TestAppContext,
) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    scroll_until_it_asks(&screen, cx);
    let before = herons(&screen, cx);

    let (_, answer) = screen.runtime.asked();
    answer.send(refused("The disk is busy")).unwrap();
    assert_eq!(herons(&screen, cx), before);
    assert!(screen.runtime.requests.is_empty());

    scroll_messages(&screen, px(20.), cx);
    assert_ne!(herons(&screen, cx), before);
    let asked = chat.answer(&mut screen, cx, nothing);
    assert!(matches!(asked, Command::ReadEarlier { .. }));
    assert!(screen.runtime.requests.is_empty());
}

#[gpui_kit::test]
fn older_messages_are_asked_for_once_when_the_connection_is_gone(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    scroll_until_it_asks(&screen, cx);

    let (_, answer) = screen.runtime.asked();
    answer.send(Err(RequestError::Disconnected)).unwrap();

    assert!(!herons(&screen, cx).is_empty());
    assert!(screen.runtime.requests.is_empty());
}

#[gpui_kit::test]
fn a_chat_whose_log_was_replaced_is_followed_again_without_an_error(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let chat = LongChat::of_messages(300);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    scroll_until_it_asks(&screen, cx);
    let before = herons(&screen, cx);

    let (_, answer) = screen.runtime.asked();
    let changed = CommandError {
        reason: ErrorReason::Changed,
        message: "The entry was replaced".to_owned(),
    };
    answer.send(Err(RequestError::Refused(changed))).unwrap();
    cx.run_until_parked();

    let (asked, _) = screen.runtime.asked();
    let from = FollowFrom::After(chat.newest());
    let id = chat.summary.chat;
    assert_eq!(asked, Command::Follow { chat: id, from });
    assert_eq!(herons(&screen, cx), before);
    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 0);
}

fn from_agent(message: &Value) -> Event {
    let message = AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(message).unwrap(),
    };
    message.into()
}

fn region_form() -> Event {
    from_agent(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "elicitation/create",
        "params": { "mode": "form", "sessionId": "s", "message": "Where should it run?",
            "requestedSchema": { "type": "object", "properties": {
                "contact": { "type": "string", "title": "Contact" }
            } } }
    }))
}

#[gpui_kit::test]
fn what_is_opened_and_filled_in_stays_so_when_older_messages_come(cx: &mut TestAppContext) {
    let mut screen = Screen::new(px(1120.), cx);
    let mut events = vec![
        tool("1", "Read webhooks.rs", "read", "completed"),
        tool("2", "Edit webhooks.rs", "edit", "completed"),
        tool("3", "Edit retries.rs", "edit", "completed"),
        tool("4", "cargo test", "execute", "failed"),
        region_form(),
    ];
    let words = (events.len()..202).map(|_| {
        from_agent(&json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": { "sessionId": "s", "update": {
                "sessionUpdate": "agent_message_chunk", "messageId": "m",
                "content": { "type": "text", "text": "on " }
            } }
        }))
    });
    events.extend(words);
    let mut history = messages(1, 20);
    history.extend(log(42, events));
    let chat = LongChat::new(history);
    chat.open(&mut screen, cx);
    chat.answer(&mut screen, cx, nothing);
    assert!(!screen.sees("Edit retries.rs, Done", cx));
    screen.click("Edited 1 file, 1 failed", cx);
    assert!(screen.sees("Edit retries.rs, Done", cx));
    screen.click("Contact", cx);
    screen.act(cx, |window, cx| window.input("sam", cx));

    let asked = chat.answer(&mut screen, cx, nothing);
    assert!(matches!(asked, Command::ReadEarlier { .. }));

    assert!(screen.sees("Edit retries.rs, Done", cx));
    let contact = screen.act(cx, |window, _| {
        let field = window.find_by_label("Contact");
        (field.value().map(ToOwned::to_owned), field.focused())
    });
    assert_eq!(contact, (Some("sam".to_owned()), Some(true)));
    scroll_messages(&screen, px(200.), cx);
    assert!(screen.sees("Read webhooks.rs, Done", cx));
    screen.click("Read 1 file, edited 2 files, 1 failed", cx);
    assert!(!screen.sees("Edit retries.rs, Done", cx));
    assert!(!screen.sees("Read webhooks.rs, Done", cx));
}

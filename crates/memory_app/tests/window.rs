#![allow(clippy::unwrap_used)]

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::Duration,
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Pixels, Role, TestAppContext, VisualTestContext, Window,
    base::Root,
    component::WindowExt,
    px, size,
    test::{TestQueryExt, TestWindowExt},
};
use jiff::{Timestamp as Moment, ZonedDateTime, tz::TimeZone};
use memory_app::{
    memories::Memories,
    mycelium::{Author, Exported, ExportedGroup, Read, Step},
    window::{self, MemoriesWindow, Programs},
};
use memory_protocol::{
    access::Level,
    connected::{AppKey, ConnectedApp},
    memory::{
        Ask, By, Change, Changed, Checked, Filed, Forgotten, Learned, Memory, MemoryId, Place,
        Question, QuestionId, Side, Tidied, TidiedId, Tidying, Used, UsedIn,
    },
    message::{Answer, Everything, FromWindow, Refused, Reply, Request, Store, ToWindow, Update},
    person,
};
use runtime_client::{self as client, Connection, Lost, Remedy};
use runtime_protocol::{
    app::{self, ChannelId},
    client::RequestError,
    command::{self, ChatSummary, Command, CommandError, ErrorReason, FromServer, MachineSummary},
    id::{ChatId, GroupId, MachineId, Timestamp},
    log::{ChatFolder, Status},
    raw::RawJson,
    settings::{Group, GroupPolicy, PlaceChoice, SettingId},
};
use tempfile::TempDir;
use tokio::sync::mpsc;

const WIDTHS: [f32; 4] = [360., 700., 1000., 1280.];

/// What the memories of the tests are about.
struct World {
    work: GroupId,
    home: GroupId,
    uploads: ChatId,
    keeper: ChatId,
    queue: Memory,
    port: Memory,
    /// Of every group.
    dates: Memory,
    sent: Update,
}

fn at(time: &str) -> Timestamp {
    let time: Moment = time.parse().unwrap();
    Timestamp(time.as_millisecond().try_into().unwrap())
}

fn now() -> ZonedDateTime {
    let now: Moment = "2026-12-28T10:00:00Z".parse().unwrap();
    now.to_zoned_datetime(TimeZone::UTC)
}

fn memory(text: &str, place: Place, subject: &str, heading: &str, learned: &str) -> Memory {
    Memory {
        id: MemoryId::generate(),
        text: text.to_owned(),
        filed: Filed {
            place,
            subject: subject.to_owned(),
            heading: heading.to_owned(),
        },
        learned: Learned {
            at: at(learned),
            by: By::Person,
            said_by_person: false,
        },
        checked: None,
        used: Used::default(),
        changes: Vec::new(),
        forgotten: None,
        imported: None,
        imported_text_from: None,
    }
}

fn world() -> World {
    let (work, home) = (GroupId::generate(), GroupId::generate());
    let (uploads, keeper) = (ChatId::generate(), ChatId::generate());
    let mut queue = memory(
        "The tests need the queue. Start it with `mise run queue`.",
        Place::Group(work),
        "harbour",
        "Testing",
        "2026-12-12T09:00:00Z",
    );
    queue.learned.by = By::Agent(uploads);
    queue.checked = Some(Checked {
        at: at("2026-12-28T02:04:00Z"),
        by: By::Agent(keeper),
        note: Some("the command still exists".to_owned()),
    });
    queue.used = Used {
        times: 14,
        chats: vec![UsedIn {
            chat: uploads,
            at: at("2026-12-27T09:00:00Z"),
        }],
    };
    queue.changes = vec![Change {
        at: at("2026-12-20T09:00:00Z"),
        by: By::Person,
        what: Changed::Text {
            before: "The tests need the queue.".to_owned(),
        },
    }];
    let port = memory(
        "The test server uses port 4100.",
        Place::Group(work),
        "harbour",
        "Testing",
        "2026-12-27T09:00:00Z",
    );
    let dates = memory(
        "Write dates as day, month, year.",
        Place::EveryGroup,
        "How you like things",
        "Writing",
        "2026-10-02T09:00:00Z",
    );
    let mut old = memory(
        "The old greenhouse sensor needs a restart every week.",
        Place::Group(home),
        "allotment",
        "Sensors",
        "2026-09-02T09:00:00Z",
    );
    old.forgotten = Some(Forgotten {
        at: at("2026-12-28T02:03:00Z"),
        by: By::Agent(keeper),
        reason: Some("the sensor was replaced".to_owned()),
    });
    let ledger = memory(
        "The billing worker has no open port.",
        Place::Group(work),
        "ledger",
        "How it works",
        "2026-12-02T09:00:00Z",
    );
    let all = [&queue, &port, &dates, &old, &ledger];
    let memories = all.map(|memory| (memory.id, Some(memory.clone())));
    World {
        work,
        home,
        uploads,
        keeper,
        sent: Update {
            memories: memories.into(),
            ..Update::default()
        },
        queue,
        port,
        dates,
    }
}

fn group(name: &str) -> Group {
    Group {
        name: name.to_owned(),
        icon: String::new(),
        colour: String::new(),
        machines: BTreeSet::from([MachineId::new("atlas-id")]),
        move_when_offline: false,
        folder_policy: GroupPolicy::None,
        throwaway_policy: GroupPolicy::Isolated,
        routes: BTreeSet::new(),
        default_route: None,
        tools: BTreeMap::new(),
        server_rules: BTreeMap::new(),
        readers: BTreeSet::new(),
    }
}

fn chat(chat: ChatId, title: &str) -> ChatSummary {
    ChatSummary {
        chat,
        title: Some(title.to_owned()),
        group: None,
        machine: None,
        place: PlaceChoice::default(),
        folder: ChatFolder::Throwaway,
        path: None,
        agent: None,
        tags: BTreeSet::new(),
        status: Status::Idle,
        last_active: Timestamp(1),
        archived: false,
        repository: None,
    }
}

fn refusal(message: &str) -> RequestError {
    RequestError::Refused(CommandError {
        reason: ErrorReason::Unavailable,
        message: message.to_owned(),
    })
}

/// The window, with the test at the other end of its connection.
struct Screen {
    window: AnyWindowHandle,
    requests: mpsc::UnboundedReceiver<client::Request>,
    updates: mpsc::UnboundedSender<client::Update>,
    world: World,
    channel: ChannelId,
    /// Why no channel can be opened.
    closed_for: Option<&'static str>,
    /// What came on the channel, without the notes that an update was applied.
    asked: Vec<(u64, Request)>,
    sign_ins: SignIns,
    _look: TempDir,
}

/// The address and computer of each sign-in to Mycelium, and what answers it.
type SignIns = Rc<RefCell<Vec<(String, String, mpsc::UnboundedSender<Step>)>>>;

impl Screen {
    fn new(width: f32, cx: &mut TestAppContext) -> Self {
        let look = tempfile::tempdir().unwrap();
        let file = look.path().join("appearance.json");
        cx.update(gpui_kit::init);
        cx.update(|cx| ui_appearance::init(file, window::SIZES, cx));
        cx.update(window::init);
        let (connection, requests) = Connection::new();
        let (updates, received) = mpsc::unbounded_channel();
        let memories = cx.new(|cx| Memories::new(connection, received, cx));
        let sign_ins = SignIns::default();
        let started = sign_ins.clone();
        let read_mycelium = Rc::new(move |address, computer| {
            let (steps, received) = mpsc::unbounded_channel();
            started.borrow_mut().push((address, computer, steps));
            received
        });
        let window = cx.open_window(size(px(width), px(720.)), |window, cx| {
            let programs = Programs {
                chats: "/nowhere/chats_app".into(),
                settings: "/nowhere/runtime_app".into(),
                read_mycelium,
            };
            let view =
                cx.new(|cx| MemoriesWindow::new(memories, programs, Rc::new(now), window, cx));
            Root::new(view, window, cx)
        });
        Self {
            window: window.into(),
            requests,
            updates,
            world: world(),
            channel: ChannelId(1),
            closed_for: None,
            asked: Vec::new(),
            sign_ins,
            _look: look,
        }
    }

    /// The window with all memories of the tests.
    fn full(width: f32, cx: &mut TestAppContext) -> Self {
        let mut screen = Self::new(width, cx);
        screen.connect(cx);
        let sent = screen.world.sent.clone();
        screen.send(ToWindow::Update(sent), cx);
        screen.send(ToWindow::Store(Store::InReach), cx);
        screen
    }

    fn connect(&mut self, cx: &mut TestAppContext) {
        self.updates.send(client::Update::Connected).unwrap();
        self.serve(cx);
    }

    /// Answers as Runtime does, and keeps what is asked of the memories' server.
    fn serve(&mut self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        while let Ok(request) = self.requests.try_recv() {
            let client::Request::Command { command, answer } = request else {
                continue;
            };
            let reply = match command {
                Command::ListMachines => command::Reply::Machines(vec![MachineSummary {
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
                }]),
                Command::ReadSettings => {
                    let groups = [(self.world.work, "Work"), (self.world.home, "Home")];
                    let groups = groups.map(|(id, name)| {
                        let group = RawJson::of(&group(name)).unwrap();
                        (SettingId::Group(Some(id)), group)
                    });
                    command::Reply::Settings(groups.into())
                }
                Command::FollowChats { .. } => command::Reply::Chats(vec![
                    chat(self.world.uploads, "Speed up image uploads"),
                    chat(self.world.keeper, "Memory keeper"),
                ]),
                Command::App(app::Command::OpenChannel { .. }) => {
                    if let Some(reason) = self.closed_for {
                        let _ = answer.send(Err(refusal(reason)));
                        cx.run_until_parked();
                        continue;
                    }

                    let channel = self.channel;
                    command::Reply::App(app::Reply::ChannelOpened { channel })
                }
                Command::App(app::Command::Send { message, .. }) => {
                    if let FromWindow::Ask { id, request } = message.read().unwrap() {
                        self.asked.push((id, request));
                    }

                    command::Reply::Done
                }
                _ => command::Reply::Done,
            };
            let _ = answer.send(Ok(reply));
            cx.run_until_parked();
        }
    }

    fn event(&mut self, event: app::Event, cx: &mut TestAppContext) {
        let message = client::Update::Message(FromServer::App(event));
        self.updates.send(message).unwrap();
        self.serve(cx);
    }

    fn send(&mut self, message: ToWindow, cx: &mut TestAppContext) {
        let message = app::Event::Message {
            channel: self.channel,
            message: RawJson::of(&message).unwrap(),
        };
        self.event(message, cx);
    }

    /// Saves what was asked, as the server does.
    fn save(&mut self, (id, request): (u64, Request), cx: &mut TestAppContext) {
        let mut everything = Everything::default();
        everything.apply(self.world.sent.clone());
        let update = person::update(&everything, request, at("2026-12-28T10:00:00Z")).unwrap();
        self.world.sent.memories.extend(update.memories.clone());
        self.send(ToWindow::Update(update), cx);
        let reply = Reply::Done;
        self.send(ToWindow::Answer { id, reply }, cx);
    }

    /// The only request since the last call.
    fn asked(&mut self, cx: &mut TestAppContext) -> (u64, Request) {
        self.serve(cx);
        assert_eq!(self.asked.len(), 1, "{:?}", self.asked);
        self.asked.remove(0)
    }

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

    fn click(&self, label: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            let place = window.find_by_label(label).bounds().center();
            window.drag(place, place, cx);
        });
    }

    fn press(&self, key: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.press(key, cx));
    }

    fn write(&self, text: &str, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| window.input(text, cx));
    }

    /// Whether the keyboard is on what `label` names.
    fn focused(&self, label: &str, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| {
            window.find_by_label(label).focused() == Some(true)
        })
    }

    fn has_dialog(&self, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, cx| window.has_active_dialog(cx))
    }

    /// What the window tells a screen reader.
    fn heard(&self, cx: &mut TestAppContext) -> BTreeMap<String, serde_json::Value> {
        VisualTestContext::from_window(self.window, cx).simulate_accessibility_activation();
        let tree = self.act(cx, |window, _| window.debug_a11y_tree_json());
        let mut tree: serde_json::Value = serde_json::from_str(&tree.unwrap()).unwrap();
        let nodes = tree["nodes"].as_object_mut().unwrap();
        nodes
            .iter_mut()
            .map(|(id, node)| {
                let mut told = node["aria"].take();
                told["children"] = node["children"].take();
                (id.clone(), told)
            })
            .collect()
    }

    /// Everything with these roles lies within the width of the window.
    fn assert_fits(&self, width: f32, page: &str, cx: &mut TestAppContext) {
        let roles = [
            Role::Heading,
            Role::Link,
            Role::Button,
            Role::Paragraph,
            Role::Alert,
            Role::ListItem,
            Role::MenuItem,
        ];
        for role in roles {
            let shown = self.act(cx, |window, _| window.find_all_by_role(role));
            for element in shown {
                let bounds = element.bounds();
                let fits = bounds.left() >= px(0.) && bounds.right() <= Pixels::from(width);
                let label = element.label();
                assert!(fits, "{page} at {width}: {label:?} is at {bounds:?}");
            }
        }
    }
}

const PORT: &str = "The test server uses port 4100.";
/// What a screen reader hears in the list of a subject.
const QUEUE_ENTRY: &str = "The tests need the queue. Start it with mise run queue. 20 Dec";
const PORT_ENTRY: &str = "The test server uses port 4100. 27 Dec";
const LEARNED: &str = "12 December, in Speed up image uploads";

#[gpui_kit::test]
fn the_first_subject_is_shown_and_a_memory_opens_beside_it(cx: &mut TestAppContext) {
    let screen = Screen::full(1280., cx);
    assert!(screen.sees("Write dates as day, month, year. 2 Oct", cx));
    assert!(!screen.sees("allotment, 1", cx));

    screen.click("harbour, 2", cx);
    screen.click(QUEUE_ENTRY, cx);

    assert!(screen.sees(PORT_ENTRY, cx));
    assert!(screen.sees("harbour, Testing", cx));
    assert!(screen.sees(LEARNED, cx));
    assert!(screen.sees(
        "Today at 02:04 UTC, by Memory keeper. The command still exists.",
        cx
    ));
    assert!(screen.sees("14 times, last in Speed up image uploads", cx));

    screen.click("More for this memory", cx);
    screen.click("How it changed", cx);
    assert!(screen.sees("You added “Start it with `mise run queue`.”", cx));
    assert!(screen.sees("Learned in Speed up image uploads", cx));
    assert!(!screen.sees(LEARNED, cx));

    screen.press("escape", cx);
    assert!(!screen.sees("Close side panel", cx));
}

#[gpui_kit::test]
fn each_memory_ends_with_the_date_of_its_last_change(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    let place = Place::Group(screen.world.work);
    let learned = "2025-11-06T09:00:00Z";
    let old = memory(
        "Every table has a date.",
        place,
        "harbour",
        "Tables",
        learned,
    );
    let mut brought = memory("Uploads have parts.", place, "harbour", "Tables", learned);
    brought.imported_text_from = Some(at("2026-08-11T09:00:00Z"));
    let update = Update {
        memories: [old, brought].map(|it| (it.id, Some(it))).into(),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);

    screen.click("harbour, 4", cx);

    for entry in [
        QUEUE_ENTRY,
        PORT_ENTRY,
        "Every table has a date. 6 Nov 2025",
        "Uploads have parts. 11 Aug",
    ] {
        assert!(screen.sees(entry, cx), "{entry}");
    }
}

#[gpui_kit::test]
fn a_subject_of_every_group_has_its_picture_before_its_name_as_others_do(cx: &mut TestAppContext) {
    let screen = Screen::full(1280., cx);
    let mut starts = Vec::new();
    for (entry, name) in [
        ("harbour, 2", "harbour"),
        ("How you like things, 1", "How you like things"),
    ] {
        screen.click(entry, cx);
        starts.push(screen.act(cx, |window, _| window.find_by_label(name).bounds().left()));
    }

    assert_eq!(starts[0], starts[1]);
}

#[gpui_kit::test]
fn the_buttons_of_a_bar_keep_away_from_the_edge_of_the_window(cx: &mut TestAppContext) {
    for width in WIDTHS {
        let screen = Screen::full(width, cx);
        let is_apart = |button: &str, cx: &mut TestAppContext| {
            let bounds = screen.act(cx, |window, _| window.find_by_label(button).bounds());
            bounds.right() <= px(width - 8.)
        };
        screen.click("harbour, 2", cx);
        assert!(is_apart("More for harbour", cx), "{width}");
        screen.click(QUEUE_ENTRY, cx);
        assert!(is_apart("Close side panel", cx), "{width}");
    }
}

#[gpui_kit::test]
fn the_longest_name_of_a_subject_leaves_its_buttons_and_menus_in_the_window(
    cx: &mut TestAppContext,
) {
    let name = "archive ".repeat(10).trim_end().to_owned();
    for width in WIDTHS {
        let mut screen = Screen::full(width, cx);
        let mut long = screen.world.port.clone();
        long.filed.subject.clone_from(&name);
        let update = Update {
            memories: [(long.id, Some(long))].into(),
            ..Update::default()
        };
        screen.send(ToWindow::Update(update), cx);
        screen.click(&format!("{name}, 1"), cx);
        screen.assert_fits(width, "the subject", cx);
        let more = format!("More for {name}");
        if width >= 940. {
            screen.click(PORT_ENTRY, cx);
            let [more, close] = [more.as_str(), "Close side panel"]
                .map(|button| screen.act(cx, |window, _| window.find_by_label(button).bounds()));
            assert!(more.right() <= close.left(), "{width}");
        }

        screen.click(&more, cx);
        screen.click("Rename", cx);
        screen.assert_fits(width, "the form", cx);
        screen.click("Cancel", cx);
        if width < 640. {
            screen.click("Back to all memories", cx);
        }

        screen.click("harbour, 1", cx);
        screen.click("More for harbour", cx);
        screen.click("Join with another subject", cx);
        screen.click(&format!("Subject: {name}"), cx);
        screen.assert_fits(width, "the menu of subjects", cx);
    }
}

#[gpui_kit::test]
fn what_an_agent_says_the_person_said_is_shown_as_its_note(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    let mut queue = screen.world.queue.clone();
    queue.learned.said_by_person = true;
    let update = Update {
        memories: [(queue.id, Some(queue))].into(),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);
    screen.click("harbour, 2", cx);
    screen.click(QUEUE_ENTRY, cx);

    assert!(screen.sees(
        "An agent noted that you said this on 12 December, in Speed up image uploads",
        cx
    ));
}

#[gpui_kit::test]
fn the_new_menu_opens_the_form_and_the_import_in_every_window(cx: &mut TestAppContext) {
    for width in WIDTHS {
        let screen = Screen::full(width, cx);
        screen.click("New", cx);
        screen.assert_fits(width, "the menu", cx);
        screen.click("New memory", cx);
        assert!(screen.sees("What agents should know", cx), "{width}");
        screen.click("Cancel", cx);

        screen.click("New", cx);
        screen.click("Import from Mycelium", cx);
        assert!(screen.sees("Mycelium address", cx), "{width}");
    }
}

#[gpui_kit::test]
fn a_new_memory_shows_before_it_is_saved_and_goes_away_if_it_is_refused(cx: &mut TestAppContext) {
    const NEW: &str = "Run the slow tests only before a release.";
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.press("ctrl-n", cx);
    screen.write(NEW, cx);
    screen.click("Save", cx);
    assert!(screen.sees("Enter a heading", cx));
    screen.serve(cx);
    assert!(screen.asked.is_empty());

    let place = |screen: &Screen, cx: &mut TestAppContext| {
        screen.act(cx, |window, _| {
            window.find_by_label("Enter a heading").bounds()
        })
    };
    let under_the_field = place(&screen, cx);
    screen.click("Heading", cx);
    screen.write("testing", cx);
    assert_eq!(place(&screen, cx), under_the_field);
    screen.click("Save", cx);

    assert!(screen.sees(NEW, cx));
    assert!(screen.sees("harbour, 3", cx));
    let (id, request) = screen.asked(cx);
    let Request::Add { text, filed, .. } = &request else {
        panic!("{request:?}");
    };
    assert_eq!(text, NEW);
    assert_eq!(filed.place, Place::Group(screen.world.work));

    let message = "The network cannot be reached. Try again later".to_owned();
    let reply = Reply::Refused(Refused {
        message,
        is_unsure: false,
    });
    screen.send(ToWindow::Answer { id, reply }, cx);
    assert!(!screen.sees(NEW, cx));
    assert!(screen.sees("harbour, 2", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    assert!(screen.sees(NEW, cx));
    let (_, again) = screen.asked(cx);
    assert_eq!(again, request);
}

#[gpui_kit::test]
fn what_may_have_been_saved_is_not_called_unsaved_and_can_be_repeated(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.press("ctrl-n", cx);
    screen.write("Run the slow tests only before a release.", cx);
    screen.click("Heading", cx);
    screen.write("testing", cx);
    screen.click("Save", cx);
    let (id, request) = screen.asked(cx);

    let reply = Reply::Refused(Refused {
        message: "The network did not confirm this".to_owned(),
        is_unsure: true,
    });
    screen.send(ToWindow::Answer { id, reply }, cx);

    assert!(screen.sees("This may not have been done", cx));
    assert!(!screen.sees("The memory was not saved", cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let (_, again) = screen.asked(cx);
    assert_eq!(again, request);
}

#[gpui_kit::test]
fn each_memory_is_edited_from_its_own_values(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click(QUEUE_ENTRY, cx);
    screen.click("Edit", cx);
    screen.write("Thrown away. ", cx);
    screen.click("Cancel", cx);

    screen.click(PORT_ENTRY, cx);
    screen.click("Edit", cx);
    screen.press("end", cx);
    screen.write(" It is fixed.", cx);
    screen.click("Save", cx);

    let (_, request) = screen.asked(cx);
    let port = &screen.world.port;
    let Request::Edit { id, before, after } = request else {
        panic!("{request:?}");
    };
    assert_eq!((id, &before.text), (port.id, &port.text));
    assert_eq!((&before.filed, &after.filed), (&port.filed, &port.filed));
    let text = after.text;
    assert!(text.contains("It is fixed."), "{text}");
    assert!(text.contains("port 4100"), "{text}");
    assert!(!text.contains("Thrown away"), "{text}");
}

#[gpui_kit::test]
fn an_edit_that_somebody_else_forestalled_opens_again_with_what_was_typed(cx: &mut TestAppContext) {
    const THEIRS: &str = "The test server uses port 4200.";
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click(PORT_ENTRY, cx);
    screen.click("Edit", cx);
    screen.press("end", cx);
    screen.write(" It is fixed.", cx);
    screen.click("Save", cx);
    let (id, _) = screen.asked(cx);

    let mut port = screen.world.port.clone();
    port.text = THEIRS.to_owned();
    let update = Update {
        memories: [(port.id, Some(port))].into(),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);
    let message = "This memory was changed in the meantime".to_owned();
    let reply = Reply::Refused(Refused {
        message,
        is_unsure: false,
    });
    screen.send(ToWindow::Answer { id, reply }, cx);
    assert!(screen.sees(THEIRS, cx));
    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    screen.click("Save", cx);

    let (_, request) = screen.asked(cx);
    let Request::Edit { before, after, .. } = request else {
        panic!("{request:?}");
    };
    assert_eq!(before.text, THEIRS);
    assert_eq!(after.text, format!("{PORT} It is fixed."));
}

#[gpui_kit::test]
fn a_new_channel_brings_everything_again_and_gets_what_was_not_answered(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click(PORT_ENTRY, cx);
    screen.click("Forget", cx);
    assert!(!screen.sees(PORT_ENTRY, cx));
    let first = screen.asked(cx);

    let lost = Lost {
        reason: "The connection to Mycelium Runtime was lost".to_owned(),
        remedy: Some(Remedy::Start),
    };
    let reason = lost.reason.clone();
    screen
        .updates
        .send(client::Update::Disconnected(lost))
        .unwrap();
    assert!(screen.sees(&reason, cx));
    assert!(screen.sees("Start Runtime", cx));
    assert!(screen.sees(QUEUE_ENTRY, cx));

    screen.channel = ChannelId(2);
    screen.connect(cx);
    assert!(!screen.sees(&reason, cx));
    let mut sent = screen.world.sent.clone();
    sent.memories.remove(&screen.world.queue.id);
    screen.send(ToWindow::Update(sent), cx);
    assert!(screen.sees(QUEUE_ENTRY, cx));
    assert!(screen.asked.is_empty());

    screen.send(ToWindow::Store(Store::InReach), cx);
    assert!(!screen.sees(QUEUE_ENTRY, cx));
    assert!(!screen.sees(PORT_ENTRY, cx));
    assert_eq!(screen.asked(cx), first);
}

#[gpui_kit::test]
fn a_server_that_goes_away_shows_why_and_gets_what_was_not_answered_once_it_is_back(
    cx: &mut TestAppContext,
) {
    const STOPPED: &str = "Memories does not run on this computer";
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click(PORT_ENTRY, cx);
    screen.click("Forget", cx);
    let first = screen.asked(cx);

    screen.closed_for = Some(STOPPED);
    let (channel, reason) = (screen.channel, None);
    screen.event(app::Event::ChannelClosed { channel, reason }, cx);
    assert!(screen.sees(STOPPED, cx));
    assert!(screen.sees(QUEUE_ENTRY, cx));

    screen.closed_for = None;
    screen.channel = ChannelId(2);
    cx.executor().advance_clock(Duration::from_secs(5));
    screen.serve(cx);
    assert!(!screen.sees(STOPPED, cx));
    let sent = screen.world.sent.clone();
    screen.send(ToWindow::Update(sent), cx);
    screen.send(ToWindow::Store(Store::InReach), cx);
    assert!(!screen.sees(PORT_ENTRY, cx));
    assert_eq!(screen.asked(cx), first);
}

#[gpui_kit::test]
fn a_refused_request_brings_back_a_server_that_runs_again_without_waiting(cx: &mut TestAppContext) {
    const STOPPED: &str = "Memories does not run on this computer";
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click(PORT_ENTRY, cx);
    screen.closed_for = Some(STOPPED);
    let (channel, reason) = (screen.channel, None);
    screen.event(app::Event::ChannelClosed { channel, reason }, cx);
    assert!(screen.sees(STOPPED, cx));

    screen.closed_for = None;
    screen.channel = ChannelId(2);
    screen.click("Forget", cx);
    screen.serve(cx);
    assert!(!screen.sees(STOPPED, cx));
    assert!(screen.asked.is_empty());
}

#[gpui_kit::test]
fn what_comes_before_the_channel_is_known_is_kept(cx: &mut TestAppContext) {
    let mut screen = Screen::new(1280., cx);
    screen.updates.send(client::Update::Connected).unwrap();
    let messages = [
        ToWindow::Update(screen.world.sent.clone()),
        ToWindow::Store(Store::InReach),
    ];
    for message in messages {
        let message = RawJson::of(&message).unwrap();
        let channel = screen.channel;
        let event = FromServer::App(app::Event::Message { channel, message });
        let message = client::Update::Message(event);
        screen.updates.send(message).unwrap();
    }

    screen.serve(cx);

    assert!(screen.sees("harbour, 2", cx));
}

#[gpui_kit::test]
fn searching_finds_memories_of_all_groups_that_have_every_word(cx: &mut TestAppContext) {
    let screen = Screen::full(1280., cx);
    screen.press("ctrl-f", cx);
    screen.write("port", cx);
    assert!(screen.sees(&format!("{PORT} harbour, Testing"), cx));
    assert!(screen.sees(
        "The billing worker has no open port. ledger, How it works",
        cx
    ));

    screen.write(" test", cx);
    assert!(screen.sees(&format!("{PORT} harbour, Testing"), cx));
    assert!(!screen.sees(
        "The billing worker has no open port. ledger, How it works",
        cx
    ));

    screen.write(" zebra", cx);
    assert!(screen.sees("Nothing found for “port test zebra”", cx));
}

#[gpui_kit::test]
fn a_question_is_answered_with_one_button(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    let old = memory(
        "The test server uses port 4010.",
        Place::Group(screen.world.work),
        "harbour",
        "Testing",
        "2026-11-03T09:00:00Z",
    );
    let side = |memory: &Memory, label: &str, note: Option<&str>| Side {
        memory: memory.id,
        label: label.to_owned(),
        note: note.map(str::to_owned),
    };
    let question = Question {
        id: QuestionId::generate(),
        at: at("2026-12-28T02:00:00Z"),
        by: screen.world.keeper,
        place: Place::Group(screen.world.work),
        ask: Ask::Disagree([
            side(&old, "4010", None),
            side(
                &screen.world.port,
                "4100",
                Some("its settings file says 4100"),
            ),
        ]),
    };
    let tidied = Tidied {
        id: TidiedId::generate(),
        at: at("2026-12-28T02:04:00Z"),
        by: screen.world.keeper,
        place: Place::Group(screen.world.work),
        what: Tidying::Joined {
            count: 4,
            into: screen.world.queue.id,
        },
        about: "the image size limit".to_owned(),
    };
    let asked = question.id;
    let update = Update {
        memories: BTreeMap::from([(old.id, Some(old))]),
        questions: BTreeMap::from([(asked, Some(question))]),
        tidied: BTreeMap::from([(tidied.id, Some(tidied))]),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);
    screen.click("To check, 1", cx);
    assert!(screen.sees("These two disagree", cx));
    assert!(screen.sees(
        "The test server uses port 4100. Learned 27 December. Its settings file says 4100.",
        cx
    ));
    assert!(screen.sees("Tidied by Memory keeper today, UTC", cx));
    assert!(screen.sees("Joined 4 memories about the image size limit into one.", cx));

    screen.click("Keep 4100", cx);

    assert!(screen.sees("Nothing to check", cx));
    let (id, request) = screen.asked(cx);
    let answer = Answer::Keep(screen.world.port.id);
    let question = asked;
    assert_eq!(request, Request::Answer { question, answer });

    let update = Update {
        questions: [(asked, None)].into(),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);
    let message = "This question was settled in the meantime".to_owned();
    let reply = Reply::Refused(Refused {
        message,
        is_unsure: false,
    });
    screen.send(ToWindow::Answer { id, reply }, cx);
    assert!(screen.sees("Nothing to check", cx));
    let told = screen.act(cx, |window, cx| window.notifications(cx).len());
    assert_eq!(told, 1);
    assert!(screen.sees("The answer was not saved", cx));
    assert!(!screen.sees("Try again", cx));
}

#[gpui_kit::test]
fn access_of_a_group_is_chosen_from_a_menu(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("Access", cx);
    assert!(screen.sees("Work, Every group: Read", cx));
    assert!(screen.sees("Work, Work: Read and add", cx));

    assert!(screen.sees("No Group, Every group: Read", cx));
    assert!(screen.sees("No Group, Home: No access", cx));

    screen.click("Home, Work: No access", cx);
    screen.click("Ask first", cx);

    assert!(screen.sees("Home, Work: Ask first", cx));
    let asked = screen.asked(cx);
    let expected = Request::SetAccess {
        group: Some(screen.world.home),
        place: Place::Group(screen.world.work),
        level: Level::AskFirst,
    };
    assert_eq!(asked.1, expected);
    screen.save(asked, cx);

    screen.click("No Group, Home: No access", cx);
    screen.click("Read", cx);
    assert!(screen.sees("No Group, Home: Read", cx));
    let (_, request) = screen.asked(cx);
    let expected = Request::SetAccess {
        group: None,
        place: Place::Group(screen.world.home),
        level: Level::Read,
    };
    assert_eq!(request, expected);
}

#[gpui_kit::test]
fn a_forgotten_memory_is_brought_back(cx: &mut TestAppContext) {
    const OLD: &str = "The old greenhouse sensor needs a restart every week.";
    let mut screen = Screen::full(1280., cx);
    screen.click("Forgotten", cx);
    let row = format!(
        "{OLD} By Memory keeper, today: the sensor was replaced. Deleted for good on 27 January 2027."
    );
    assert!(screen.sees(&row, cx));

    screen.click(&format!("Bring back: {OLD}"), cx);

    assert!(screen.sees("Nothing forgotten", cx));
    assert!(screen.sees("allotment, 1", cx));
    let (_, request) = screen.asked(cx);
    assert!(matches!(request, Request::BringBack { .. }));
}

#[gpui_kit::test]
fn a_subject_is_renamed_joined_and_forgotten_from_its_menu(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click("More for harbour", cx);
    screen.click("Rename", cx);
    screen.press("end", cx);
    screen.write(" wall", cx);
    screen.press("enter", cx);
    assert!(screen.sees("harbour wall, 2", cx));
    assert!(screen.sees(PORT_ENTRY, cx));
    let asked = screen.asked(cx);
    let place = Place::Group(screen.world.work);
    let expected = Request::RenameSubject {
        place,
        from: "harbour".to_owned(),
        to: "harbour wall".to_owned(),
    };
    assert_eq!(asked.1, expected);
    screen.save(asked, cx);

    screen.click("More for harbour wall", cx);
    screen.click("Join with another subject", cx);
    screen.click("Join", cx);
    assert!(screen.sees("ledger, 3", cx));
    assert!(screen.sees(PORT_ENTRY, cx));
    let asked = screen.asked(cx);
    screen.save(asked, cx);

    screen.click("More for ledger", cx);
    screen.click("Forget all 3", cx);
    screen.click("Forget", cx);
    assert!(!screen.sees("ledger, 3", cx));
    let (_, request) = screen.asked(cx);
    let Request::Forget { ids } = request else {
        panic!("{request:?}");
    };
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains(&screen.world.dates.id));
}

fn exported(text: &str, group: Option<(GroupId, &str)>, project: Option<&str>) -> Exported {
    let group = group.map(|(id, name)| ExportedGroup {
        name: name.to_owned(),
        id,
    });
    let groups: Vec<ExportedGroup> = group.into_iter().collect();
    Exported {
        id: MemoryId::generate(),
        text: text.to_owned(),
        global: groups.is_empty(),
        groups,
        project: project.map(str::to_owned),
        author: Author { chat_id: None },
        created_at: "2026-11-02T09:00:00Z".parse().unwrap(),
        updated_at: "2026-11-02T09:00:00Z".parse().unwrap(),
    }
}

/// A window without memories, with the import open and signed in to Mycelium.
fn importing(width: f32, cx: &mut TestAppContext) -> (Screen, mpsc::UnboundedSender<Step>) {
    let mut screen = Screen::new(width, cx);
    screen.connect(cx);
    screen.send(ToWindow::Store(Store::InReach), cx);
    screen.click("Import from Mycelium", cx);
    screen.write("https://mycelium.example.com", cx);
    screen.click("Sign in", cx);
    let (address, computer, steps) = screen.sign_ins.borrow_mut().remove(0);
    assert_eq!(address, "https://mycelium.example.com");
    assert_eq!(computer, "atlas");
    (screen, steps)
}

#[gpui_kit::test]
fn an_import_goes_where_the_person_chooses_and_shows_at_once(cx: &mut TestAppContext) {
    const APPROVE: &str = "https://mycelium.example.com/approve?code=BCDF-GHJK";
    let (mut screen, steps) = importing(1280., cx);
    steps.send(Step::Approve(APPROVE.to_owned())).unwrap();
    assert!(screen.sees("Approve the import in your browser.", cx));
    assert_eq!(cx.opened_url().as_deref(), Some(APPROVE));

    let mut everywhere = exported("Write dates in full.", None, None);
    let chat = screen.world.uploads;
    everywhere.author.chat_id = Some(chat);
    let elsewhere = GroupId::generate();
    let work = exported(
        "The port is 4100.",
        Some((elsewhere, "work")),
        Some("harbour"),
    );
    let personal = exported("The library is shut.", Some((elsewhere, "Personal")), None);
    let long = exported(&"a".repeat(4001), None, None);
    let mut nobody = exported("The old login page is gone.", None, None);
    nobody.global = false;
    let mut several = exported("The port is 8080.", Some((elsewhere, "work")), None);
    let second_group = ExportedGroup {
        name: "Personal".to_owned(),
        id: GroupId::generate(),
    };
    several.groups.push(second_group);
    let memories = vec![
        everywhere.clone(),
        work.clone(),
        personal,
        long,
        nobody,
        several,
    ];
    let read = Read {
        memories,
        staying: 12,
    };
    steps.send(Step::Read(read)).unwrap();

    assert!(screen.sees("Import Global to: Every group", cx));
    assert!(screen.sees("Import work to: Work", cx));
    assert!(screen.sees("Import Personal to: Do not import", cx));
    assert!(screen.sees("Import No group to: Do not import", cx));
    assert!(screen.sees("Import Personal, work to: Do not import", cx));
    let too_long = "1 memory stays in Mycelium, because a memory here can have at most 4,000 characters. Shorten it.";
    assert!(screen.sees(too_long, cx));
    let private = "12 memories stay in Mycelium, because only private or zero data retention models may read them.";
    assert!(screen.sees(private, cx));
    screen.click("Import 2", cx);

    assert!(screen.sees("harbour, 1", cx));
    let (_, request) = screen.asked(cx);
    let Request::Import { memories } = request else {
        panic!("{request:?}");
    };
    let [first, second] = memories.as_slice() else {
        panic!("{memories:?}");
    };
    let originals = (first.original, second.original);
    assert_eq!(originals, (everywhere.id, work.id));
    assert_eq!(first.filed.place, Place::EveryGroup);
    assert_eq!(first.learned.by, By::Agent(chat));
    assert_eq!(first.learned.at, at("2026-11-02T09:00:00Z"));
    assert_eq!(second.filed.place, Place::Group(screen.world.work));
    assert_eq!(second.filed.subject, "harbour");
}

#[gpui_kit::test]
fn a_long_import_is_sent_one_part_after_the_other(cx: &mut TestAppContext) {
    let (mut screen, steps) = importing(1280., cx);
    let memories = (0..101).map(|number| exported(&format!("Fact {number}"), None, None));
    let read = Read {
        memories: memories.collect(),
        staying: 0,
    };
    steps.send(Step::Read(read)).unwrap();
    screen.click("Import 101", cx);
    assert!(screen.sees("From Mycelium, 101", cx));

    let first = screen.asked(cx);
    screen.save(first.clone(), cx);
    let second = screen.asked(cx);

    let counts = [first, second].map(|(_, request)| match request {
        Request::Import { memories } => memories.len(),
        other => panic!("{other:?}"),
    });
    assert_eq!(counts, [100, 1]);
}

#[gpui_kit::test]
fn an_import_that_fails_says_why_and_keeps_the_address(cx: &mut TestAppContext) {
    let (screen, steps) = importing(1280., cx);
    let denied = "The import was denied in Mycelium. Sign in again to approve it";
    steps.send(Step::Failed(denied.to_owned())).unwrap();
    assert!(screen.sees(denied, cx));

    screen.click("Sign in", cx);

    assert!(!screen.sees(denied, cx));
    let (address, _, steps) = screen.sign_ins.borrow_mut().remove(0);
    assert_eq!(address, "https://mycelium.example.com");
    screen.click("Cancel", cx);
    assert!(steps.is_closed());
}

#[gpui_kit::test]
fn an_import_of_what_is_already_here_has_nothing_to_add(cx: &mut TestAppContext) {
    let (mut screen, steps) = importing(1280., cx);
    let known = exported("The port is 4100.", None, None);
    let mut port = screen.world.port.clone();
    port.imported = Some(known.id);
    let update = Update {
        memories: [(port.id, Some(port))].into(),
        ..Update::default()
    };
    screen.send(ToWindow::Update(update), cx);

    let read = Read {
        memories: vec![known],
        staying: 0,
    };
    steps.send(Step::Read(read)).unwrap();

    assert!(screen.sees("There is nothing new to import.", cx));
    let private = "0 memories stay in Mycelium, because only private or zero data retention models may read them.";
    assert!(!screen.sees(private, cx));
}

#[gpui_kit::test]
fn the_import_fits_every_window(cx: &mut TestAppContext) {
    for width in WIDTHS {
        let (screen, steps) = importing(width, cx);
        screen.assert_fits(width, "the address", cx);
        steps
            .send(Step::Approve("https://example.com".to_owned()))
            .unwrap();
        screen.assert_fits(width, "the approval", cx);
        let group = Some((GroupId::generate(), "A group with quite a long name"));
        let read = Read {
            memories: vec![exported("The port is 4100.", group, None)],
            staying: 12,
        };
        steps.send(Step::Read(read)).unwrap();
        screen.assert_fits(width, "the groups", cx);
    }
}

#[gpui_kit::test]
fn nothing_is_wider_than_the_window(cx: &mut TestAppContext) {
    for width in WIDTHS {
        let screen = Screen::full(width, cx);
        let is_narrow = width < 640.;
        let show_list = |cx: &mut TestAppContext| {
            if is_narrow {
                screen.click("Back to all memories", cx);
            }
        };
        screen.assert_fits(width, "the list", cx);
        for page in ["Search", "To check", "Access", "Forgotten", "harbour, 2"] {
            screen.click(page, cx);
            screen.assert_fits(width, page, cx);
            show_list(cx);
        }

        screen.click("harbour, 2", cx);
        screen.click(QUEUE_ENTRY, cx);
        assert!(screen.sees(LEARNED, cx));
        assert_eq!(screen.sees(PORT_ENTRY, cx), width >= 940., "{width}");
        screen.assert_fits(width, "the open memory", cx);
        screen.click("Edit", cx);
        screen.assert_fits(width, "the form", cx);
    }
}

#[gpui_kit::test]
fn a_window_without_memories_says_why(cx: &mut TestAppContext) {
    let mut screen = Screen::new(1280., cx);
    screen.connect(cx);
    assert!(screen.sees("Reading memories", cx));

    screen.send(ToWindow::Store(Store::NoNetwork), cx);
    assert!(screen.sees("Memories need a network", cx));
    assert!(!screen.sees("New memory", cx));

    screen.send(ToWindow::Store(Store::InReach), cx);
    assert!(screen.sees("Nothing remembered yet", cx));
    assert!(screen.sees("New memory", cx));

    let update = screen.world.sent.clone();
    screen.send(ToWindow::Update(update), cx);
    screen.send(ToWindow::Store(Store::OutOfReach), cx);
    assert!(screen.sees(
        "Nothing can be saved until the network can be reached again. What you see may be old",
        cx
    ));
}

const ASKS: &str = "Allow Mycelium to use your memories?";

/// An app, and the update that brings it.
fn connected(address: &str, asked: &str, allowed: Option<&str>) -> (AppKey, Update) {
    let key: AppKey = "0a".repeat(32).parse().unwrap();
    let app = ConnectedApp {
        name: "Mycelium".to_owned(),
        address: address.to_owned(),
        asked: at(asked),
        allowed: allowed.map(at),
    };
    let update = Update {
        apps: [(key.clone(), Some(app))].into(),
        ..Update::default()
    };
    (key, update)
}

/// One that still waits, whatever the clock says.
fn asking(address: &str) -> (AppKey, Update) {
    connected(address, "2100-01-01T00:00:00Z", None)
}

fn allowed_app(address: &str) -> (AppKey, Update) {
    let since = "2026-12-30T15:20:00Z";
    connected(address, since, Some(since))
}

#[gpui_kit::test]
fn an_app_that_asks_is_counted_and_answered_with_one_button(cx: &mut TestAppContext) {
    for (button, is_allowed) in [("Allow", true), ("Deny", false)] {
        let mut screen = Screen::full(1280., cx);
        let (app, update) = asking("mycelium.example.com");
        screen.send(ToWindow::Update(update), cx);
        screen.click("To check, 1", cx);
        assert!(screen.sees(ASKS, cx));

        screen.click(button, cx);

        let (_, request) = screen.asked(cx);
        assert_eq!(request, Request::AnswerApp { app, is_allowed });
        assert!(!screen.sees(ASKS, cx), "{button}");
        assert!(!screen.sees("To check, 1", cx), "{button}");
    }
}

#[gpui_kit::test]
fn an_allowed_app_is_listed_under_access_and_disconnected(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("Access", cx);
    assert!(!screen.sees("Connected apps", cx));
    let (app, update) = allowed_app("mycelium.example.com");
    screen.send(ToWindow::Update(update), cx);
    let line = "Mycelium, mycelium.example.com, since 15:20 UTC on 30 December";
    assert!(screen.sees(line, cx));

    screen.click("Disconnect Mycelium", cx);

    let (_, request) = screen.asked(cx);
    assert_eq!(request, Request::DisconnectApp { app });
    assert!(!screen.sees("Connected apps", cx));
}

#[gpui_kit::test]
fn import_is_not_offered_while_an_app_is_connected(cx: &mut TestAppContext) {
    let (_, update) = allowed_app("mycelium.example.com");
    let mut full = Screen::full(1280., cx);
    full.send(ToWindow::Update(update.clone()), cx);
    full.click("New", cx);
    assert!(full.sees("New memory", cx));
    assert!(!full.sees("Import from Mycelium", cx));

    let mut empty = Screen::new(1280., cx);
    empty.connect(cx);
    empty.send(ToWindow::Update(update), cx);
    empty.send(ToWindow::Store(Store::InReach), cx);
    assert!(empty.sees("New memory", cx));
    assert!(!empty.sees("Import from Mycelium", cx));
}

#[gpui_kit::test]
fn a_very_long_address_leaves_the_buttons_in_a_narrow_window(cx: &mut TestAppContext) {
    let address = "a".repeat(200);
    let mut screen = Screen::full(360., cx);
    let (_, update) = asking(&address);
    screen.send(ToWindow::Update(update), cx);
    screen.click("To check, 1", cx);
    assert!(screen.sees("Deny", cx));
    screen.assert_fits(360., "the question of an app", cx);

    let (_, update) = allowed_app(&address);
    screen.send(ToWindow::Update(update), cx);
    screen.click("Back to all memories", cx);
    screen.click("Access", cx);
    assert!(screen.sees("Disconnect Mycelium", cx));
    screen.assert_fits(360., "the connected apps", cx);
}

#[gpui_kit::test]
fn a_dialog_is_named_for_a_screen_reader(cx: &mut TestAppContext) {
    let screen = Screen::full(1280., cx);
    screen.press("ctrl-n", cx);

    let nodes = screen.heard(cx);
    let names: Vec<_> = nodes
        .values()
        .filter(|node| node["role"] == "Dialog")
        .map(|node| node["label"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(names, ["New memory"]);
}

#[gpui_kit::test]
fn a_form_starts_in_its_first_field_and_only_escape_leaves_it(cx: &mut TestAppContext) {
    let screen = Screen::full(1280., cx);
    screen.press("ctrl-n", cx);
    assert!(screen.focused("What agents should know", cx));
    screen.write("Atlas keeps the port.", cx);

    screen.click("Cancel", cx);
    assert!(!screen.has_dialog(cx));

    screen.press("ctrl-n", cx);
    screen.press("escape", cx);
    assert!(!screen.has_dialog(cx));
    assert!(screen.sees("Write dates as day, month, year. 2 Oct", cx));
}

#[gpui_kit::test]
fn a_question_starts_on_cancel_and_says_what_it_asks(cx: &mut TestAppContext) {
    let mut screen = Screen::full(1280., cx);
    screen.click("harbour, 2", cx);
    screen.click("More for harbour", cx);
    screen.click("Forget all 2", cx);

    assert!(screen.focused("Cancel", cx));
    let (cancel, main) = screen.act(cx, |window, _| {
        (
            window.find_by_label("Cancel").bounds(),
            window.find("ok").bounds(),
        )
    });
    assert!(cancel.left() < main.left());

    let nodes = screen.heard(cx);
    let question = nodes
        .values()
        .find(|node| node["role"] == "AlertDialog")
        .unwrap();
    assert_eq!(question["label"], "Forget all 2 memories in harbour?");
    assert_eq!(
        question["description"],
        "You can bring them back within 30 days."
    );

    screen.press("escape", cx);
    assert!(!screen.has_dialog(cx));
    screen.serve(cx);
    assert!(screen.asked.is_empty());
}

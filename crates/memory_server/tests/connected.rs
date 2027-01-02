//! Connected apps and their channels, on a Runtime in memory with a clock that
//! the test controls.

#![allow(clippy::unwrap_used)]

use std::{collections::BTreeMap, time::Duration};

use memory_protocol::{
    connected::AppKey,
    contract::{
        AppAnswer, AppRequest, Audience, CONTRACT, Copied, FromApp, FromMycelium, Outcome,
        Remember, Rules, ToApp,
    },
    memory::{MemoryId, Place},
    message::{Everything, FromWindow, Reply, Request, ToWindow},
};
use memory_server::server;
use runtime_client::app::{
    Caller, RequestError, Runtime,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    command::{self, Command, FromServer},
    id::{AppId, ChatId, GroupId, MachineId, Timestamp},
    mcp::Secret,
    raw::RawJson,
    settings::Role,
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{sync::mpsc::UnboundedReceiver, time::timeout};

/// Longer than anything the server waits for.
const PATIENCE: Duration = Duration::from_hours(2);
const TOKEN: &str = "an-invented-token";

struct Network {
    runtime: PretendRuntime,
    app: AppId,
    atlas: MachineId,
    orion: MachineId,
    work: GroupId,
}

impl Network {
    /// Atlas is a control plane node, and the worker orion is not ticked for Work.
    fn new() -> Self {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        let orion = runtime.add_machine("orion", Role::Worker);
        let work = GroupId::generate();
        runtime.set_group(Some(work), group("Work", [&atlas]));
        let network = Self {
            runtime,
            app: AppId::new(memory_protocol::APP),
            atlas,
            orion,
            work,
        };
        network.start(&network.atlas);
        network.start(&network.orion);
        network
    }

    fn start(&self, machine: &MachineId) {
        let (runtime, messages) = self.runtime.start_server(&self.app, machine);
        tokio::spawn(async move { server::run(runtime, messages, || {}).await.unwrap() });
    }

    /// An agent of Work saves this.
    async fn remember(&self, text: &str) {
        let caller = Caller {
            chat: ChatId::generate(),
            group: Some(self.work),
            agent: "Fix the upload".to_owned(),
            approved: false,
        };
        let arguments = json!({ "text": text, "subject": "harbour", "heading": "Testing" });
        let call = self
            .runtime
            .call_tool(&self.app, &self.atlas, caller, "remember", arguments);
        call.await.unwrap();
    }
}

struct Channel {
    runtime: Runtime,
    messages: UnboundedReceiver<FromServer>,
    channel: ChannelId,
}

impl Channel {
    async fn open(network: &Network, on: &MachineId) -> Self {
        let (runtime, messages) = network.runtime.open_window(on);
        let open = app::Command::OpenChannel {
            app: network.app.clone(),
            machine: None,
        };
        let opened = runtime.request(Command::App(open)).await.unwrap();
        let command::Reply::App(app::Reply::ChannelOpened { channel }) = opened else {
            panic!("{opened:?}");
        };
        Self {
            runtime,
            messages,
            channel,
        }
    }

    async fn send(&self, message: &impl Serialize) -> Result<command::Reply, RequestError> {
        let message = RawJson::of(message).unwrap();
        let channel = self.channel;
        let send = app::Command::Send { channel, message };
        self.runtime.request(Command::App(send)).await
    }

    /// `None` once the server has closed the channel.
    async fn next(&mut self) -> Option<Value> {
        loop {
            let message = timeout(PATIENCE, self.messages.recv()).await;
            match message.unwrap().unwrap() {
                FromServer::App(Event::Message { message, .. }) => {
                    return Some(message.read().unwrap());
                }
                FromServer::App(Event::ChannelClosed { .. }) => return None,
                _ => {}
            }
        }
    }
}

/// A connected app.
struct App {
    channel: Channel,
    memories: BTreeMap<MemoryId, Copied>,
    rules: Option<Rules>,
    last_request: u64,
}

impl App {
    async fn connect(network: &Network, on: &MachineId, token: &str, ask: bool) -> Self {
        let channel = Channel::open(network, on).await;
        channel.send(&connect(token, ask)).await.unwrap();
        Self {
            channel,
            memories: BTreeMap::new(),
            rules: None,
            last_request: 0,
        }
    }

    /// The next message. An update is taken in and confirmed.
    async fn next(&mut self) -> Option<ToApp> {
        let message = self.channel.next().await?;
        let message: ToApp = serde_json::from_value(message).unwrap();
        match &message {
            ToApp::Rules(rules) => self.rules = Some(rules.clone()),
            ToApp::Update { memories } => {
                for (id, memory) in memories {
                    match memory {
                        Some(memory) => self.memories.insert(*id, memory.clone()),
                        None => self.memories.remove(id),
                    };
                }

                self.channel.send(&FromApp::Applied).await.unwrap();
            }
            _ => {}
        }

        Some(message)
    }

    async fn until(&mut self, wanted: ToApp) {
        while self.next().await.unwrap() != wanted {}
    }

    async fn ask(&mut self, request: AppRequest) -> AppAnswer {
        self.last_request += 1;
        let id = self.last_request;
        let ask = FromApp::Ask { id, request };
        self.channel.send(&ask).await.unwrap();
        loop {
            if let ToApp::Answer { answer, .. } = self.next().await.unwrap() {
                return answer;
            }
        }
    }

    fn texts(&self) -> Vec<&str> {
        let memories = self.memories.values();
        memories.map(|memory| memory.text.as_str()).collect()
    }
}

fn connect(token: &str, ask: bool) -> FromApp {
    FromApp::Connect {
        contract: CONTRACT,
        app: "Mycelium".to_owned(),
        address: "mycelium.example.com".to_owned(),
        token: Secret::new(token),
        ask,
    }
}

/// The person, in a window.
struct Window {
    channel: Channel,
    everything: Everything,
    last_request: u64,
}

impl Window {
    async fn open(network: &Network, on: &MachineId) -> Self {
        let channel = Channel::open(network, on).await;
        channel.send(&FromWindow::Open).await.unwrap();
        Self {
            channel,
            everything: Everything::default(),
            last_request: 0,
        }
    }

    async fn next(&mut self) -> ToWindow {
        let message = self.channel.next().await.unwrap();
        let message: ToWindow = serde_json::from_value(message).unwrap();
        if let ToWindow::Update(update) = &message {
            self.everything.apply(update.clone());
            self.channel.send(&FromWindow::Applied).await.unwrap();
        }

        message
    }

    /// The app that asks.
    async fn asked_by(&mut self) -> AppKey {
        loop {
            let mut apps = self.everything.apps.iter();
            if let Some((key, _)) = apps.find(|(_, app)| app.allowed.is_none()) {
                return key.clone();
            }

            self.next().await;
        }
    }

    async fn ask(&mut self, request: Request) {
        self.last_request += 1;
        let id = self.last_request;
        let ask = FromWindow::Ask { id, request };
        self.channel.send(&ask).await.unwrap();
        loop {
            if let ToWindow::Answer { reply, .. } = self.next().await {
                assert_eq!(reply, Reply::Done);
                return;
            }
        }
    }

    async fn answer(&mut self, is_allowed: bool) -> AppKey {
        let app = self.asked_by().await;
        let answer = Request::AnswerApp {
            app: app.clone(),
            is_allowed,
        };
        self.ask(answer).await;
        app
    }
}

/// An app that a person has allowed on atlas, after everything arrived.
async fn allowed(network: &Network, window: &mut Window) -> (App, AppKey) {
    let mut app = App::connect(network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));
    let key = window.answer(true).await;
    assert_eq!(app.next().await, Some(ToApp::Connected));
    app.until(ToApp::Complete).await;
    (app, key)
}

fn remember(group: Option<GroupId>, text: &str, r#for: Audience) -> Remember {
    Remember {
        id: MemoryId::generate(),
        at: Timestamp(1),
        chat: ChatId::generate(),
        group,
        project: Some("harbour".to_owned()),
        text: text.to_owned(),
        r#for,
        approved: false,
    }
}

fn saved(answer: AppAnswer) -> (Copied, bool) {
    match answer {
        AppAnswer::Saved { memory, is_asked } => (memory, is_asked),
        other => panic!("{other:?}"),
    }
}

fn refused(answer: AppAnswer) -> String {
    match answer {
        AppAnswer::Refused { message } => message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn an_app_that_a_person_allows_gets_the_rules_and_the_memories() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;

    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));
    window.answer(true).await;
    assert_eq!(app.next().await, Some(ToApp::Connected));
    assert!(matches!(app.next().await, Some(ToApp::Rules(_))));
    assert!(matches!(app.next().await, Some(ToApp::Update { .. })));
    assert_eq!(app.next().await, Some(ToApp::Complete));
    assert_eq!(app.next().await, Some(ToApp::InReach(true)));

    assert_eq!(app.texts(), ["The port is 4100."]);
    assert_eq!(app.rules.unwrap().agents.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn an_app_that_a_person_denies_is_told_so_and_closed() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));

    window.answer(false).await;

    assert_eq!(app.next().await, Some(ToApp::Denied));
    assert_eq!(app.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_question_that_nobody_answers_expires_after_15_minutes() {
    let network = Network::new();
    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));
    let asked = tokio::time::Instant::now();

    assert_eq!(app.next().await, Some(ToApp::Expired));
    assert_eq!(app.next().await, None);

    let waited = asked.elapsed();
    assert!(waited > Duration::from_mins(14), "{waited:?}");
    assert!(waited < Duration::from_mins(16), "{waited:?}");
}

#[tokio::test(start_paused = true)]
async fn a_second_connection_is_served_without_asking_again() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let mut first = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(first.next().await, Some(ToApp::Waiting));

    let mut early = App::connect(&network, &network.atlas, TOKEN, false).await;
    assert_eq!(early.next().await, Some(ToApp::Waiting));
    window.answer(true).await;
    let mut later = App::connect(&network, &network.atlas, TOKEN, false).await;

    assert_eq!(early.next().await, Some(ToApp::Connected));
    assert_eq!(later.next().await, Some(ToApp::Connected));
}

#[tokio::test(start_paused = true)]
async fn permission_given_on_one_machine_counts_on_the_other_for_its_own_groups() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;
    allowed(&network, &mut window).await;

    let mut there = App::connect(&network, &network.orion, TOKEN, false).await;
    assert_eq!(there.next().await, Some(ToApp::Connected));
    there.until(ToApp::Complete).await;

    assert!(there.texts().is_empty());
    let rules = there.rules.unwrap();
    assert!(rules.groups.iter().all(|group| !group.is_here));
    let work = Place::Group(network.work);
    let mut places = rules.agents.iter().flat_map(|rule| {
        let all = rule.read.iter().chain(&rule.ask).chain(&rule.add);
        all.copied()
    });
    assert!(places.all(|place| place != work));
}

#[tokio::test(start_paused = true)]
async fn disconnecting_ends_an_open_connection_and_nothing_is_saved_after_it() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, key) = allowed(&network, &mut window).await;

    window.ask(Request::DisconnectApp { app: key }).await;

    app.until(ToApp::NotConnected).await;
    assert_eq!(app.next().await, None);
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);
    let ask = FromApp::Ask {
        id: 9,
        request: AppRequest::Remember(new),
    };
    assert!(app.channel.send(&ask).await.is_err());
    let mut again = App::connect(&network, &network.atlas, TOKEN, false).await;
    assert_eq!(again.next().await, Some(ToApp::NotConnected));
    assert_eq!(again.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn an_app_can_give_up_its_permission() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;

    let answer = app.ask(AppRequest::Disconnect).await;

    assert_eq!(answer, AppAnswer::Done);
    assert_eq!(app.next().await, None);
    let mut again = App::connect(&network, &network.atlas, TOKEN, false).await;
    assert_eq!(again.next().await, Some(ToApp::NotConnected));
}

#[tokio::test(start_paused = true)]
async fn another_token_is_not_connected() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    allowed(&network, &mut window).await;

    let mut other = App::connect(&network, &network.atlas, "another-token", false).await;

    assert_eq!(other.next().await, Some(ToApp::NotConnected));
    assert_eq!(other.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn only_five_apps_wait_at_once() {
    let network = Network::new();
    let mut waiting = Vec::new();
    for number in 0..5 {
        let token = format!("token-{number}");
        let mut app = App::connect(&network, &network.atlas, &token, true).await;
        assert_eq!(app.next().await, Some(ToApp::Waiting));
        waiting.push(app);
    }

    let mut sixth = App::connect(&network, &network.atlas, "token-6", true).await;

    assert!(matches!(sixth.next().await, Some(ToApp::Refused { .. })));
    assert_eq!(sixth.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn another_contract_and_no_network_are_said_before_anything_is_saved() {
    let network = Network::new();
    let mut other = Channel::open(&network, &network.atlas).await;
    let mut newer = connect(TOKEN, true);
    if let FromApp::Connect { contract, .. } = &mut newer {
        *contract = 2;
    }

    other.send(&newer).await.unwrap();

    let expected = serde_json::to_value(ToApp::OtherContract { contract: 1 }).unwrap();
    assert_eq!(other.next().await, Some(expected));
    assert_eq!(other.next().await, None);
    network.runtime.set_in_network(&network.atlas, false);
    let mut alone = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(alone.next().await, Some(ToApp::NoNetwork));
    assert_eq!(alone.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_repeated_remember_saves_once_and_the_same_text_gets_the_known_id() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let first = remember(Some(network.work), "The port is 4100.", Audience::Group);
    let same_text = remember(Some(network.work), "The port is 4100.", Audience::Group);

    let (memory, is_asked) = saved(app.ask(AppRequest::Remember(first.clone())).await);
    let (repeated, _) = saved(app.ask(AppRequest::Remember(first.clone())).await);
    let (known, _) = saved(app.ask(AppRequest::Remember(same_text)).await);

    assert!(!is_asked);
    assert_eq!(memory.id, first.id);
    assert_eq!(memory.learned.at, Timestamp(1));
    assert_eq!(memory.filed.subject, "harbour");
    assert_eq!(memory.filed.heading, "Not sorted yet");
    assert_eq!(repeated, memory);
    assert_eq!(known.id, first.id);
    assert_eq!(app.texts(), ["The port is 4100."]);
    let mut taken = first;
    taken.chat = ChatId::generate();
    refused(app.ask(AppRequest::Remember(taken)).await);
}

#[tokio::test(start_paused = true)]
async fn remember_follows_the_rules_of_the_tools() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let shared = remember(Some(network.work), "atlas is slow.", Audience::EveryGroup);
    let mut alone = remember(None, "orion has the large disk.", Audience::Group);
    let long = remember(Some(network.work), &"a".repeat(4001), Audience::Group);
    let unknown = remember(Some(GroupId::generate()), "A port.", Audience::Group);

    let (memory, is_asked) = saved(app.ask(AppRequest::Remember(shared)).await);
    let asked_first = app.ask(AppRequest::Remember(alone.clone())).await;
    alone.approved = true;
    let (approved, _) = saved(app.ask(AppRequest::Remember(alone)).await);
    let too_long = refused(app.ask(AppRequest::Remember(long)).await);
    let unknown = refused(app.ask(AppRequest::Remember(unknown)).await);

    assert!(is_asked);
    assert_eq!(memory.filed.place, Place::Group(network.work));
    assert_eq!(asked_first, AppAnswer::AskFirst);
    assert_eq!(approved.filed.place, Place::EveryGroup);
    assert!(too_long.contains("4000"), "{too_long}");
    let mut there = App::connect(&network, &network.orion, TOKEN, false).await;
    there.until(ToApp::Complete).await;
    let elsewhere = remember(Some(network.work), "A port.", Audience::Group);
    let elsewhere = refused(there.ask(AppRequest::Remember(elsewhere)).await);
    assert_eq!(elsewhere, unknown);
}

fn from_mycelium(original: MemoryId, place: Place, text: &str, updated: u64) -> FromMycelium {
    FromMycelium {
        original,
        text: text.to_owned(),
        place,
        project: None,
        chat: None,
        created_at: Timestamp(1),
        updated_at: Timestamp(updated),
    }
}

#[tokio::test(start_paused = true)]
async fn an_import_says_what_became_of_each_memory() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let work = Place::Group(network.work);
    let original = MemoryId::generate();
    let nowhere = Place::Group(GroupId::generate());
    let first = vec![
        from_mycelium(original, work, "The port is 4100.", 1),
        from_mycelium(MemoryId::generate(), nowhere, "A port.", 1),
    ];
    let same = vec![from_mycelium(original, work, "The port is 4100.", 1)];
    let newer = vec![from_mycelium(original, work, "The port is 4200.", u64::MAX)];

    let first = app.ask(AppRequest::Import { memories: first }).await;
    let same = app.ask(AppRequest::Import { memories: same }).await;
    let newer = app.ask(AppRequest::Import { memories: newer }).await;

    let AppAnswer::Imported(outcomes) = first else {
        panic!("{first:?}");
    };
    assert!(matches!(
        outcomes.as_slice(),
        [Outcome::Added, Outcome::Refused { .. }]
    ));
    assert_eq!(same, AppAnswer::Imported(vec![Outcome::Known]));
    assert_eq!(newer, AppAnswer::Imported(vec![Outcome::Replaced]));
    assert_eq!(app.texts(), ["The port is 4200."]);
}

#[tokio::test(start_paused = true)]
async fn an_import_is_answered_as_if_a_memory_of_no_place_of_this_machine_did_not_exist() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;
    let (app, _) = allowed(&network, &mut window).await;
    let hidden = *app.memories.keys().next().unwrap();
    let mut there = App::connect(&network, &network.orion, TOKEN, false).await;
    there.until(ToApp::Complete).await;

    for original in [hidden, MemoryId::generate()] {
        let memory = from_mycelium(original, Place::EveryGroup, &original.to_string(), 1);
        let memories = vec![memory];
        let answer = there.ask(AppRequest::Import { memories }).await;

        assert_eq!(answer, AppAnswer::Imported(vec![Outcome::Added]));
    }
}

#[tokio::test(start_paused = true)]
async fn a_message_of_a_window_on_the_channel_of_an_app_closes_it() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));

    app.channel.send(&FromWindow::Open).await.unwrap();

    assert_eq!(app.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn an_app_can_repeat_a_request_that_the_server_cannot_read() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));
    let unknown = json!({ "ask": { "id": 900, "request": { "reboot": {} } } });
    let is_unavailable = |message: &ToApp| {
        matches!(
            message,
            ToApp::Answer {
                id: 900,
                answer: AppAnswer::Unavailable { .. }
            }
        )
    };

    app.channel.send(&unknown).await.unwrap();
    let while_it_waits = app.next().await.unwrap();
    window.answer(true).await;
    app.until(ToApp::InReach(true)).await;
    app.channel.send(&unknown).await.unwrap();
    let once_allowed = app.next().await.unwrap();

    assert!(is_unavailable(&while_it_waits), "{while_it_waits:?}");
    assert!(is_unavailable(&once_allowed), "{once_allowed:?}");
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);
    saved(app.ask(AppRequest::Remember(new)).await);
}

#[tokio::test(start_paused = true)]
async fn a_silent_channel_is_a_window_and_cannot_become_an_app() {
    let network = Network::new();
    let mut channel = Channel::open(&network, &network.atlas).await;
    let early = timeout(Duration::from_millis(1900), channel.messages.recv()).await;
    assert!(early.is_err(), "{early:?}");

    assert_eq!(channel.next().await, Some(json!({ "store": "in_reach" })));
    channel.send(&connect(TOKEN, true)).await.unwrap();

    assert_eq!(channel.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn leaving_the_network_is_not_taken_for_a_lost_permission() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut allowed, _) = allowed(&network, &mut window).await;
    let mut waiting = App::connect(&network, &network.atlas, "another-token", true).await;
    assert_eq!(waiting.next().await, Some(ToApp::Waiting));

    network.runtime.set_in_network(&network.atlas, false);

    allowed.until(ToApp::NoNetwork).await;
    assert_eq!(allowed.next().await, None);
    assert_eq!(waiting.next().await, Some(ToApp::NoNetwork));
    assert_eq!(waiting.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn a_repeated_remember_does_not_bring_back_what_was_forgotten() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);
    saved(app.ask(AppRequest::Remember(new.clone())).await);
    window.ask(Request::Forget { ids: vec![new.id] }).await;

    let again = refused(app.ask(AppRequest::Remember(new)).await);

    assert!(again.contains("forgotten"), "{again}");
    assert!(app.texts().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_repeat_that_had_got_the_id_of_the_same_text_does_not_bring_it_back() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);
    let (known, _) = saved(app.ask(AppRequest::Remember(new.clone())).await);
    let forget = Request::Forget {
        ids: vec![known.id],
    };
    window.ask(forget).await;

    let again = refused(app.ask(AppRequest::Remember(new.clone())).await);
    let mut later = new;
    later.at = Timestamp(u64::MAX);
    later.id = MemoryId::generate();
    let (later, _) = saved(app.ask(AppRequest::Remember(later)).await);

    assert!(again.contains("forgotten"), "{again}");
    assert_ne!(later.id, known.id);
}

#[tokio::test(start_paused = true)]
async fn a_request_that_waits_behind_a_disconnect_is_not_saved() {
    // Which of the two the server takes up first is left to chance.
    for _ in 0..20 {
        ask_behind_a_disconnect().await;
    }
}

async fn ask_behind_a_disconnect() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, key) = allowed(&network, &mut window).await;
    let disconnect = FromWindow::Ask {
        id: 90,
        request: Request::DisconnectApp { app: key },
    };
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);
    let ask = FromApp::Ask {
        id: 91,
        request: AppRequest::Remember(new),
    };

    window.channel.send(&disconnect).await.unwrap();
    app.channel.send(&ask).await.unwrap();

    app.until(ToApp::NotConnected).await;
    let mut later = Window::open(&network, &network.atlas).await;
    while !matches!(later.next().await, ToWindow::Store(_)) {}
    assert!(later.everything.memories.is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_app_that_waits_can_withdraw_and_nothing_else() {
    let network = Network::new();
    let mut app = App::connect(&network, &network.atlas, TOKEN, true).await;
    assert_eq!(app.next().await, Some(ToApp::Waiting));
    let new = remember(None, "The port is 4100.", Audience::EveryGroup);

    refused(app.ask(AppRequest::Remember(new)).await);
    let withdrawn = app.ask(AppRequest::Disconnect).await;

    assert_eq!(withdrawn, AppAnswer::Done);
    assert_eq!(app.next().await, None);
    let mut again = App::connect(&network, &network.atlas, TOKEN, false).await;
    assert_eq!(again.next().await, Some(ToApp::NotConnected));
}

#[tokio::test(start_paused = true)]
async fn a_group_that_leaves_the_machine_takes_its_memories_and_brings_them_back() {
    let network = Network::new();
    let here = || group("Work", [&network.atlas, &network.orion]);
    network.runtime.set_group(Some(network.work), here());
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;
    allowed(&network, &mut window).await;
    let mut app = App::connect(&network, &network.orion, TOKEN, false).await;
    app.until(ToApp::Complete).await;
    let work = Place::Group(network.work);
    let is_readable = |app: &App| {
        let rules = app.rules.as_ref().unwrap();
        rules.agents.iter().any(|rule| rule.read.contains(&work))
    };

    assert!(is_readable(&app));
    let elsewhere = group("Work", [&network.atlas]);
    network.runtime.set_group(Some(network.work), elsewhere);
    while !app.texts().is_empty() {
        app.next().await.unwrap();
    }

    network.runtime.set_group(Some(network.work), here());
    while app.texts().is_empty() {
        app.next().await.unwrap();
    }

    assert!(is_readable(&app));
}

#[tokio::test(start_paused = true)]
async fn a_memory_that_a_chat_of_the_app_used_is_counted() {
    let network = Network::new();
    network.remember("The port is 4100.").await;
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    let id = *app.memories.keys().next().unwrap();
    let chat = ChatId::generate();
    let used = AppRequest::Used {
        chat,
        group: Some(network.work),
        memories: vec![id],
    };

    assert_eq!(app.ask(used).await, AppAnswer::Done);

    let is_counted = |window: &Window| {
        let memory = window.everything.memories.get(&id);
        memory.is_some_and(|memory| memory.used.chats.iter().any(|used| used.chat == chat))
    };
    while !is_counted(&window) {
        window.next().await;
    }
}

#[tokio::test(start_paused = true)]
async fn nothing_can_be_saved_while_the_store_is_out_of_reach() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    let (mut app, _) = allowed(&network, &mut window).await;
    network.runtime.cut_off(&network.atlas);
    app.until(ToApp::InReach(false)).await;
    let new = remember(Some(network.work), "The port is 4100.", Audience::Group);

    let answer = app.ask(AppRequest::Remember(new)).await;

    assert!(
        matches!(answer, AppAnswer::Unavailable { .. }),
        "{answer:?}"
    );
}

#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use runtime_client::app::{
    Caller, FromMycelium, Runtime, ToolError,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    app::{self, ChannelId, Event as AppEvent},
    command::{
        ChatSummary, Command, CommandError, ErrorReason, FollowFrom, FromServer, MachineSummary,
        Reply,
    },
    id::{
        AppId, ChatId, GroupId, MachineId, Mark, McpServerId, Position, PromptId, Tag, Term,
        Timestamp,
    },
    log::{
        AcpMessage, AcpSide, Entry, Event, PromptAccepted, PromptQueued, Status, TurnEnded,
        TurnOutcome,
    },
    mycelium::Reading,
    raw::RawJson,
    settings::{PlaceChoice, Role, Rule},
};
use serde_json::{Value, json};
use swarm_protocol::{
    TAG,
    action::{Action, Actor, Start},
    agent::{Duty, Place},
    book::Book,
    history::Outcome,
    id::{AgentId, WakeUpId},
    time::MINUTE,
    window::{self, FromWindow, Reach},
};
use swarm_server::{
    keeper::{Keeper, now},
    rounds::{claim, due},
    server,
};
use tokio::{sync::mpsc, task::yield_now, time::timeout};

const LONG: Duration = Duration::from_secs(60);

struct Prompt {
    machine: MachineId,
    chat: ChatId,
    prompt: PromptId,
    text: String,
}

#[derive(Default)]
struct Chats {
    summaries: BTreeMap<ChatId, ChatSummary>,
    logs: BTreeMap<ChatId, Vec<Entry>>,
    deleted: BTreeSet<ChatId>,
    offline: BTreeMap<&'static str, Timestamp>,
}

impl Chats {
    fn status(&self, chat: ChatId) -> Status {
        self.summaries[&chat].status
    }
}

/// Atlas, a control plane that knows every chat, and orion, a worker that knows
/// only its own. They share the group Work. A chat runs on the one that started it.
struct Network {
    runtime: PretendRuntime,
    atlas: MachineId,
    orion: MachineId,
    work: GroupId,
    chats: Arc<Mutex<Chats>>,
    prompts: mpsc::UnboundedReceiver<Prompt>,
}

fn swarm() -> AppId {
    AppId::new(TAG)
}

impl Network {
    fn new() -> Self {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        let orion = runtime.add_machine("orion", Role::Worker);
        let work = GroupId::generate();
        runtime.set_group(Some(work), group("Work", [&atlas, &orion]));
        let chats = Arc::<Mutex<Chats>>::default();
        let (sent, prompts) = mpsc::unbounded_channel();
        let network = Self {
            runtime: runtime.clone(),
            atlas,
            orion,
            work,
            chats: chats.clone(),
            prompts,
        };
        let control_plane = network.atlas.clone();
        network
            .runtime
            .clone()
            .answer_with(move |machine, command| {
                answer(&runtime, &control_plane, &chats, &sent, machine, command)
            });
        network
    }

    /// Without servers: what each machine knows of the records.
    fn keepers(&self) -> [Keeper; 2] {
        [&self.atlas, &self.orion].map(|machine| {
            let (runtime, _) = self.runtime.start_server(&swarm(), machine);
            Keeper::new(runtime)
        })
    }

    fn start_servers(&self) {
        for machine in [&self.atlas, &self.orion] {
            self.start_server(machine);
        }
    }

    fn start_server(&self, machine: &MachineId) {
        let (runtime, events) = self.runtime.start_server(&swarm(), machine);
        tokio::spawn(server::run(runtime, events));
    }

    async fn window(&self, machine: &MachineId) -> Window {
        self.window_over(self.runtime.open_window(machine)).await
    }

    async fn window_over(
        &self,
        (runtime, messages): (Runtime, mpsc::UnboundedReceiver<FromServer>),
    ) -> Window {
        let open = app::Command::OpenChannel {
            app: swarm(),
            machine: None,
        };
        let opened = runtime.request(Command::App(open)).await.unwrap();
        let Reply::App(app::Reply::ChannelOpened { channel }) = opened else {
            panic!("no channel");
        };
        let mut window = Window {
            runtime,
            messages,
            channel,
            book: Book::default(),
            reach: None,
            has_everything: false,
            requests: 0,
        };
        window.say(&FromWindow::Open).await;
        window
            .until(|window| window.has_everything && window.reach == Some(Reach::Store))
            .await;
        window
    }

    async fn prompt(&mut self) -> Prompt {
        let prompt = timeout(LONG, self.prompts.recv()).await;
        prompt.expect("a round in time").unwrap()
    }

    /// The agent answers, and its turn ends.
    fn finish(&self, round: &Prompt, answer: &str, tokens: Option<u64>) {
        let content = RawJson::parse("[]".into()).unwrap();
        let prompt = round.prompt;
        let said = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": prompt.to_string(),
                    "content": { "type": "text", "text": answer },
                },
            },
        });
        let events: [Event; 4] = [
            PromptQueued { prompt, content }.into(),
            PromptAccepted {
                prompt,
                message_id: "m".into(),
            }
            .into(),
            AcpMessage {
                from: AcpSide::Agent,
                message: RawJson::of(&said).unwrap(),
            }
            .into(),
            TurnEnded {
                outcome: TurnOutcome::Finished,
                tokens,
            }
            .into(),
        ];
        let (entries, summary) = {
            let mut chats = self.chats.lock().unwrap();
            let log = chats.logs.entry(round.chat).or_default();
            let known = log.len();
            for event in events {
                log.push(Entry {
                    position: Position(log.len() as u64 + 1),
                    term: Term::FIRST,
                    at: now(),
                    kind: event.kind().to_owned(),
                    data: event.data().unwrap(),
                });
            }

            let entries = log[known..].to_vec();
            let summary = chats.summaries.get_mut(&round.chat).unwrap();
            summary.status = Status::Idle;
            (entries, summary.clone())
        };
        let chat = round.chat;
        let entries = FromServer::Entries { chat, entries };
        self.runtime.send(&swarm(), &round.machine, entries);
        report(&self.runtime, &self.atlas, &summary);
    }

    /// Atlas hears that orion is offline.
    fn lose_orion(&self, since: Timestamp) {
        self.runtime.cut_off(&self.orion);
        self.chats.lock().unwrap().offline.insert("orion", since);
        let changed = FromServer::NetworkChanged;
        self.runtime.send(&swarm(), &self.atlas, changed);
    }

    /// A person deletes a chat.
    fn delete(&self, round: &Prompt) {
        let mut chats = self.chats.lock().unwrap();
        chats.summaries.remove(&round.chat);
        chats.logs.remove(&round.chat);
        chats.deleted.insert(round.chat);
        drop(chats);
        let gone = FromServer::ChatGone { chat: round.chat };
        self.runtime.send(&swarm(), &round.machine, gone);
    }

    /// Everything in the chat's log was written by an owner that was cut off.
    fn rewind(&self, round: &Prompt) {
        self.chats.lock().unwrap().logs.remove(&round.chat);
        let chat = round.chat;
        let rewound = FromServer::Rewound { chat, to: None };
        self.runtime.send(&swarm(), &round.machine, rewound);
    }

    async fn call(
        &self,
        round: &Prompt,
        tool: &str,
        arguments: Value,
    ) -> Result<String, ToolError> {
        self.call_from(round.chat, Some(self.work), tool, arguments)
            .await
    }

    async fn call_from(
        &self,
        chat: ChatId,
        group: Option<GroupId>,
        tool: &str,
        arguments: Value,
    ) -> Result<String, ToolError> {
        let caller = Caller {
            chat,
            group,
            agent: "An agent".into(),
            approved: false,
        };
        let app = swarm();
        let called = self
            .runtime
            .call_tool(&app, &self.atlas, caller, tool, arguments);
        called.await.map(|output| output.text)
    }
}

fn knows(control_plane: &MachineId, machine: &MachineId, chat: &ChatSummary) -> bool {
    machine == control_plane || chat.machine.as_ref() == Some(machine)
}

/// Tells each machine that knows the chat.
fn report(runtime: &PretendRuntime, control_plane: &MachineId, chat: &ChatSummary) {
    let machines = BTreeSet::from([Some(control_plane.clone()), chat.machine.clone()]);
    for machine in machines.iter().flatten() {
        runtime.send(&swarm(), machine, FromServer::ChatChanged(chat.clone()));
    }
}

fn machine_called(name: &str) -> MachineSummary {
    MachineSummary {
        machine: MachineId::new(name),
        name: name.to_owned(),
        is_this_machine: false,
        is_online: true,
        is_resting: false,
        version: None,
        joined_at: None,
        offline_since: None,
        links: Vec::new(),
        chats: None,
        sandbox_gaps: Vec::new(),
        harness_versions: BTreeMap::new(),
        updates: None,
    }
}

fn refusal(reason: ErrorReason, message: String) -> CommandError {
    CommandError { reason, message }
}

/// What Runtime does with chats, as far as Swarm sees it.
fn answer(
    runtime: &PretendRuntime,
    control_plane: &MachineId,
    chats: &Mutex<Chats>,
    prompts: &mpsc::UnboundedSender<Prompt>,
    machine: &MachineId,
    command: &Command,
) -> Result<Reply, CommandError> {
    let mut chats = chats.lock().unwrap();
    let changed = match command {
        Command::ListMachines => {
            let names = ["atlas", "orion", "willow"];
            let machines = names.map(|name| MachineSummary {
                is_online: !chats.offline.contains_key(name),
                offline_since: chats.offline.get(name).copied(),
                ..machine_called(name)
            });
            return Ok(Reply::Machines(machines.into()));
        }
        Command::FollowChats { .. } => {
            let known = chats.summaries.values();
            let known = known.filter(|chat| knows(control_plane, machine, chat));
            return Ok(Reply::Chats(known.cloned().collect()));
        }
        Command::Follow { chat, from } => {
            let mut entries = chats.logs.get(chat).cloned().unwrap_or_default();
            let newest: Option<Mark> = entries.last().map(Entry::mark);
            let status = chats.status(*chat);
            drop(chats);
            let after = match from {
                FollowFrom::After(mark) => entries.iter().position(|entry| entry.mark() == *mark),
                _ => None,
            };
            let chat = *chat;
            if matches!(from, FollowFrom::After(_)) && after.is_none() {
                let rewound = FromServer::Rewound { chat, to: None };
                runtime.send(&swarm(), machine, rewound);
            }

            let entries = entries.split_off(after.map_or(0, |after| after + 1));
            if !entries.is_empty() {
                let entries = FromServer::Entries { chat, entries };
                runtime.send(&swarm(), machine, entries);
            }

            return Ok(Reply::Following {
                newest,
                status,
                progress: None,
                context: None,
            });
        }
        Command::StartChat(start) => {
            let is_elsewhere = chats
                .summaries
                .get(&start.chat)
                .is_some_and(|known| known.machine.as_ref() != Some(machine));
            let is_deleted = chats.deleted.contains(&start.chat);
            if is_elsewhere || is_deleted {
                let reason = if is_deleted {
                    ErrorReason::ChatDeleted
                } else {
                    ErrorReason::Conflict
                };
                let message = "Start the chat with a new ID".to_owned();
                return Err(refusal(reason, message));
            }

            let summary = ChatSummary {
                chat: start.chat,
                title: None,
                group: start.group,
                machine: Some(machine.clone()),
                place: PlaceChoice::default(),
                folder: start.folder.clone(),
                path: None,
                agent: None,
                tags: BTreeSet::from([Tag::new(TAG)]),
                status: Status::Idle,
                last_active: Timestamp(0),
                archived: false,
                repository: None,
            };
            chats.summaries.insert(start.chat, summary.clone());
            summary
        }
        Command::SendPrompt {
            chat,
            prompt,
            content,
        } => {
            let content: Value = content.read().unwrap();
            let sent = Prompt {
                machine: machine.clone(),
                chat: *chat,
                prompt: *prompt,
                text: content[0]["text"].as_str().unwrap().to_owned(),
            };
            prompts.send(sent).unwrap();
            let summary = chats.summaries.get_mut(chat).unwrap();
            summary.status = Status::Working;
            summary.clone()
        }
        other => {
            let message = format!("No test expects {other:?}");
            return Err(refusal(ErrorReason::Internal, message));
        }
    };
    drop(chats);
    report(runtime, control_plane, &changed);
    Ok(Reply::Done)
}

struct Window {
    runtime: Runtime,
    messages: mpsc::UnboundedReceiver<FromServer>,
    channel: ChannelId,
    book: Book,
    reach: Option<Reach>,
    has_everything: bool,
    requests: u64,
}

impl Window {
    async fn say(&self, message: &FromWindow) {
        self.say_raw(RawJson::of(message).unwrap()).await;
    }

    async fn say_raw(&self, message: RawJson) {
        let send = app::Command::Send {
            channel: self.channel,
            message,
        };
        self.runtime.request(Command::App(send)).await.unwrap();
    }

    /// `None` once the server has closed the channel.
    async fn hear(&mut self) -> Option<window::FromServer> {
        loop {
            let message = timeout(LONG, self.messages.recv()).await;
            match message.expect("a message in time").unwrap() {
                FromServer::App(AppEvent::Message { message, .. }) => {
                    let message: window::FromServer = message.read().unwrap();
                    self.keep(&message);
                    return Some(message);
                }
                FromServer::App(AppEvent::ChannelClosed { .. }) => return None,
                _ => {}
            }
        }
    }

    fn keep(&mut self, message: &window::FromServer) {
        match message {
            window::FromServer::Records {
                changed,
                gone,
                more,
            } => {
                changed.iter().for_each(|record| self.book.put(record));
                gone.iter().for_each(|address| self.book.remove(address));
                self.has_everything = !more;
            }
            window::FromServer::Reach(reach) => self.reach = Some(*reach),
            _ => {}
        }
    }

    async fn until(&mut self, is_so: impl Fn(&Self) -> bool) {
        while !is_so(self) {
            self.hear().await.expect("the channel is open");
        }
    }

    async fn act(&mut self, action: Action) -> Result<(), String> {
        self.requests += 1;
        let asked = self.requests;
        self.say(&FromWindow::Act {
            request: asked,
            action,
        })
        .await;
        loop {
            match self.hear().await.expect("the channel is open") {
                window::FromServer::Done { request } if request == asked => return Ok(()),
                window::FromServer::Refused { request, message } if request == asked => {
                    return Err(message);
                }
                _ => {}
            }
        }
    }

    async fn start(&mut self, name: &str, group: Option<GroupId>, duty: Duty) -> AgentId {
        let agent = AgentId::generate();
        let start = Start {
            agent,
            chat: ChatId::generate(),
            name: name.into(),
            group,
            duty,
            instructions: String::new(),
        };
        self.act(Action::Start(Box::new(start))).await.unwrap();
        agent
    }
}

fn duty() -> Duty {
    Duty {
        text: "Keep every machine below 80% full.".into(),
        timer: None,
        pushed: None,
        works_on: Vec::new(),
        may_start: 1,
        route: None,
        tokens_a_day: 5_000_000,
    }
}

/// Lets every task go on until none has anything left to do.
async fn settle() {
    for _ in 0..1000 {
        yield_now().await;
    }
}

#[tokio::test]
async fn of_two_machines_that_claim_the_same_round_the_store_lets_one() {
    let network = Network::new();
    let machines = [&network.atlas, &network.orion];
    let keepers = network.keepers();
    let (agent, start) = start(network.work);
    let started = keepers[0].act(Actor::Person, &start).await.unwrap();
    let started = started.changed.iter();
    started.for_each(|record| keepers[1].has_changed(record));

    let mut claimed = Vec::new();
    for (keeper, machine) in keepers.iter().zip(machines) {
        assert!(keeper.book().agent(agent).unwrap().claim.is_none());
        let prompt = PromptId::generate();
        let written = keeper.write(|book| {
            let wakes = due(book, agent, true, now());
            if wakes.is_empty() {
                return Ok(Vec::new());
            }

            Ok(claim(book, agent, wakes, prompt, machine, now()))
        });
        claimed.push(!written.await.unwrap().is_empty());
    }

    assert_eq!(claimed, [true, false]);
    for keeper in &keepers {
        let agent = keeper.book().agent(agent).cloned().unwrap();
        assert_eq!(agent.claim.unwrap().machine, network.atlas);
    }
}

fn start(group: GroupId) -> (AgentId, Action) {
    let agent = AgentId::generate();
    let start = Start {
        agent,
        chat: ChatId::generate(),
        name: "Disk keeper".into(),
        group: Some(group),
        duty: duty(),
        instructions: String::new(),
    };
    (agent, Action::Start(Box::new(start)))
}

#[tokio::test]
async fn an_agent_does_not_start_more_than_it_may_through_two_machines() {
    let network = Network::new();
    let keepers = network.keepers();
    let (lead, first) = start(network.work);
    let started = keepers[0].act(Actor::Person, &first).await.unwrap();
    let started = started.changed.iter();
    started.for_each(|record| keepers[1].has_changed(record));

    let by = Actor::Agent(lead);
    let child = || {
        let (_, mut child) = start(network.work);
        if let Action::Start(child) = &mut child {
            child.duty.may_start = 0;
        }

        child
    };
    assert!(keepers[0].act(by, &child()).await.is_ok());
    let refused = keepers[1].act(by, &child()).await.unwrap_err();
    assert!(refused.to_string().contains("at one time"), "{refused}");
}

#[tokio::test]
async fn more_agents_than_fit_in_one_write_are_paused() {
    let network = Network::new();
    let [keeper, _] = network.keepers();
    for _ in 0..70 {
        let (_, start) = start(network.work);
        keeper.act(Actor::Person, &start).await.unwrap();
    }

    let paused = keeper.act(Actor::Person, &Action::PauseEveryAgent).await;
    assert_eq!(paused.unwrap().changed.len(), 140);
    let book = keeper.book();
    assert!(book.agents.values().all(|kept| kept.value.paused));
}

#[tokio::test]
async fn a_round_starts_where_the_chat_is_and_not_on_a_machine_that_cannot_see_it() {
    let mut network = Network::new();
    network.start_server(&network.atlas);
    let mut window = network.window(&network.atlas).await;
    let agent = window
        .start("Disk keeper", Some(network.work), duty())
        .await;
    let first = network.prompt().await;
    network.finish(&first, "Freed 4 GB on atlas.", None);
    window
        .until(|window| window.book.rounds.contains_key(&agent))
        .await;

    network.start_server(&network.orion);
    let mut far = network.window(&network.orion).await;
    for _ in 0..3 {
        far.act(run_now(agent)).await.unwrap();
        let round = network.prompt().await;
        assert_eq!((&round.machine, round.chat), (&network.atlas, first.chat));
        network.finish(&round, "Freed 1 GB on atlas.", None);
        far.until(|window| {
            let rounds = window.book.rounds.get(&agent);
            rounds.is_some_and(|rounds| rounds.contains_key(&round.prompt))
        })
        .await;
    }
}

fn on(machines: &[&MachineId]) -> Duty {
    let places = machines.iter().map(|machine| Place {
        machine: (*machine).clone(),
        folder: None,
    });
    Duty {
        works_on: places.collect(),
        ..duty()
    }
}

fn give(agent: AgentId, group: GroupId, duty: Duty) -> Action {
    Action::ChangeDuty {
        agent,
        duty: Box::new(duty),
        group: Some(group),
        chat: ChatId::generate(),
    }
}

#[tokio::test]
async fn a_round_waits_for_the_machine_of_the_duty_although_another_is_there_first() {
    let mut network = Network::new();
    network.start_server(&network.atlas);
    let mut window = network.window(&network.atlas).await;
    let only_orion = on(&[&network.orion]);
    let agent = window
        .start("Disk keeper", Some(network.work), only_orion)
        .await;
    settle().await;
    assert!(network.prompts.try_recv().is_err(), "it ran on atlas");
    assert!(window.book.agent(agent).unwrap().claim.is_none());

    network.start_server(&network.orion);
    let round = network.prompt().await;
    assert_eq!(round.machine, network.orion);
}

#[tokio::test]
async fn an_agent_on_a_machine_that_its_duty_does_not_name_goes_on_where_it_does() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = network.work;
    let only_atlas = on(&[&network.atlas]);
    let agent = window.start("Disk keeper", Some(work), only_atlas).await;
    let first = network.prompt().await;
    assert_eq!(first.machine, network.atlas);

    let only_orion = on(&[&network.orion]);
    window.act(give(agent, work, only_orion)).await.unwrap();
    network.finish(&first, "atlas is at 61%.", None);
    window
        .until(|window| window.book.agent(agent).unwrap().chat != first.chat)
        .await;
    let ended = &window.book.rounds[&agent][&first.prompt].value;
    assert_eq!(ended.summary, "atlas is at 61%.");

    window.act(run_now(agent)).await.unwrap();
    let second = network.prompt().await;
    assert_eq!(second.machine, network.orion);
    assert!(second.text.contains("It is about: orion."));
}

#[tokio::test]
async fn a_round_asked_for_right_after_the_duty_changed_starts_on_the_new_machine() {
    for restarted in [false, true] {
        for to_orion in [true, false] {
            let mut network = Network::new();
            network.start_servers();
            let (old, new) = if to_orion {
                (network.atlas.clone(), network.orion.clone())
            } else {
                (network.orion.clone(), network.atlas.clone())
            };
            let mut window = network.window(&network.atlas).await;
            let work = network.work;
            let agent = window.start("Disk keeper", Some(work), on(&[&old])).await;
            let first = network.prompt().await;
            assert_eq!(first.machine, old);
            network.finish(&first, "61% are used.", None);
            window
                .until(|window| window.book.rounds.contains_key(&agent))
                .await;
            settle().await;
            if restarted {
                network.start_servers();
                window = network.window(&network.atlas).await;
            }

            window.act(give(agent, work, on(&[&new]))).await.unwrap();
            window.act(run_now(agent)).await.unwrap();

            let second = network.prompt().await;
            assert_eq!(second.machine, new, "restarted: {restarted}");
            assert_ne!(second.chat, first.chat);
        }
    }
}

#[tokio::test]
async fn a_chat_whose_machine_is_not_known_gets_no_round_of_another_machine() {
    let mut network = Network::new();
    network.start_servers();
    let (atlas, orion) = (network.atlas.clone(), network.orion.clone());
    let mut window = network.window(&atlas).await;
    let work = network.work;
    let agent = window.start("Disk keeper", Some(work), on(&[&orion])).await;
    let first = network.prompt().await;
    network.finish(&first, "61% are used.", None);
    window
        .until(|window| window.book.rounds.contains_key(&agent))
        .await;
    settle().await;
    network.runtime.cut_off(&orion);
    window.act(give(agent, work, on(&[&atlas]))).await.unwrap();
    window.act(run_now(agent)).await.unwrap();

    let mut summary = network.chats.lock().unwrap().summaries[&first.chat].clone();
    summary.machine = None;
    for _ in 0..2 {
        let unknown = FromServer::ChatChanged(summary.clone());
        network.runtime.send(&swarm(), &atlas, unknown);
        settle().await;
    }

    network.runtime.reconnect(&orion);

    let second = network.prompt().await;
    assert_eq!(second.machine, atlas);
    assert_ne!(second.chat, first.chat);
}

#[tokio::test]
async fn an_agent_leaves_a_machine_that_is_offline_and_not_in_its_duty() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = network.work;
    let only_orion = on(&[&network.orion]);
    let agent = window.start("Disk keeper", Some(work), only_orion).await;
    let first = network.prompt().await;
    network.finish(&first, "orion is at 74%.", None);
    window
        .until(|window| window.book.rounds.contains_key(&agent))
        .await;

    network.lose_orion(now());
    settle().await;
    window.act(run_now(agent)).await.unwrap();
    settle().await;
    assert!(network.prompts.try_recv().is_err(), "orion is offline");

    let only_atlas = on(&[&network.atlas]);
    window.act(give(agent, work, only_atlas)).await.unwrap();
    let second = network.prompt().await;
    assert_eq!(second.machine, network.atlas);
    assert_ne!(second.chat, first.chat);
}

#[tokio::test]
async fn a_round_on_a_lost_machine_of_no_duty_ends_after_ten_minutes_and_is_not_repeated() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = network.work;
    let only_orion = on(&[&network.orion]);
    let agent = window.start("Disk keeper", Some(work), only_orion).await;
    let first = network.prompt().await;
    let only_atlas = on(&[&network.atlas]);
    window.act(give(agent, work, only_atlas)).await.unwrap();

    network.lose_orion(now());
    settle().await;
    window.act(run_now(agent)).await.unwrap();
    settle().await;
    assert!(
        network.prompts.try_recv().is_err(),
        "orion may be back soon"
    );

    network.lose_orion(Timestamp(now().0 - 10 * MINUTE));
    window.act(run_now(agent)).await.unwrap();
    let second = network.prompt().await;
    assert_eq!(second.machine, network.atlas);
    assert_ne!((second.prompt, second.chat), (first.prompt, first.chat));
    window
        .until(|window| window.book.rounds.contains_key(&agent))
        .await;
    let lost = &window.book.rounds[&agent][&first.prompt].value;
    assert_eq!(lost.outcome, Outcome::Failed);
}

#[tokio::test]
async fn an_agent_goes_on_in_a_new_chat_when_its_chat_was_deleted() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let agent = window
        .start("Disk keeper", Some(network.work), duty())
        .await;
    let first = network.prompt().await;
    settle().await;

    network.delete(&first);
    window
        .until(|window| {
            let agent = window.book.agent(agent).unwrap();
            agent.chat != first.chat
        })
        .await;
    let stopped = &window.book.rounds[&agent][&first.prompt].value;
    assert_eq!(stopped.outcome, Outcome::Stopped);

    window.act(run_now(agent)).await.unwrap();
    let second = network.prompt().await;
    assert_ne!(second.chat, first.chat);
}

#[tokio::test]
async fn a_round_that_an_owner_lost_is_followed_by_the_ones_that_replace_it() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let agent = window
        .start("Disk keeper", Some(network.work), duty())
        .await;
    let first = network.prompt().await;
    network.finish(&first, "Freed 4 GB on atlas.", None);
    window
        .until(|window| window.book.rounds.contains_key(&agent))
        .await;

    network.rewind(&first);
    let asked = Prompt {
        prompt: PromptId::generate(),
        ..first
    };
    network.finish(&asked, "atlas is at 61%.", None);
    window
        .until(|window| window.book.rounds[&agent].contains_key(&asked.prompt))
        .await;
}

fn run_now(agent: AgentId) -> Action {
    let id = WakeUpId::generate();
    Action::RunNow { agent, id }
}

#[tokio::test]
async fn a_request_that_the_server_cannot_read_is_answered_with_an_error() {
    let network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let unknown = r#"{"act":{"request":900,"action":{"reboot":{}}}}"#.to_owned();

    window.say_raw(RawJson::parse(unknown).unwrap()).await;

    let message = loop {
        let heard = window.hear().await.expect("the channel is open");
        if let window::FromServer::Refused {
            request: 900,
            message,
        } = heard
        {
            break message;
        }
    };
    assert!(message.starts_with("The Swarm server is a different version"));
    window
        .start("Disk keeper", Some(network.work), duty())
        .await;
}

#[tokio::test]
async fn a_window_has_what_is_gone_before_it_hears_that_it_is_done() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let agent = window
        .start("Disk keeper", Some(network.work), duty())
        .await;
    network.prompt().await;
    window.act(Action::Delete { agent }).await.unwrap();
    assert!(window.book.agent(agent).is_none());
}

#[tokio::test]
async fn a_round_runs_once_and_every_window_sees_what_came_of_it() {
    let mut network = Network::new();
    network.start_servers();
    let mut near = network.window(&network.atlas).await;
    let mut far = network.window(&network.orion).await;

    let agent = near.start("Disk keeper", Some(network.work), duty()).await;
    let round = network.prompt().await;
    settle().await;
    assert!(network.prompts.try_recv().is_err(), "it started twice");
    assert!(round.text.contains("Keep every machine below 80% full."));

    network.finish(&round, "Freed 4 GB on atlas.", Some(1200));
    for window in [&mut near, &mut far] {
        window
            .until(|window| window.book.rounds.contains_key(&agent))
            .await;
        let kept = &window.book.rounds[&agent][&round.prompt].value;
        assert_eq!(kept.outcome, Outcome::Done);
        assert_eq!(kept.summary, "Freed 4 GB on atlas.");
        assert_eq!(kept.tokens, Some(1200));
        assert!(window.book.agent(agent).unwrap().claim.is_none());
    }
}

#[tokio::test]
async fn what_one_agent_says_starts_a_round_of_the_other() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = Some(network.work);
    window.start("Release captain", work, duty()).await;
    let captain = network.prompt().await;
    let reviewer = window.start("Reviewer", work, duty()).await;
    let first = network.prompt().await;
    network.finish(&first, "Nothing to review.", None);
    window
        .until(|window| window.book.rounds.contains_key(&reviewer))
        .await;

    let said = json!({
        "title": "Release harbour before billing?",
        "with": [reviewer],
        "text": "Is harbour ready?",
    });
    network.call(&captain, "say", said).await.unwrap();

    let second = network.prompt().await;
    assert_eq!(second.chat, first.chat);
    assert!(second.text.contains("Is harbour ready?"));
    assert!(second.text.contains("Release captain"));
}

#[tokio::test]
async fn an_agent_started_by_another_gets_its_tokens_up_to_those_of_the_other() {
    for (own, expected) in [(100_000_000, 20_000_000), (5_000_000, 5_000_000)] {
        let mut network = Network::new();
        network.start_servers();
        let mut window = network.window(&network.atlas).await;
        let lead_duty = Duty {
            tokens_a_day: own,
            ..duty()
        };
        let lead = window
            .start("Project lead", Some(network.work), lead_duty)
            .await;
        let round = network.prompt().await;

        let helper = json!({ "name": "Reviewer", "duty": { "text": "Read harbour." } });
        network.call(&round, "start_agent", helper).await.unwrap();

        window
            .until(|window| !window.book.started_by(lead).is_empty())
            .await;
        let started = window.book.started_by(lead)[0];
        let started = window.book.agent(started).unwrap();
        assert_eq!(started.duty.tokens_a_day, expected);
    }
}

#[tokio::test]
async fn a_chat_without_a_duty_can_read_and_cannot_act() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = Some(network.work);
    let agent = window.start("Disk keeper", work, duty()).await;
    let round = network.prompt().await;
    let elsewhere = Prompt {
        chat: ChatId::generate(),
        ..round
    };

    let listed = network.call(&elsewhere, "list_agents", json!({})).await;
    assert!(listed.unwrap().contains("Disk keeper"));

    let stopped = network.call(&elsewhere, "stop_any_agent", json!({ "agent": agent }));
    assert!(matches!(stopped.await, Err(ToolError::Failed(_))));
}

fn disk_keeper(works_on: Value) -> Value {
    json!({
        "name": "Disk keeper",
        "duty": { "text": "Report how full the disk is.", "works_on": works_on },
    })
}

fn why(refused: Result<String, ToolError>) -> String {
    match refused {
        Err(ToolError::Failed(message)) => message,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn an_assistant_without_a_duty_starts_an_agent_on_a_machine_of_its_group() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let assistant = ChatId::generate();
    let work = Some(network.work);

    let keeper = disk_keeper(json!(["orion"]));
    let started = network.call_from(assistant, work, "start_agent", keeper);
    let started = started.await.unwrap();
    assert!(started.contains("Nothing tells you when one of its rounds ends"));

    let round = network.prompt().await;
    assert!(
        round
            .text
            .contains("A chat without a duty in Swarm started you.")
    );
    window.until(|window| !window.book.agents.is_empty()).await;
    let (id, kept) = window.book.agents.first_key_value().unwrap();
    assert!(started.contains(&id.to_string()));
    assert_eq!(kept.group(), work);
    let agent = &kept.value;
    assert_eq!(
        (agent.started_by, agent.started_by_chat),
        (None, Some(assistant))
    );
    let orion = Place {
        machine: network.orion.clone(),
        folder: None,
    };
    assert_eq!(agent.duty.works_on, [orion]);
    assert_eq!((agent.duty.may_start, agent.duty.route), (0, None));
    assert_eq!(agent.duty.tokens_a_day, 20_000_000);

    let listed = network.call_from(assistant, work, "list_agents", json!({}));
    assert!(listed.await.unwrap().contains(r#""started_by_you":true"#));
}

#[tokio::test]
async fn a_chat_without_a_duty_has_to_name_machines_that_its_group_may_use() {
    let network = Network::new();
    network.start_servers();
    network.window(&network.atlas).await;
    let assistant = ChatId::generate();
    let work = Some(network.work);
    for works_on in [
        json!([]),
        json!(["willow"]),
        json!(["orion", "willow"]),
        json!(["/srv/ledger"]),
    ] {
        let keeper = disk_keeper(works_on.clone());
        let refused = network.call_from(assistant, work, "start_agent", keeper);
        let message = why(refused.await);
        assert!(message.contains("atlas, orion"), "{works_on}: {message}");
    }

    let mut keeper = disk_keeper(json!(["orion"]));
    keeper["duty"]["when_branch_pushed"] = json!("release");
    let refused = network.call_from(assistant, work, "start_agent", keeper);
    assert!(why(refused.await).contains("Leave the branch out"));

    let without_orion = group("Work", [&network.atlas]);
    network.runtime.set_group(work, without_orion);
    settle().await;
    let keeper = disk_keeper(json!(["orion"]));
    let refused = network.call_from(assistant, work, "start_agent", keeper);
    assert!(why(refused.await).contains("orion is no machine"));

    let window = network.window(&network.atlas).await;
    assert!(window.book.agents.is_empty());
}

#[tokio::test]
async fn a_chat_without_a_duty_acts_only_on_agents_that_it_started_in_its_group() {
    let mut network = Network::new();
    let home = GroupId::generate();
    let machines = group("Home", [&network.atlas]);
    network.runtime.set_group(Some(home), machines);
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = Some(network.work);
    let foreign = window.start("Gardener", work, duty()).await;
    network.prompt().await;
    let assistant = ChatId::generate();
    let keeper = disk_keeper(json!(["atlas"]));
    let started = network.call_from(assistant, work, "start_agent", keeper);
    started.await.unwrap();
    network.prompt().await;
    window.until(|window| window.book.agents.len() == 2).await;
    let mut agents = window.book.agents.keys().copied();
    let own = agents.find(|agent| *agent != foreign).unwrap();
    let of = |agent: AgentId| json!({ "agent": agent });
    let new_duty = |agent: AgentId| json!({ "agent": agent, "duty": { "text": "Free space." } });

    for (chat, group, agent) in [
        (assistant, work, foreign),
        (ChatId::generate(), work, own),
        (assistant, Some(home), own),
    ] {
        for (tool, arguments) in [
            ("change_duty", new_duty(agent)),
            ("stop_own_agent", of(agent)),
            ("resume_own_agent", of(agent)),
            ("archive_own_agent", of(agent)),
            ("restore_own_agent", of(agent)),
            ("stop_any_agent", of(agent)),
            ("delete_agent", of(agent)),
        ] {
            why(network.call_from(chat, group, tool, arguments).await);
        }
    }

    let call = |tool, arguments| network.call_from(assistant, work, tool, arguments);
    call("change_duty", new_duty(own)).await.unwrap();
    call("stop_own_agent", of(own)).await.unwrap();
    window
        .until(|window| window.book.agent(own).unwrap().paused)
        .await;
    let changed = window.book.agent(own).unwrap();
    assert_eq!(changed.duty.text, "Free space.");
    assert_eq!(changed.duty.works_on[0].machine, network.atlas);
    assert!(!window.book.agent(foreign).unwrap().paused);

    call("resume_own_agent", of(own)).await.unwrap();
    window
        .until(|window| !window.book.agent(own).unwrap().paused)
        .await;

    call("archive_own_agent", of(own)).await.unwrap();
    let listed = call("list_agents", json!({})).await.unwrap();
    assert!(!listed.contains(&own.to_string()));
    assert!(listed.contains(&foreign.to_string()));
    call("restore_own_agent", of(own)).await.unwrap();
    let listed = call("list_agents", json!({})).await.unwrap();
    assert!(listed.contains(&own.to_string()));
    window
        .until(|window| {
            let agent = window.book.agent(own).unwrap();
            agent.paused && !agent.is_archived()
        })
        .await;

    call("delete_agent", of(own)).await.unwrap();
    window
        .until(|window| window.book.agent(own).is_none())
        .await;
    assert!(window.book.agent(foreign).is_some());
}

#[tokio::test]
async fn only_chats_of_agents_are_offered_what_needs_a_duty() {
    let network = Network::new();
    network.start_servers();
    let mut agent = network.runtime.open_tools(&swarm(), &network.atlas).await;

    let listed = agent.request("tools/list", json!({})).await.unwrap();

    let tools = listed["tools"].as_array().unwrap();
    let mut for_agents = BTreeSet::new();
    for tool in tools {
        if tool["_meta"]["mycelium/only_for"] == json!([TAG]) {
            for_agents.insert(tool["name"].as_str().unwrap());
        }
    }

    let expected = [
        "cancel_wake_up",
        "end_talk",
        "finish_round",
        "unwatch_agent",
        "wake_me",
        "watch_agent",
    ];
    assert_eq!(for_agents, expected.into());
}

#[tokio::test]
async fn an_agent_is_known_on_a_control_plane_node_that_its_group_does_not_use() {
    let mut network = Network::new();
    let willow = network.runtime.add_machine("willow", Role::ControlPlane);
    network.start_servers();
    network.start_server(&willow);
    let mut window = network.window(&network.atlas).await;
    window
        .start("Disk keeper", Some(network.work), on(&[&network.orion]))
        .await;
    let round = network.prompt().await;
    let caller = Caller {
        chat: round.chat,
        group: Some(network.work),
        agent: "Disk keeper".into(),
        approved: false,
    };
    let wake = json!({ "in_minutes": 5, "note": "Look again." });

    let app = swarm();
    let called = network
        .runtime
        .call_tool(&app, &willow, caller, "wake_me", wake);

    called.await.unwrap();
}

#[tokio::test]
async fn an_agent_starts_no_round_on_a_control_plane_node_that_its_group_does_not_use() {
    let mut network = Network::new();
    let only_orion = group("Work", [&network.orion]);
    network.runtime.set_group(Some(network.work), only_orion);
    network.start_servers();
    let mut window = network.window(&network.atlas).await;

    window.start("Gardener", Some(network.work), duty()).await;

    assert_eq!(network.prompt().await.machine, network.orion);
}

#[tokio::test]
async fn a_chat_without_a_duty_messages_its_agent_and_reads_the_report_in_full() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = Some(network.work);
    let foreign = window.start("Gardener", work, duty()).await;
    network.prompt().await;
    let assistant = ChatId::generate();
    let keeper = disk_keeper(json!(["atlas"]));
    let started = network.call_from(assistant, work, "start_agent", keeper);
    let started = started.await.unwrap();
    assert!(started.contains("swarm_say") && started.contains("swarm_read_talk"));
    let first = network.prompt().await;
    network.finish(&first, "atlas is at 61%.", None);
    window.until(|window| !window.book.rounds.is_empty()).await;
    let mut agents = window.book.agents.keys().copied();
    let own = agents.find(|agent| *agent != foreign).unwrap();

    let ask = |agent: AgentId| json!({ "title": "Your report", "with": [agent], "text": "Send me all of it." });
    let refused = network.call_from(assistant, work, "say", ask(foreign));
    assert!(why(refused.await).contains("those that you started yourself"));
    let refused = network.call_from(ChatId::generate(), work, "say", ask(own));
    assert!(why(refused.await).contains("You did not start that agent"));

    let said = network.call_from(assistant, work, "say", ask(own)).await;
    assert!(said.unwrap().contains("swarm_read_talk"));
    let second = network.prompt().await;
    assert_eq!(second.chat, first.chat);
    assert!(second.text.contains("The chat that started you"));
    assert!(second.text.contains("> Send me all of it."));
    window.until(|window| !window.book.talks.is_empty()).await;
    let talk = *window.book.talks.keys().next().unwrap();
    let report = format!("atlas is at 61%.\n{}The end.", "A folder. ".repeat(300));
    let answer = json!({ "talk": talk, "text": report });
    network.call(&second, "say", answer).await.unwrap();

    let talk = json!({ "talk": talk });
    let read = network.call_from(assistant, work, "read_talk", talk.clone());
    let read: Value = serde_json::from_str(&read.await.unwrap()).unwrap();
    assert_eq!(read["messages"][0]["from"], "A chat without a duty");
    assert_eq!(read["messages"][1]["from"], "Disk keeper");
    assert_eq!(read["messages"][1]["text"], report);

    for (tool, arguments) in [
        ("end_talk", talk),
        ("watch_agent", json!({ "agent": own })),
        ("finish_round", json!({ "summary": "Done." })),
    ] {
        let refused = network.call_from(assistant, work, tool, arguments);
        assert!(
            why(refused.await).contains("you can start agents"),
            "{tool}"
        );
    }
}

#[tokio::test]
async fn always_allow_lets_a_chat_without_a_duty_start_an_agent_without_a_question() {
    let mut network = Network::new();
    let work = Some(network.work);
    let mut allowing = group("Work", [&network.atlas, &network.orion]);
    let rules = [("start_agent".to_owned(), Rule::Allow)];
    allowing
        .tools
        .insert(McpServerId::of_app(&swarm()), rules.into());
    network.runtime.set_group(work, allowing);
    network.start_servers();
    network.window(&network.atlas).await;

    let keeper = disk_keeper(json!(["atlas"]));
    let started = network.call_from(ChatId::generate(), work, "start_agent", keeper);
    started.await.unwrap();
    let round = network.prompt().await;
    assert!(round.text.contains("Report how full the disk is."));
}

#[tokio::test]
async fn an_agent_gets_past_no_limit_as_a_chat_without_a_duty() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let work = Some(network.work);
    let may_start_none = Duty {
        may_start: 0,
        ..duty()
    };
    let lead = window.start("Project lead", work, may_start_none).await;
    let round = network.prompt().await;
    let keeper = || disk_keeper(json!(["atlas"]));
    let refused = network.call(&round, "start_agent", keeper()).await;
    assert!(why(refused).contains("Your own duty is not about atlas"));
    let helper = json!({ "name": "Helper", "duty": { "text": "Read harbour." } });
    let refused = network.call(&round, "start_agent", helper).await;
    assert!(why(refused).contains("does not let you start"));

    network.finish(&round, "Nothing to do.", None);
    window
        .until(|window| window.book.rounds.contains_key(&lead))
        .await;
    let moved = Action::ChangeDuty {
        agent: lead,
        duty: Box::new(duty()),
        group: None,
        chat: ChatId::generate(),
    };
    window.act(moved).await.unwrap();
    let refused = network.call(&round, "start_agent", keeper()).await;
    assert!(why(refused).contains("Only an agent with a duty"));

    window.act(Action::Delete { agent: lead }).await.unwrap();
    let refused = network.call(&round, "start_agent", keeper()).await;
    assert!(why(refused).contains("Only an agent with a duty"));
}

#[tokio::test]
async fn a_window_or_phone_sees_only_the_groups_of_its_machine() {
    let mut network = Network::new();
    let home = GroupId::generate();
    let only_atlas = group("Home", [&network.atlas]);
    network.runtime.set_group(Some(home), only_atlas);
    network.start_servers();
    let mut near = network.window(&network.atlas).await;
    let hidden = near.start("Gardener", Some(home), duty()).await;
    let round = network.prompt().await;
    assert_eq!(round.machine, network.atlas);

    let mut far = network.window(&network.orion).await;
    assert!(far.book.agent(hidden).is_none());
    let refused = far.act(Action::Pause { agent: hidden }).await;
    assert!(refused.is_err());

    let seen = far.start("Disk keeper", Some(network.work), duty()).await;
    assert!(far.book.agent(seen).is_some());
    assert!(far.book.agent(hidden).is_none());

    let phone = network.runtime.add_machine("willow", Role::Viewer);
    for (through, sees) in [(&network.atlas, true), (&network.orion, false)] {
        let connection = network.runtime.open_phone(&phone, through);
        let at_phone = network.window_over(connection).await;
        assert!(at_phone.book.agent(seen).is_some());
        assert_eq!(at_phone.book.agent(hidden).is_some(), sees);
    }
}

#[tokio::test]
async fn a_window_that_may_see_another_group_now_is_opened_again() {
    let network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.orion).await;
    let work = Some(network.work);
    window.start("Disk keeper", work, duty()).await;

    let without_orion = group("Work", [&network.atlas]);
    network.runtime.set_group(work, without_orion);

    while window.hear().await.is_some() {}
}

#[tokio::test]
async fn an_agent_is_back_when_its_group_comes_back_to_a_machine() {
    let network = Network::new();
    network.start_servers();
    let work = Some(network.work);
    let mut window = network.window(&network.orion).await;
    let agent = window.start("Disk keeper", work, duty()).await;

    network
        .runtime
        .set_group(work, group("Work", [&network.atlas]));
    settle().await;
    let without = network.window(&network.orion).await;
    assert!(without.book.agent(agent).is_none());

    let both = group("Work", [&network.atlas, &network.orion]);
    network.runtime.set_group(work, both);
    settle().await;
    let again = network.window(&network.orion).await;
    assert!(again.book.agent(agent).is_some());
}

#[tokio::test]
async fn a_machine_that_is_cut_off_says_so_and_goes_on_afterwards() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.orion).await;

    network.runtime.cut_off(&network.orion);
    window
        .until(|window| window.reach == Some(Reach::OutOfReach))
        .await;
    network.runtime.reconnect(&network.orion);
    window
        .until(|window| window.reach == Some(Reach::Store))
        .await;

    window
        .start("Disk keeper", Some(network.work), duty())
        .await;
    network.prompt().await;
}

/// What Mycelium exports about one agent on duty in this group.
fn export(agent: AgentId, group: GroupId) -> Vec<u8> {
    let document = json!({
        "groups": [{ "id": group, "name": "Garden" }],
        "machines": [],
        "projects": [],
        "duties": [{
            "holder": { "id": agent, "name": "Gardener", "group_id": group },
            "text": "Water the beans.",
            "role": null,
            "paused": false,
            "overseer": false,
            "wake_every_seconds": 7200,
            "wake_on": [],
            "five_hour_limit": 80.0,
            "weekly_limit": 80.0,
            "daily_token_cap": 5_000_000,
            "project_ids": [],
            "branch_prefix": "",
            "comment_write_up": false,
            "post_digest": false,
            "docker": false,
        }],
    });
    serde_json::to_vec(&document).unwrap()
}

#[tokio::test]
async fn a_window_imports_an_agent_whose_group_is_made_and_it_does_not_start() {
    let mut network = Network::new();
    network.start_servers();
    let mut window = network.window(&network.atlas).await;
    let find = FromWindow::FindInMycelium { request: 1 };
    window.say(&find).await;
    let needs = window::FromServer::MyceliumNeeds {
        request: 1,
        needs: window::Needs::SignIn,
    };
    assert_eq!(window.hear().await, Some(needs));

    let (agent, garden) = (AgentId::generate(), GroupId::generate());
    let runtime = network.runtime.clone();
    runtime.answer_mycelium_with(move |reading| {
        assert_eq!(*reading, Reading::Duties);
        FromMycelium::Gave(export(agent, garden))
    });
    window.say(&find).await;
    let Some(window::FromServer::InMycelium { found, .. }) = window.hear().await else {
        panic!("no agent was found");
    };
    let done = window::FromServer::Done { request: 1 };
    assert_eq!(window.hear().await, Some(done));

    let import = Action::Import(Box::new(found.start));
    window.act(import).await.unwrap();
    window
        .until(|window| window.book.agent(agent).is_some())
        .await;
    assert_eq!(window.book.group_of(agent), Some(Some(garden)));
    assert!(window.book.agent(agent).unwrap().held);

    let other = window.start("Reviewer", Some(network.work), duty()).await;
    let first = network.prompt().await;
    assert_eq!(first.chat, window.book.agent(other).unwrap().chat);
}

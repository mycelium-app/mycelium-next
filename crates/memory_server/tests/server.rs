//! The whole server, on a Runtime in memory.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use memory_protocol::{
    memory::{Filed, MemoryId, Place},
    message::{Everything, FromWindow, Imported, Reply, Request, Store, ToWindow},
};
use memory_server::server;
use runtime_client::app::{
    Caller, Runtime, ToolError, ToolOutput,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    command::{self, Command, FromServer},
    id::{AppId, ChatId, GroupId, MachineId},
    raw::RawJson,
    settings::Role,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc::UnboundedReceiver, time::timeout};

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

    async fn call(
        &self,
        machine: &MachineId,
        tool: &str,
        arguments: Value,
    ) -> Result<ToolOutput, ToolError> {
        let caller = Caller {
            chat: ChatId::generate(),
            group: Some(self.work),
            agent: "Fix the upload".to_owned(),
            approved: false,
        };
        let call = self
            .runtime
            .call_tool(&self.app, machine, caller, tool, arguments);
        call.await
    }
}

/// A window, with what it was sent.
struct Window {
    runtime: Runtime,
    messages: UnboundedReceiver<FromServer>,
    channel: ChannelId,
    everything: Everything,
}

impl Window {
    async fn open(network: &Network, on: &MachineId) -> Self {
        Self::over(network, network.runtime.open_window(on), None).await
    }

    async fn over(
        network: &Network,
        (runtime, messages): (Runtime, UnboundedReceiver<FromServer>),
        machine: Option<MachineId>,
    ) -> Self {
        let open = app::Command::OpenChannel {
            app: network.app.clone(),
            machine,
        };
        let opened = runtime.request(Command::App(open)).await.unwrap();
        let command::Reply::App(app::Reply::ChannelOpened { channel }) = opened else {
            panic!("{opened:?}");
        };
        let window = Self {
            runtime,
            messages,
            channel,
            everything: Everything::default(),
        };
        window.send(FromWindow::Open).await;
        window
    }

    async fn send(&self, message: FromWindow) {
        self.send_raw(RawJson::of(&message).unwrap()).await;
    }

    async fn send_raw(&self, message: RawJson) {
        let channel = self.channel;
        let send = app::Command::Send { channel, message };
        self.runtime.request(Command::App(send)).await.unwrap();
    }

    /// Takes in updates until something else comes.
    async fn next(&mut self) -> ToWindow {
        loop {
            let message = timeout(Duration::from_secs(10), self.messages.recv());
            let message = message.await.unwrap().unwrap();
            let FromServer::App(Event::Message { message, .. }) = message else {
                continue;
            };
            match message.read().unwrap() {
                ToWindow::Update(update) => {
                    self.everything.apply(update);
                    self.send(FromWindow::Applied).await;
                }
                other => return other,
            }
        }
    }

    /// Takes in updates until there is nothing more to wait for.
    async fn wait_for(&mut self, is_there: impl Fn(&Everything) -> bool) {
        while !is_there(&self.everything) {
            let message = timeout(Duration::from_secs(10), self.messages.recv());
            let message = message.await.unwrap().unwrap();
            if let FromServer::App(Event::Message { message, .. }) = message
                && let ToWindow::Update(update) = message.read().unwrap()
            {
                self.everything.apply(update);
                self.send(FromWindow::Applied).await;
            }
        }
    }
}

fn new(text: &str) -> Value {
    json!({ "text": text, "subject": "harbour", "heading": "Testing" })
}

#[tokio::test]
async fn what_an_agent_remembers_on_one_machine_is_recalled_on_another_and_shown() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));

    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    let note = saved.await.unwrap().note;
    window
        .wait_for(|everything| everything.memories.len() == 1)
        .await;

    assert_eq!(note.unwrap(), "Remembered for Work: The port is 4100.");
    network.start(&network.atlas);
    let query = json!({ "query": "port" });
    let found = network.call(&network.atlas, "recall", query).await.unwrap();
    assert!(found.text.contains("4100"));
}

#[tokio::test]
async fn two_machines_that_change_the_same_memory_at_once_both_succeed() {
    let network = Network::new();
    let willow = network.runtime.add_machine("willow", Role::ControlPlane);
    network.start(&willow);
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    let mut windows = [
        Window::open(&network, &network.atlas).await,
        Window::open(&network, &willow).await,
    ];
    for window in &mut windows {
        window
            .wait_for(|everything| everything.memories.len() == 1)
            .await;
    }

    let id = *windows[0].everything.memories.keys().next().unwrap();
    let change = |more: Value| {
        let mut change = json!({ "id": id.to_string() });
        let fields = more.as_object().unwrap().clone();
        change.as_object_mut().unwrap().extend(fields);
        change
    };
    let version = windows[0].everything.memories[&id].text_from().0;
    let text = json!({ "text": "The port is 4200.", "version": version.to_string() });
    let text = change(text);
    let heading = change(json!({ "heading": "Ports" }));
    let (one, other) = tokio::join!(
        network.call(&network.atlas, "change_memory", text),
        network.call(&willow, "change_memory", heading),
    );
    one.unwrap();
    other.unwrap();

    for window in &mut windows {
        window
            .wait_for(|everything| {
                let memory = &everything.memories[&id];
                memory.text == "The port is 4200." && memory.filed.heading == "Ports"
            })
            .await;
    }
}

#[tokio::test]
async fn a_machine_that_loses_a_group_forgets_its_memories_until_it_may_use_it_again() {
    let network = Network::new();
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    let here = || group("Work", [&network.atlas, &network.orion]);
    network.runtime.set_group(Some(network.work), here());
    let mut window = Window::open(&network, &network.orion).await;
    window
        .wait_for(|everything| everything.memories.len() == 1)
        .await;

    let elsewhere = group("Work", [&network.atlas]);
    network.runtime.set_group(Some(network.work), elsewhere);
    window
        .wait_for(|everything| everything.memories.is_empty())
        .await;
    network.runtime.set_group(Some(network.work), here());
    window
        .wait_for(|everything| everything.memories.len() == 1)
        .await;
}

#[tokio::test]
async fn a_control_plane_node_that_is_not_ticked_shows_and_keeps_the_memories_of_a_group() {
    let network = Network::new();
    let elsewhere = group("Work", [&network.orion]);
    network.runtime.set_group(Some(network.work), elsewhere);

    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();

    let mut window = Window::open(&network, &network.atlas).await;
    window
        .wait_for(|everything| everything.memories.len() == 1)
        .await;
    let query = json!({ "query": "port" });
    let found = network.call(&network.atlas, "recall", query).await.unwrap();
    assert!(found.text.contains("4100"), "{}", found.text);
    assert!(!found.text.contains("Not included"), "{}", found.text);
}

#[tokio::test]
async fn a_machine_that_leaves_the_network_keeps_nothing_and_reads_again_when_it_is_back() {
    let network = Network::new();
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    let mut window = Window::open(&network, &network.atlas).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));

    network.runtime.set_in_network(&network.atlas, false);
    let query = json!({ "query": "port" });
    let without = network.call(&network.atlas, "recall", query.clone()).await;
    network.runtime.set_in_network(&network.atlas, true);
    network.start(&network.atlas);
    let back = network.call(&network.atlas, "recall", query).await.unwrap();

    assert!(without.is_err(), "{without:?}");
    assert!(back.text.contains("4100"), "{}", back.text);
}

#[tokio::test]
async fn an_agent_forgets_all_of_the_memories_it_names_or_none() {
    let network = Network::new();
    let mut ids = Vec::new();
    for number in 0..20 {
        let text = format!("{number}{}", "\u{1f980}".repeat(3900));
        let saved = network.call(&network.atlas, "remember", new(&text));
        let text = saved.await.unwrap().text;
        let id = text.strip_prefix("Remembered as ").unwrap();
        ids.push(id.split(',').next().unwrap().to_owned());
    }

    let forget = json!({ "ids": ids, "about": "crabs", "reason": "they left" });
    let refused = network
        .call(&network.atlas, "forget_memories", forget)
        .await;

    let too_much = "This is too much to save at once. Give fewer memories".to_owned();
    assert_eq!(refused, Err(ToolError::Failed(too_much)));
    let mut window = Window::open(&network, &network.atlas).await;
    window
        .wait_for(|everything| everything.memories.len() == 20)
        .await;
    let mut memories = window.everything.memories.values();
    assert!(memories.all(|memory| memory.forgotten.is_none()));
}

#[tokio::test]
async fn a_window_neither_sees_nor_changes_groups_that_its_machine_may_not_use() {
    let network = Network::new();
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    let mut window = Window::open(&network, &network.orion).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
    assert!(window.everything.memories.is_empty());

    let request = Request::Add {
        id: MemoryId::generate(),
        text: "The port is 1.".to_owned(),
        filed: Filed {
            place: Place::Group(network.work),
            subject: "harbour".to_owned(),
            heading: "Testing".to_owned(),
        },
    };
    window.send(FromWindow::Ask { id: 1, request }).await;

    let answer = window.next().await;
    let ToWindow::Answer { id: 1, reply } = answer else {
        panic!("{answer:?}");
    };
    assert!(matches!(reply, Reply::Refused(_)));
}

#[tokio::test]
async fn a_window_cannot_save_over_a_memory_that_it_may_not_see() {
    let network = Network::new();
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    let mut here = Window::open(&network, &network.atlas).await;
    here.wait_for(|everything| !everything.memories.is_empty())
        .await;
    let before = here.everything.memories.clone();
    let hidden = before.values().next().unwrap();
    let connection = network.runtime.open_window(&network.orion);
    let mut window = Window::over(&network, connection, Some(network.atlas.clone())).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
    assert!(window.everything.memories.is_empty());
    let text = "The port is 1.".to_owned();
    let filed = Filed {
        place: Place::EveryGroup,
        ..hidden.filed.clone()
    };
    let imported = Imported {
        id: hidden.id,
        original: MemoryId::generate(),
        text: text.clone(),
        filed: filed.clone(),
        learned: hidden.learned,
        updated: None,
    };
    let add = Request::Add {
        id: hidden.id,
        text,
        filed,
    };
    let import = Request::Import {
        memories: vec![imported],
    };

    for (id, request) in [(1, add), (2, import)] {
        window.send(FromWindow::Ask { id, request }).await;
        let answer = window.next().await;
        let ToWindow::Answer { reply, .. } = answer else {
            panic!("{answer:?}");
        };
        assert!(matches!(reply, Reply::Refused(_)));
    }

    let mut again = Window::open(&network, &network.atlas).await;
    again
        .wait_for(|everything| !everything.memories.is_empty())
        .await;
    assert_eq!(again.everything.memories, before);
}

#[tokio::test]
async fn a_phone_sees_the_groups_of_the_machine_it_is_connected_through() {
    let network = Network::new();
    let phone = network.runtime.add_machine("willow", Role::Viewer);
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();

    for (through, seen) in [(&network.atlas, 1), (&network.orion, 0)] {
        let connection = network.runtime.open_phone(&phone, through);
        let mut window = Window::over(&network, connection, None).await;
        assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
        assert_eq!(window.everything.memories.len(), seen);
    }
}

#[tokio::test]
async fn a_request_that_the_server_cannot_read_is_answered_with_an_error() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.orion).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
    let unknown = r#"{"ask":{"id":7,"request":"reboot"}}"#.to_owned();

    window.send_raw(RawJson::parse(unknown).unwrap()).await;

    let heard = window.next().await;
    let ToWindow::Answer {
        id: 7,
        reply: Reply::Refused(refused),
    } = heard
    else {
        panic!("{heard:?}");
    };
    let start = "The Memories server is a different version";
    assert!(refused.message.starts_with(start));
    let request = Request::Forget { ids: Vec::new() };
    window.send(FromWindow::Ask { id: 8, request }).await;
    assert!(matches!(
        window.next().await,
        ToWindow::Answer { id: 8, .. }
    ));
}

#[tokio::test]
async fn a_change_of_the_person_arrives_before_its_answer() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.orion).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
    let id = MemoryId::generate();
    let request = Request::Add {
        id,
        text: "orion has the large disk.".to_owned(),
        filed: Filed {
            place: Place::EveryGroup,
            subject: "Machines".to_owned(),
            heading: "orion".to_owned(),
        },
    };

    window.send(FromWindow::Ask { id: 7, request }).await;

    let reply = Reply::Done;
    assert_eq!(window.next().await, ToWindow::Answer { id: 7, reply });
    assert!(window.everything.memories.contains_key(&id));
}

#[tokio::test]
async fn a_machine_that_is_cut_off_still_recalls_but_saves_nothing() {
    let network = Network::new();
    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));
    saved.await.unwrap();
    network.runtime.cut_off(&network.atlas);

    let query = json!({ "query": "port" });
    let found = network.call(&network.atlas, "recall", query).await.unwrap();
    let saved = network.call(&network.atlas, "remember", new("The queue is slow."));

    assert!(found.text.contains("4100"));
    assert!(matches!(saved.await, Err(ToolError::Failed(_))));
}

#[tokio::test]
async fn without_a_network_a_window_is_told_so() {
    let network = Network::new();
    network.runtime.set_in_network(&network.atlas, false);

    let mut window = Window::open(&network, &network.atlas).await;

    assert_eq!(window.next().await, ToWindow::Store(Store::NoNetwork));
}

#[tokio::test]
async fn a_window_is_told_that_a_change_may_have_been_saved_and_can_repeat_it() {
    let network = Network::new();
    let mut window = Window::open(&network, &network.atlas).await;
    assert_eq!(window.next().await, ToWindow::Store(Store::InReach));
    let request = Request::Add {
        id: MemoryId::generate(),
        text: "orion has the large disk.".to_owned(),
        filed: Filed {
            place: Place::EveryGroup,
            subject: "Machines".to_owned(),
            heading: "orion".to_owned(),
        },
    };
    network.runtime.leave_next_write_unsure(&network.atlas);

    for id in [1, 2] {
        let request = request.clone();
        window.send(FromWindow::Ask { id, request }).await;
    }

    let first = window.next().await;
    let ToWindow::Answer {
        id: 1,
        reply: Reply::Refused(refused),
    } = first
    else {
        panic!("{first:?}");
    };
    assert!(refused.is_unsure, "{refused:?}");
    let reply = Reply::Done;
    assert_eq!(window.next().await, ToWindow::Answer { id: 2, reply });
    assert_eq!(window.everything.memories.len(), 1);
}

#[tokio::test]
async fn an_agent_is_told_to_look_before_it_repeats_what_may_have_been_saved() {
    let network = Network::new();
    network.runtime.leave_next_write_unsure(&network.atlas);

    let saved = network.call(&network.atlas, "remember", new("The port is 4100."));

    let Err(ToolError::Failed(message)) = saved.await else {
        panic!("it is not known whether it was saved");
    };
    assert!(message.contains("recall"), "{message}");
}

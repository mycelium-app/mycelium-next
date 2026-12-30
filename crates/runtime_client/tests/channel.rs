#![allow(clippy::unwrap_used)]

use std::time::Duration;

use runtime_client::{
    Answer, Connection, Request,
    channel::{Channel, Heard},
};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    client::RequestError,
    command::{Command, CommandError, ErrorReason, Reply},
    id::{AppId, MachineId},
    raw::RawJson,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep},
};

const AGAIN: Duration = Duration::from_secs(5);

/// A window, and the Runtime that answers it.
struct World {
    channel: Channel,
    heard: mpsc::UnboundedReceiver<Heard>,
    requests: mpsc::UnboundedReceiver<Request>,
}

impl World {
    fn new() -> Self {
        let (connection, requests) = Connection::new();
        let (channel, line) = Channel::new(connection, AppId::new("harbour"));
        let (hears, heard) = mpsc::unbounded_channel();
        tokio::spawn(line.keep_open(sleep, move |heard| {
            let _ = hears.send(heard);
        }));
        Self {
            channel,
            heard,
            requests,
        }
    }

    /// One whose server on this machine has opened the channel.
    async fn open() -> Self {
        let mut world = Self::new();
        world.channel.try_machines(vec![None]);
        world.opens(None, 1).await;
        world
    }

    async fn command(&mut self) -> (app::Command, oneshot::Sender<Answer>) {
        match self.requests.recv().await.unwrap() {
            Request::Command {
                command: Command::App(command),
                answer,
            } => (command, answer),
            _ => panic!("not a command of an app"),
        }
    }

    /// The window asks to open the channel there.
    async fn attempt(&mut self, wanted: Option<MachineId>) -> oneshot::Sender<Answer> {
        let (command, answer) = self.command().await;
        let app::Command::OpenChannel { app, machine } = command else {
            panic!("{command:?}");
        };
        assert_eq!((app, machine), (AppId::new("harbour"), wanted));
        answer
    }

    async fn opens(&mut self, machine: Option<MachineId>, channel: u64) {
        let answer = self.attempt(machine).await;
        let channel = ChannelId(channel);
        let opened = Reply::App(app::Reply::ChannelOpened { channel });
        answer.send(Ok(opened)).unwrap();
        assert_eq!(self.hears().await, Heard::Opened);
    }

    async fn refuses(&mut self, machine: Option<MachineId>, message: &str) {
        let answer = self.attempt(machine).await;
        answer.send(Err(refusal(message))).unwrap();
        assert_eq!(self.hears().await, Heard::Lost(Some(message.to_owned())));
    }

    async fn hears(&mut self) -> Heard {
        self.heard.recv().await.unwrap()
    }

    fn says(&self, channel: u64, text: &str) {
        let channel = ChannelId(channel);
        let message = said(text);
        self.channel.receive(&Event::Message { channel, message });
    }

    fn closes(&self, channel: u64, reason: Option<&str>) {
        let channel = ChannelId(channel);
        let reason = reason.map(str::to_owned);
        self.channel
            .receive(&Event::ChannelClosed { channel, reason });
    }
}

fn refusal(message: &str) -> RequestError {
    RequestError::Refused(CommandError {
        reason: ErrorReason::Unavailable,
        message: message.to_owned(),
    })
}

fn said(text: &str) -> RawJson {
    RawJson::of(&text).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_server_that_goes_away_is_opened_again_at_once_and_then_every_five_seconds() {
    let mut world = World::open().await;
    let start = Instant::now();

    world.closes(1, Some("The server stopped"));
    let stopped = Heard::Lost(Some("The server stopped".to_owned()));
    assert_eq!(world.hears().await, stopped);
    world.refuses(None, "It does not run").await;
    assert_eq!(start.elapsed(), Duration::ZERO);

    world.refuses(None, "It does not run").await;
    assert_eq!(start.elapsed().as_secs(), AGAIN.as_secs());

    world.opens(None, 2).await;
    assert_eq!(start.elapsed().as_secs(), 2 * AGAIN.as_secs());
    world.says(2, "Good morning");
    assert_eq!(world.hears().await, Heard::Said(said("Good morning")));
}

#[tokio::test(start_paused = true)]
async fn what_the_person_asks_for_opens_a_lost_channel_without_waiting() {
    let mut world = World::open().await;
    world.closes(1, None);
    assert_eq!(world.hears().await, Heard::Lost(None));
    world.refuses(None, "It does not run").await;

    let start = Instant::now();
    world.channel.try_now();
    world.refuses(None, "It does not run").await;
    world.channel.try_now();
    world.opens(None, 2).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_ran_for_a_while_is_opened_again_at_once_each_time() {
    let mut world = World::open().await;
    for channel in 2..5 {
        world.closes(channel - 1, None);
        assert_eq!(world.hears().await, Heard::Lost(None));
        let start = Instant::now();
        world.opens(None, channel).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        sleep(2 * AGAIN).await;
    }
}

#[tokio::test(start_paused = true)]
async fn each_failure_leads_to_the_next_machine() {
    let mut world = World::new();
    let willow = Some(MachineId::new("willow"));
    world.channel.try_machines(vec![None, willow.clone()]);

    world.refuses(None, "It does not run here").await;
    world.refuses(willow, "It does not run there").await;
    world.opens(None, 1).await;
}

#[tokio::test(start_paused = true)]
async fn what_the_server_says_before_its_channel_is_known_is_heard_after_it_opened() {
    let mut world = World::new();
    world.channel.try_machines(vec![None]);
    let answer = world.attempt(None).await;
    world.says(1, "Good morning");
    world.says(9, "For another channel");
    world.closes(1, None);

    let channel = ChannelId(1);
    let opened = Reply::App(app::Reply::ChannelOpened { channel });
    answer.send(Ok(opened)).unwrap();
    assert_eq!(world.hears().await, Heard::Opened);
    assert_eq!(world.hears().await, Heard::Said(said("Good morning")));
    assert_eq!(world.hears().await, Heard::Lost(None));
}

#[tokio::test(start_paused = true)]
async fn nothing_is_tried_while_runtime_is_away_and_it_opens_at_once_after() {
    let mut world = World::open().await;
    world.channel.try_machines(Vec::new());
    assert_eq!(world.hears().await, Heard::Lost(None));
    sleep(10 * AGAIN).await;
    assert!(world.requests.try_recv().is_err());

    let start = Instant::now();
    world.channel.try_machines(vec![None]);
    world.opens(None, 1).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_message_goes_out_only_on_the_channel_that_was_open_when_it_was_sent() {
    let mut world = World::open().await;
    world.channel.send(&"First");
    let (command, _) = world.command().await;
    let channel = ChannelId(1);
    let message = said("First");
    assert_eq!(command, app::Command::Send { channel, message });

    world.closes(1, None);
    world.channel.send(&"Lost with it");
    assert_eq!(world.hears().await, Heard::Lost(None));
    world.opens(None, 2).await;
    world.channel.send(&"Second");
    let (command, _) = world.command().await;
    let channel = ChannelId(2);
    let message = said("Second");
    assert_eq!(command, app::Command::Send { channel, message });
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_a_server_that_is_gone_does_not_reach_the_next_one() {
    let mut world = World::open().await;
    world.says(1, "Good morning");
    world.closes(1, None);
    world.channel.send(&"Good morning to you");
    assert_eq!(world.hears().await, Heard::Said(said("Good morning")));
    assert_eq!(world.hears().await, Heard::Lost(None));

    let answer = world.attempt(None).await;
    world.channel.send(&"Still for the first one");
    world.says(2, "Welcome");
    let channel = ChannelId(2);
    let opened = Reply::App(app::Reply::ChannelOpened { channel });
    answer.send(Ok(opened)).unwrap();
    assert_eq!(world.hears().await, Heard::Opened);
    world.channel.send(&"Hello");
    assert_eq!(world.hears().await, Heard::Said(said("Welcome")));

    let (command, _) = world.command().await;
    let message = said("Hello");
    assert_eq!(command, app::Command::Send { channel, message });
}

#[tokio::test(start_paused = true)]
async fn a_runtime_of_another_version_is_named_as_the_reason() {
    let mut world = World::new();
    world.channel.try_machines(vec![None]);
    let answer = world.attempt(None).await;
    answer.send(Ok(Reply::Done)).unwrap();

    let reason = "This version of Mycelium Runtime cannot open this app. Update it.";
    assert_eq!(world.hears().await, Heard::Lost(Some(reason.to_owned())));
}

#[tokio::test(start_paused = true)]
async fn a_window_that_goes_closes_its_channel_also_while_it_opens() {
    let World {
        channel,
        requests,
        heard,
    } = World::open().await;
    drop(channel);
    closes_and_ends(requests, heard).await;

    let mut world = World::new();
    world.channel.try_machines(vec![None]);
    let answer = world.attempt(None).await;
    drop(world.channel);
    let channel = ChannelId(1);
    let opened = Reply::App(app::Reply::ChannelOpened { channel });
    answer.send(Ok(opened)).unwrap();
    closes_and_ends(world.requests, world.heard).await;
}

/// The channel is closed, nothing else is asked, and nothing more is heard.
async fn closes_and_ends(
    mut requests: mpsc::UnboundedReceiver<Request>,
    mut heard: mpsc::UnboundedReceiver<Heard>,
) {
    let Some(Request::Command { command, .. }) = requests.recv().await else {
        panic!("not a command");
    };
    let channel = ChannelId(1);
    let close = Command::App(app::Command::CloseChannel { channel });
    assert_eq!(command, close);
    assert!(requests.recv().await.is_none());
    while heard.recv().await.is_some() {}
}

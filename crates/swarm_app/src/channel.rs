//! The way to the server of an app, opened again whenever it closes.

use std::{
    marker::PhantomData,
    mem,
    time::{Duration, Instant},
};

use gpui_kit::{Context, Entity, EventEmitter};
use runtime_client::Answer;
use runtime_protocol::{
    app::{self, ChannelId},
    command::{Command, Reply},
    id::{AppId, MachineId},
    raw::RawJson,
};
use serde::{Serialize, de::DeserializeOwned};
use ui_chat::chats::{Chats, Link};

const AGAIN: Duration = Duration::from_secs(5);

/// Whose server it reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum To {
    /// This machine's, or else that of any machine within reach.
    Any,
    Machine(MachineId),
}

/// What comes over the channel.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard<M> {
    /// Nothing that was sent before has reached this server.
    Opened,
    Said(M),
    /// It could not be opened, and is tried again.
    Unreachable(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Closed,
    /// The answer to the attempt of this number is due.
    Opening(u64),
    Open(ChannelId),
    /// It is tried again in a while.
    Resting(u64),
}

/// `M` is what the server says.
pub struct Channel<M> {
    chats: Entity<Chats>,
    app: AppId,
    to: To,
    state: State,
    attempts: u64,
    /// How often in a row it could not be opened.
    failures: usize,
    /// What came while the ID of the new channel was not known.
    early: Vec<app::Event>,
    says: PhantomData<fn() -> M>,
    last_closed: Option<Instant>,
}

impl<M: 'static> EventEmitter<Heard<M>> for Channel<M> {}

impl<M: DeserializeOwned + 'static> Channel<M> {
    pub fn new(chats: Entity<Chats>, app: AppId, to: To, cx: &mut Context<Self>) -> Self {
        cx.observe(&chats, |this, _, cx| this.follow_link(cx))
            .detach();
        cx.subscribe(&chats, |this, _, event: &app::Event, cx| {
            this.hear(event, cx);
        })
        .detach();
        cx.on_release(|this, cx| {
            if let State::Open(channel) = this.state {
                let close = Command::App(app::Command::CloseChannel { channel });
                drop(this.chats.read(cx).connection().request(close));
            }
        })
        .detach();
        let mut channel = Self {
            chats,
            app,
            to,
            state: State::Closed,
            attempts: 0,
            failures: 0,
            early: Vec::new(),
            says: PhantomData,
            last_closed: None,
        };
        channel.follow_link(cx);
        channel
    }

    /// Whether it was sent. It is not while the channel is closed.
    pub fn send(&self, message: &impl Serialize, cx: &Context<Self>) -> bool {
        let State::Open(channel) = self.state else {
            return false;
        };

        let message = RawJson::of(message).expect("a message is plain JSON");
        let send = Command::App(app::Command::Send { channel, message });
        drop(self.chats.read(cx).connection().request(send));
        true
    }

    fn follow_link(&mut self, cx: &mut Context<Self>) {
        let is_connected = *self.chats.read(cx).link() == Link::Connected;
        if !is_connected {
            self.state = State::Closed;
        } else if self.state == State::Closed {
            self.open(cx);
        }
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        self.attempts += 1;
        let attempt = self.attempts;
        self.state = State::Opening(attempt);
        self.early.clear();
        let open = Command::App(app::Command::OpenChannel {
            app: self.app.clone(),
            machine: self.machine(cx),
        });
        let answer = self.chats.read(cx).connection().request(open);
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| this.opened(attempt, answer, cx));
        })
        .detach();
    }

    /// `None` is this one.
    fn machine(&self, cx: &Context<Self>) -> Option<MachineId> {
        let machines = self.chats.read(cx).machines();
        match &self.to {
            To::Machine(wanted) => {
                let mut machines = machines.iter();
                let is_this =
                    machines.any(|machine| machine.is_this_machine && machine.machine == *wanted);
                (!is_this).then(|| wanted.clone())
            }
            To::Any => {
                let others = machines
                    .iter()
                    .filter(|machine| machine.is_online && !machine.is_this_machine);
                let mut candidates = vec![None];
                candidates.extend(others.map(|machine| Some(machine.machine.clone())));
                candidates.swap_remove(self.failures % candidates.len())
            }
        }
    }

    fn opened(&mut self, attempt: u64, answer: Answer, cx: &mut Context<Self>) {
        if self.state != State::Opening(attempt) {
            return;
        }

        match answer {
            Ok(Reply::App(app::Reply::ChannelOpened { channel })) => {
                self.state = State::Open(channel);
                self.failures = 0;
                cx.emit(Heard::Opened);
                for event in mem::take(&mut self.early) {
                    self.hear(&event, cx);
                }
            }
            Ok(_) => {
                let reason = "This version of Mycelium Runtime cannot open this app. Update it.";
                self.failed(reason.to_owned(), cx);
            }
            Err(error) => self.failed(error.to_string(), cx),
        }
    }

    fn failed(&mut self, reason: String, cx: &mut Context<Self>) {
        self.failures += 1;
        cx.emit(Heard::Unreachable(reason));
        self.rest(cx);
    }

    fn rest(&mut self, cx: &mut Context<Self>) {
        let attempt = self.attempts;
        self.state = State::Resting(attempt);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(AGAIN).await;
            let _ = this.update(cx, |this, cx| {
                if this.state == State::Resting(attempt) {
                    this.open(cx);
                }
            });
        })
        .detach();
    }

    fn hear(&mut self, event: &app::Event, cx: &mut Context<Self>) {
        let open = match self.state {
            State::Open(open) => open,
            State::Opening(_) => {
                self.early.push(event.clone());
                return;
            }
            State::Closed | State::Resting(_) => return,
        };

        match event {
            app::Event::Message { channel, message } if *channel == open => {
                if let Ok(message) = message.read::<M>() {
                    cx.emit(Heard::Said(message));
                }
            }
            app::Event::ChannelClosed { channel, .. } if *channel == open => self.closed(cx),
            _ => {}
        }
    }

    /// Opens it again at once, but not if it had only just closed before. An older
    /// server closes it when it does not understand what it was sent.
    fn closed(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        let before = self.last_closed.replace(now);
        if before.is_some_and(|before| now.duration_since(before) < AGAIN) {
            self.rest(cx);
        } else {
            self.open(cx);
        }
    }
}

//! The way to the server of an app, for one part of the window.

use std::marker::PhantomData;

use gpui_kit::{Context, Entity, EventEmitter};
use runtime_client::channel;
use runtime_protocol::{
    app,
    id::{AppId, MachineId},
};
use serde::{Serialize, de::DeserializeOwned};
use ui_chat::chats::{Chats, Link};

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

/// `M` is what the server says.
pub struct Channel<M> {
    chats: Entity<Chats>,
    to: To,
    channel: channel::Channel,
    is_open: bool,
    says: PhantomData<fn() -> M>,
}

impl<M: 'static> EventEmitter<Heard<M>> for Channel<M> {}

impl<M: DeserializeOwned + 'static> Channel<M> {
    pub fn new(chats: Entity<Chats>, app: AppId, to: To, cx: &mut Context<Self>) -> Self {
        cx.observe(&chats, |this, _, cx| this.choose_machines(cx))
            .detach();
        cx.subscribe(&chats, |this, _, event: &app::Event, _| {
            this.channel.receive(event);
        })
        .detach();
        let connection = chats.read(cx).connection().clone();
        let (channel, line) = channel::Channel::new(connection, app);
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            let hear = |heard| {
                let _ = this.update(cx, |this, cx| this.hear(heard, cx));
            };
            line.keep_open(|time| executor.timer(time), hear).await;
        })
        .detach();
        let mut channel = Self {
            chats,
            to,
            channel,
            is_open: false,
            says: PhantomData,
        };
        channel.choose_machines(cx);
        channel
    }

    /// Goes nowhere while the channel is closed, but has it opened at once.
    pub fn send(&self, message: &impl Serialize) {
        if self.is_open {
            self.channel.send(message);
        } else {
            self.channel.try_now();
        }
    }

    fn choose_machines(&mut self, cx: &mut Context<Self>) {
        let chats = self.chats.read(cx);
        let machines = chats.machines().iter();
        let machines = match &self.to {
            _ if *chats.link() != Link::Connected => Vec::new(),
            To::Machine(wanted) => {
                let mut this_machine = machines.filter(|machine| machine.is_this_machine);
                let is_this = this_machine.any(|machine| machine.machine == *wanted);
                vec![(!is_this).then(|| wanted.clone())]
            }
            To::Any => {
                let others = machines.filter(|other| other.is_online && !other.is_this_machine);
                let others = others.map(|other| Some(other.machine.clone()));
                [None].into_iter().chain(others).collect()
            }
        };
        self.channel.try_machines(machines);
    }

    fn hear(&mut self, heard: channel::Heard, cx: &mut Context<Self>) {
        self.is_open = !matches!(heard, channel::Heard::Lost(_));
        match heard {
            channel::Heard::Opened => cx.emit(Heard::Opened),
            channel::Heard::Said(message) => {
                if let Ok(message) = message.read() {
                    cx.emit(Heard::Said(message));
                }
            }
            channel::Heard::Lost(Some(reason)) => cx.emit(Heard::Unreachable(reason)),
            channel::Heard::Lost(None) => {}
        }
    }
}

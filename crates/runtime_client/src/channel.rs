//! A window's channel to the server of an app, opened again whenever it is lost.

use std::{future::Future, pin::Pin, time::Duration};

use runtime_protocol::{
    app::{self, ChannelId, Event},
    client::RequestError,
    command::{Command, Reply},
    id::{AppId, MachineId},
    raw::RawJson,
};
use serde::Serialize;
use tokio::sync::mpsc;

use crate::Connection;

const AGAIN: Duration = Duration::from_secs(5);

/// What comes over the channel.
#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    /// Nothing that was sent before has reached this server.
    Opened,
    Said(RawJson),
    /// The server is out of reach and is tried again. With the reason, for a person
    /// to read, if there is one.
    Lost(Option<String>),
}

enum Order {
    TryMachines(Vec<Option<MachineId>>),
    TryNow,
    Send(RawJson),
    Receive(Event),
}

/// The window's end. The channel closes once this is dropped.
pub struct Channel {
    orders: mpsc::UnboundedSender<Order>,
    machines: Vec<Option<MachineId>>,
}

/// Keeps the channel open, for as long as [`Line::keep_open`] runs.
pub struct Line {
    connection: Connection,
    app: AppId,
    orders: mpsc::UnboundedReceiver<Order>,
    machines: Vec<Option<MachineId>>,
}

impl Channel {
    /// Opens nothing before it knows the machines to try.
    pub fn new(connection: Connection, app: AppId) -> (Self, Line) {
        let (orders, received) = mpsc::unbounded_channel();
        let channel = Self {
            orders,
            machines: Vec::new(),
        };
        let line = Line {
            connection,
            app,
            orders: received,
            machines: Vec::new(),
        };
        (channel, line)
    }

    /// The machines whose server will do, tried in turn. `None` is this one. There
    /// must be none while Runtime is not connected. An open channel stays open if
    /// others are named.
    pub fn try_machines(&mut self, machines: Vec<Option<MachineId>>) {
        if self.machines != machines {
            self.machines.clone_from(&machines);
            let _ = self.orders.send(Order::TryMachines(machines));
        }
    }

    /// Opens a lost channel again without waiting, because the person asked for
    /// something.
    pub fn try_now(&self) {
        let _ = self.orders.send(Order::TryNow);
    }

    /// Goes nowhere while the channel is not open.
    pub fn send(&self, message: &impl Serialize) {
        let message = RawJson::of(message).expect("a message is plain JSON");
        let _ = self.orders.send(Order::Send(message));
    }

    /// Takes every event that Runtime sends the window, also those of other
    /// channels.
    pub fn receive(&self, event: &Event) {
        let _ = self.orders.send(Order::Receive(event.clone()));
    }
}

impl Line {
    /// Runs until the [`Channel`] is dropped. `pause` ends after the time it is
    /// given. Attempts to open a lost channel again start at least 5 seconds apart,
    /// except with [`Channel::try_now`].
    pub async fn keep_open<P: Future<Output = ()>>(
        mut self,
        pause: impl Fn(Duration) -> P,
        mut hear: impl FnMut(Heard),
    ) {
        let mut failures = 0;
        let mut since_last: Option<Pin<Box<P>>> = None;
        while self.has_machines().await {
            let machine = self.machines[failures % self.machines.len()].clone();
            let reason = match self.open(machine).await {
                Ok(channel) => {
                    failures = 0;
                    let orders_before = self.orders.len();
                    hear(Heard::Opened);
                    self.serve(channel, orders_before, &mut hear).await
                }
                Err(reason) => {
                    failures += 1;
                    reason
                }
            };
            hear(Heard::Lost(reason));
            if let Some(since_last) = &mut since_last {
                self.rest(since_last).await;
            }

            since_last = Some(Box::pin(pause(AGAIN)));
        }
    }

    /// Waits until there are some. There never are again once the window is gone.
    async fn has_machines(&mut self) -> bool {
        while self.machines.is_empty() {
            match self.orders.recv().await {
                Some(Order::TryMachines(machines)) => self.machines = machines,
                Some(Order::TryNow | Order::Send(_) | Order::Receive(_)) => {}
                None => return false,
            }
        }

        true
    }

    async fn open(&self, machine: Option<MachineId>) -> Result<ChannelId, Option<String>> {
        let app = self.app.clone();
        let open = Command::App(app::Command::OpenChannel { app, machine });
        match self.connection.request(open).await {
            Ok(Reply::App(app::Reply::ChannelOpened { channel })) => Ok(channel),
            Ok(_) => {
                let reason = "This version of Mycelium Runtime cannot open this app. Update it.";
                Err(Some(reason.to_owned()))
            }
            Err(RequestError::Refused(error)) => Err(Some(error.message)),
            Err(RequestError::Disconnected) => Err(None),
        }
    }

    /// Returns why the channel closed. The first `orders_before` orders were given
    /// before the window heard that it is open.
    async fn serve(
        &mut self,
        open: ChannelId,
        mut orders_before: usize,
        hear: &mut impl FnMut(Heard),
    ) -> Option<String> {
        loop {
            let order = self.orders.recv().await;
            let is_from_before = orders_before > 0;
            orders_before = orders_before.saturating_sub(1);
            match order {
                Some(Order::TryMachines(machines)) => {
                    self.machines = machines;
                    if self.machines.is_empty() {
                        return None;
                    }
                }
                Some(Order::Send(_)) if is_from_before => {}
                Some(Order::Send(message)) => {
                    let channel = open;
                    self.tell(app::Command::Send { channel, message });
                }
                Some(Order::Receive(Event::Message { channel, message })) if channel == open => {
                    hear(Heard::Said(message));
                }
                Some(Order::Receive(Event::ChannelClosed { channel, reason }))
                    if channel == open =>
                {
                    return reason;
                }
                Some(Order::TryNow | Order::Receive(_)) => {}
                None => {
                    self.tell(app::Command::CloseChannel { channel: open });
                    self.machines.clear();
                    return None;
                }
            }
        }
    }

    /// Whether it arrives shows in what comes back.
    fn tell(&self, command: app::Command) {
        drop(self.connection.request(Command::App(command)));
    }

    /// Waits for the pause to end, for the person, or for the machines to go.
    async fn rest(&mut self, pause: &mut (impl Future<Output = ()> + Unpin)) {
        loop {
            tokio::select! {
                biased;
                order = self.orders.recv() => match order {
                    Some(Order::TryMachines(machines)) => self.machines = machines,
                    Some(Order::TryNow) => return,
                    Some(Order::Send(_) | Order::Receive(_)) => {}
                    None => self.machines.clear(),
                },
                () = &mut *pause => return,
            }

            if self.machines.is_empty() {
                return;
            }
        }
    }
}

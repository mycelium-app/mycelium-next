//! The channels of one connection.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use runtime_protocol::{
    app::{self, ChannelId, Event},
    command::{CommandError, ErrorReason, FromServer, Reply},
    id::{AppId, MachineId, McpServerId},
    raw::RawJson,
};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use crate::{
    network::{ChannelArriving, ChannelEnd, FromOther, Network, ToOther},
    refusal::refusal,
};

const TOO_SLOW: &str = "The other end is too slow: more than 4 MiB of messages waited for it";

type Open = Mutex<HashMap<ChannelId, OpenChannel>>;

/// Every channel closes once all copies of this are gone.
#[derive(Clone)]
pub struct Channels {
    open: Arc<Open>,
    to_client: mpsc::Sender<FromServer>,
    network: Network,
    /// Set if the client is this app's server.
    app: Option<AppId>,
}

struct OpenChannel {
    to_other: ToOther,
    delivery: AbortOnDropHandle<()>,
}

impl OpenChannel {
    /// Returns once nothing of the channel is sent to the client any more.
    async fn close(self, reason: Option<String>) {
        self.to_other.close(reason);
        self.delivery.abort();
        let _ = self.delivery.await;
    }
}

impl Channels {
    pub fn new(to_client: mpsc::Sender<FromServer>, network: Network, app: Option<AppId>) -> Self {
        Self {
            open: Arc::default(),
            to_client,
            network,
            app,
        }
    }

    /// Opens a channel for request `id`, and answers it.
    pub async fn open(self, id: u64, app: AppId, machine: Option<MachineId>) {
        let opened = self.network.open_channel(self.app.as_ref(), &app, machine);
        let opened = opened.await;
        self.answer_opened(id, opened).await;
    }

    /// Opens a channel on which the client uses an MCP server as a person, and answers
    /// request `id`.
    pub async fn open_person(self, id: u64, server: McpServerId) {
        let opened = self.network.open_person_channel(server).await;
        self.answer_opened(id, opened).await;
    }

    async fn answer_opened(&self, id: u64, opened: Result<ChannelEnd, CommandError>) {
        match opened {
            Ok(end) => self.begin(end, |channel| FromServer::Answer {
                id,
                result: Ok(Reply::App(app::Reply::ChannelOpened { channel })),
            }),
            Err(error) => {
                let result = Err(error);
                let _ = self.to_client.send(FromServer::Answer { id, result }).await;
            }
        }
    }

    /// Tells the client, which is a server, of each channel that is opened to it.
    pub async fn accept(self, mut arriving: mpsc::Receiver<ChannelArriving>) {
        while let Some(ChannelArriving { by, end }) = arriving.recv().await {
            self.begin(end, |channel| {
                FromServer::App(Event::ChannelOpened { channel, by })
            });
        }
    }

    /// The client hears `first` before any message of the channel.
    fn begin(&self, end: ChannelEnd, first: impl FnOnce(ChannelId) -> FromServer) {
        let channel = self.network.next_channel();
        let ChannelEnd {
            to_other,
            from_other,
        } = end;
        let mut open = lock(&self.open);
        let delivery = AbortOnDropHandle::new(tokio::spawn(deliver(
            first(channel),
            channel,
            from_other,
            Arc::downgrade(&self.open),
            self.to_client.clone(),
        )));
        open.insert(channel, OpenChannel { to_other, delivery });
    }

    pub async fn send(&self, channel: ChannelId, message: RawJson) -> Result<Reply, CommandError> {
        let too_slow = {
            let mut open = lock(&self.open);
            let end = open.get(&channel).ok_or_else(not_open)?;
            ToOther::check(&message)?;
            if end.to_other.send(message) {
                return Ok(Reply::Done);
            }

            open.remove(&channel)
        };
        let reason = Some(TOO_SLOW.to_owned());
        if let Some(end) = too_slow {
            end.close(reason.clone()).await;
        }

        let closed = Event::ChannelClosed { channel, reason };
        let _ = self.to_client.send(FromServer::App(closed)).await;
        Err(refusal(ErrorReason::Unavailable, TOO_SLOW))
    }

    pub async fn close(&self, channel: ChannelId) -> Result<Reply, CommandError> {
        let end = lock(&self.open).remove(&channel);
        end.ok_or_else(not_open)?.close(None).await;
        Ok(Reply::Done)
    }
}

async fn deliver(
    first: FromServer,
    channel: ChannelId,
    mut from_other: FromOther,
    open: Weak<Open>,
    to_client: mpsc::Sender<FromServer>,
) {
    if to_client.send(first).await.is_err() {
        return;
    }

    let reason = loop {
        match from_other.next().await {
            Ok((message, _room)) => {
                let message = FromServer::App(Event::Message { channel, message });
                if to_client.send(message).await.is_err() {
                    return;
                }
            }
            Err(reason) => break reason,
        }
    };
    let ended = open.upgrade().and_then(|open| lock(&open).remove(&channel));
    if let Some(OpenChannel { delivery, .. }) = ended {
        drop(delivery.detach());
        let closed = Event::ChannelClosed { channel, reason };
        let _ = to_client.send(FromServer::App(closed)).await;
    }
}

fn lock(open: &Open) -> MutexGuard<'_, HashMap<ChannelId, OpenChannel>> {
    open.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_open() -> CommandError {
    refusal(ErrorReason::InvalidRequest, "This channel is not open")
}

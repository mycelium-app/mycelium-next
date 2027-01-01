//! The channels of one connection.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{self, ChannelId, Event, OpenedBy},
    command::{CommandError, ErrorReason, FromServer, Reply},
    id::{AppId, MachineId, McpServerId},
    mycelium::{Part, Reading},
    raw::RawJson,
};
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use crate::{
    network::{ChannelArriving, ChannelEnd, FromOther, Network, ToOther},
    refusal::refusal,
};

const TOO_SLOW: &str = "The other end is too slow: more than 4 MiB of messages waited for it";

/// In base64 and with what an app adds, it still fits in one message of a channel.
const LARGEST_PART: usize = 512 * 1024;

type Open = Mutex<HashMap<ChannelId, OpenChannel>>;

/// Every channel closes once all copies of this are gone.
#[derive(Clone)]
pub struct Channels {
    open: Arc<Open>,
    to_client: mpsc::Sender<FromServer>,
    network: Network,
    /// Set if the client is this app's server.
    app: Option<AppId>,
    /// Set if the client is the app of this phone.
    phone: Option<MachineId>,
}

struct OpenChannel {
    to_other: ToOther,
    delivery: AbortOnDropHandle<()>,
    /// Whether a window on this machine opened it to the client, which is a server.
    is_for_window_here: bool,
    /// What was read from Mycelium for it, until the client has the last part.
    reading: Option<(Reading, Vec<u8>)>,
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
    pub fn new(
        to_client: mpsc::Sender<FromServer>,
        network: Network,
        app: Option<AppId>,
        phone: Option<MachineId>,
    ) -> Self {
        Self {
            open: Arc::default(),
            to_client,
            network,
            app,
            phone,
        }
    }

    /// Opens a channel for request `id`, and answers it.
    pub async fn open(self, id: u64, app: AppId, machine: Option<MachineId>) {
        let (server, phone) = (self.app.as_ref(), self.phone.as_ref());
        let opened = self.network.open_channel(server, phone, &app, machine);
        let opened = opened.await;
        self.answer_opened(id, opened).await;
    }

    /// Opens a channel on which the client uses an MCP server as a person, and answers
    /// request `id`.
    pub async fn open_person(self, id: u64, server: McpServerId) {
        let opened = self
            .network
            .open_person_channel(self.phone.as_ref(), server)
            .await;
        self.answer_opened(id, opened).await;
    }

    async fn answer_opened(&self, id: u64, opened: Result<ChannelEnd, CommandError>) {
        match opened {
            Ok(end) => self.begin(end, false, |channel| FromServer::Answer {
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
            let is_for_window_here = is_window_here(&by, self.network.machine().as_ref());
            self.begin(end, is_for_window_here, |channel| {
                FromServer::App(Event::ChannelOpened { channel, by })
            });
        }
    }

    /// The client hears `first` before any message of the channel.
    fn begin(
        &self,
        end: ChannelEnd,
        is_for_window_here: bool,
        first: impl FnOnce(ChannelId) -> FromServer,
    ) {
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
        let opened = OpenChannel {
            to_other,
            delivery,
            is_for_window_here,
            reading: None,
        };
        open.insert(channel, opened);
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

    /// Refuses if no person at this machine is at the other end.
    pub fn check_window_here(&self, channel: ChannelId) -> Result<(), CommandError> {
        let open = lock(&self.open);
        let end = open.get(&channel).ok_or_else(not_open)?;
        if end.is_for_window_here {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::NotAllowed,
            "Only a window on the machine that is signed in to Mycelium can import. Open the app there",
        ))
    }

    /// Keeps it in place of what the channel read before.
    pub fn keep_reading(
        &self,
        channel: ChannelId,
        reading: Reading,
        bytes: Vec<u8>,
    ) -> Result<(), CommandError> {
        let mut open = lock(&self.open);
        let end = open.get_mut(&channel).ok_or_else(not_open)?;
        end.reading = Some((reading, bytes));
        Ok(())
    }

    /// Forgets the reading with its last part.
    pub fn part_of_reading(
        &self,
        channel: ChannelId,
        reading: &Reading,
        from: u64,
    ) -> Result<Part, CommandError> {
        let mut open = lock(&self.open);
        let end = open.get_mut(&channel).ok_or_else(not_open)?;
        let kept = end.reading.as_ref().filter(|(it, _)| it == reading);
        let rest = kept.and_then(|(_, bytes)| bytes.get(usize::try_from(from).ok()?..));
        let (Some((_, bytes)), Some(rest)) = (kept, rest) else {
            return Err(refusal(
                ErrorReason::Conflict,
                "Runtime does not have this part. Read it from the start",
            ));
        };
        let part = &rest[..rest.len().min(LARGEST_PART)];
        let is_last = part.len() == rest.len();
        let part = Part {
            data: STANDARD.encode(part),
            total: bytes.len() as u64,
        };
        if is_last {
            end.reading = None;
        }

        Ok(part)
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

/// `here` is this machine, unless it is in no network.
fn is_window_here(by: &OpenedBy, here: Option<&MachineId>) -> bool {
    match by {
        OpenedBy::Window(None) => true,
        OpenedBy::Window(Some(machine)) => Some(machine) == here,
        OpenedBy::Server(_) | OpenedBy::Phone { .. } | OpenedBy::Mcp => false,
    }
}

fn lock(open: &Open) -> MutexGuard<'_, HashMap<ChannelId, OpenChannel>> {
    open.lock().unwrap_or_else(PoisonError::into_inner)
}

fn not_open() -> CommandError {
    refusal(ErrorReason::InvalidRequest, "This channel is not open")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_window_on_this_machine_counts_as_one_here() {
        let [atlas, orion] = ["atlas", "orion"].map(MachineId::new);
        let is_here = |by| is_window_here(&by, Some(&atlas));

        assert!(is_here(OpenedBy::Window(None)));
        assert!(is_here(OpenedBy::Window(Some(atlas.clone()))));
        assert!(!is_here(OpenedBy::Window(Some(orion))));
        assert!(!is_here(OpenedBy::Server(atlas.clone())));
        assert!(!is_here(OpenedBy::Phone {
            phone: MachineId::new("willow"),
            through: atlas.clone(),
        }));
        assert!(!is_here(OpenedBy::Mcp));
        assert!(!is_window_here(
            &OpenedBy::Window(Some(atlas.clone())),
            None
        ));
    }
}

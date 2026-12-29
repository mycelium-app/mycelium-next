use std::{collections::VecDeque, io, sync::Arc, time::Duration};

use tokio::{
    net::{
        UnixListener, UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{Mutex, Notify, mpsc, watch},
    task::spawn_blocking,
    time::sleep,
};

use crate::{
    frame::{self, FrameReader, invalid},
    journal::{Journal, Record, StoredBody},
    moment::Deadline,
    protocol::{ToClient, ToKeeper, VERSION},
};

const BATCH_BYTES: usize = 1024 * 1024;
const PAUSE_AFTER_REFUSED_CONNECTION: Duration = Duration::from_millis(100);

pub(crate) enum Order {
    Deadline(Option<Deadline>),
    Stop {
        grace: Duration,
    },
    LineTooLong,
    /// A line could not be given to the process, because it closed its input.
    InputClosed,
}

/// What every connection works on.
pub(crate) struct Shared {
    pub journal: Journal,
    pub orders: mpsc::UnboundedSender<Order>,
    pub input: mpsc::UnboundedSender<StoredBody>,
    pub errors: watch::Receiver<VecDeque<u8>>,
    /// An end that could not be recorded.
    pub unrecorded_end: watch::Sender<Option<Record>>,
    pub saved: watch::Sender<u64>,
    pub attached: watch::Sender<bool>,
    pub newest: watch::Sender<u64>,
    pub seat: Mutex<()>,
}

pub(crate) async fn accept(listener: UnixListener, shared: Arc<Shared>) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let shared = shared.clone();
                tokio::spawn(async move { serve(stream, &shared).await });
            }
            Err(_) => sleep(PAUSE_AFTER_REFUSED_CONNECTION).await,
        }
    }
}

/// Serves one client. A newer client takes over: the older one is dropped, and
/// what it was recording is finished, before the newer one learns the position.
async fn serve(stream: UnixStream, shared: &Shared) -> io::Result<()> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = FrameReader::new(reader);
    frame::write(&mut writer, &ToClient::Keeper { version: VERSION }, &[]).await?;
    let Some((ToKeeper::Attach { after }, _)) = reader.next().await? else {
        return Err(invalid("a client starts by attaching"));
    };

    let mut turn = 0;
    shared.newest.send_modify(|newest| {
        *newest += 1;
        turn = *newest;
    });
    let mut newest = shared.newest.subscribe();
    let _seat = shared.seat.lock().await;
    let _attached = Attached::new(&shared.attached);
    tokio::select! {
        biased;
        _ = newest.wait_for(|newest| *newest != turn) => Ok(()),
        result = talk(reader, writer, after, shared) => result,
    }
}

struct Attached<'a>(&'a watch::Sender<bool>);

impl<'a> Attached<'a> {
    fn new(attached: &'a watch::Sender<bool>) -> Self {
        attached.send_replace(true);

        Self(attached)
    }
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

async fn talk(
    reader: FrameReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
    after: u64,
    shared: &Shared,
) -> io::Result<()> {
    let position = shared.journal.position().await;
    let unrecorded = shared
        .unrecorded_end
        .borrow()
        .as_ref()
        .map(|end| end.number);
    let last = unrecorded.unwrap_or(position.last);
    let answer = if after < position.oldest_after {
        ToClient::Trimmed {
            oldest_after: position.oldest_after,
        }
    } else if after > last {
        ToClient::Ahead { last }
    } else {
        ToClient::Attached {
            last,
            last_input: position.last_input,
        }
    };
    frame::write(&mut writer, &answer, &[]).await?;
    if !matches!(answer, ToClient::Attached { .. }) {
        return Ok(());
    }

    let errors_wanted = Notify::new();
    let receiving = receive(reader, shared, &errors_wanted);
    tokio::pin!(receiving);
    tokio::select! {
        received = &mut receiving => received,
        sent = send(writer, after, shared, &errors_wanted) => match sent {
            Err(SendFailure::Client) => receiving.await,
            Err(SendFailure::Journal(error)) => Err(error),
            Ok(never) => match never {},
        },
    }
}

/// Handles everything the client sent, including what it sent just before it
/// left.
async fn receive(
    mut reader: FrameReader<OwnedReadHalf>,
    shared: &Shared,
    errors_wanted: &Notify,
) -> io::Result<()> {
    while let Some((message, body)) = reader.next().await? {
        match message {
            ToKeeper::Attach { .. } => return Err(invalid("the client is already attached")),
            ToKeeper::Send { number } => {
                let input = shared.input.clone();
                let _ = shared
                    .journal
                    .append_input(number, body, move |line| {
                        let _ = input.send(line);
                    })
                    .await;
            }
            ToKeeper::Saved { through } => {
                shared.journal.trim(through).await?;
                shared
                    .saved
                    .send_modify(|saved| *saved = through.max(*saved));
            }
            ToKeeper::Deadline(deadline) => {
                let _ = shared.orders.send(Order::Deadline(deadline));
            }
            ToKeeper::Stop { grace_milliseconds } => {
                let grace = Duration::from_millis(grace_milliseconds);
                let _ = shared.orders.send(Order::Stop { grace });
            }
            ToKeeper::Stderr => errors_wanted.notify_one(),
        }
    }

    Ok(())
}

enum Never {}

enum SendFailure {
    Client,
    Journal(io::Error),
}

async fn send(
    mut writer: OwnedWriteHalf,
    after: u64,
    shared: &Shared,
    errors_wanted: &Notify,
) -> Result<Never, SendFailure> {
    let mut follower = shared.journal.follow(after);
    let mut last = shared.journal.last();
    let mut unrecorded_end = shared.unrecorded_end.subscribe();
    let mut sent_through = after;
    loop {
        let end = unrecorded_end.borrow_and_update().clone();
        let through = *last.borrow_and_update();
        while follower.next() <= through {
            let read;
            (follower, read) = spawn_blocking(move || {
                let records = follower.read(through, BATCH_BYTES);

                (follower, records)
            })
            .await
            .map_err(|error| SendFailure::Journal(error.into()))?;
            for record in read.map_err(SendFailure::Journal)? {
                sent_through = record.number;
                send_record(&mut writer, record).await?;
            }
        }

        if let Some(end) = end
            && end.number > sent_through
        {
            sent_through = end.number;
            follower = shared.journal.follow(end.number);
            send_record(&mut writer, end).await?;
        }

        tokio::select! {
            _ = last.changed() => {}
            _ = unrecorded_end.changed() => {}
            () = errors_wanted.notified() => {
                let errors: Vec<u8> = shared.errors.borrow().iter().copied().collect();
                let sent = frame::write(&mut writer, &ToClient::Stderr, &errors).await;
                sent.map_err(|_| SendFailure::Client)?;
            }
        }
    }
}

async fn send_record(writer: &mut OwnedWriteHalf, record: Record) -> Result<(), SendFailure> {
    let head = ToClient::Entry {
        number: record.number,
        kind: record.kind,
    };
    let sent = frame::write(writer, &head, &record.body).await;

    sent.map_err(|_| SendFailure::Client)
}

use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
    time::Duration,
};

use bytes::Bytes;
use runtime_protocol::id::MachineId;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex},
    sync::{mpsc, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    mesh::{LOST_AFTER, Mesh},
    stream::{RecvHalf, RecvStream, SendHalf, SendStream, Stream},
    transport::{Connection, Link, Purpose, Transport},
};

const PIPE_BYTES: usize = 64 * 1024;
const CHUNK_BYTES: usize = 8 * 1024;
const CHUNKS_ON_THE_WAY: usize = 1024;

/// A network inside one process, for tests, whose links can fail.
///
/// It behaves as the real one does: a cut link is silent, and both machines
/// report the loss only after the same time as on the real network. It uses
/// tokio's clock, so a test that pauses time does not wait. Priorities have no
/// effect, because nothing here is ever too full. It has no relays.
#[derive(Clone, Default)]
pub struct MemoryNetwork {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    machines: HashMap<MachineId, mpsc::Sender<Connection>>,
    wires: HashMap<[MachineId; 2], Wire>,
    splits: Vec<Vec<MachineId>>,
}

/// What joins two machines, whether or not they are connected.
struct Wire {
    condition: watch::Sender<Condition>,
    connections: Vec<[CancellationToken; 2]>,
}

#[derive(Clone, Copy, Default, PartialEq)]
struct Condition {
    cut: bool,
    split: bool,
    delay: Duration,
}

impl Condition {
    fn is_silent(&self) -> bool {
        self.cut || self.split
    }
}

impl MemoryNetwork {
    pub fn new() -> Self {
        Self::default()
    }

    /// Puts a machine on the network. The same key again takes the place of
    /// the earlier one, as after a restart.
    pub fn start(&self, machine: MachineId) -> Mesh {
        let (sender, arrivals) = mpsc::channel(16);
        let transport = MemoryTransport {
            machine: machine.clone(),
            network: self.clone(),
        };

        self.lock().machines.insert(machine.clone(), sender);

        Mesh::on(machine, Transport::Memory(transport), arrivals)
    }

    /// Everything takes this long from one to the other, in each direction.
    pub fn delay(&self, one: &MachineId, other: &MachineId, delay: Duration) {
        self.change(one, other, |condition| condition.delay = delay);
    }

    /// Nothing gets through until [`heal`](Self::heal). What was sent in the
    /// meantime still arrives if the link heals before it counts as lost.
    pub fn cut(&self, one: &MachineId, other: &MachineId) {
        self.change(one, other, |condition| condition.cut = true);
    }

    pub fn heal(&self, one: &MachineId, other: &MachineId) {
        self.change(one, other, |condition| condition.cut = false);
    }

    /// Cuts every link between a machine in `side` and one that is not, also
    /// to machines that start later.
    pub fn split(&self, side: &[MachineId]) {
        self.change_splits(|splits| splits.push(side.to_vec()));
    }

    /// Undoes a [`split`](Self::split) of the same machines.
    pub fn unsplit(&self, side: &[MachineId]) {
        self.change_splits(|splits| splits.retain(|split| split != side));
    }

    /// Ends the connection between two machines at once. They reconnect by
    /// themselves.
    pub fn drop_connection(&self, one: &MachineId, other: &MachineId) {
        let connections = self.lock().wire(one, other).connections.split_off(0);

        for end in connections.iter().flatten() {
            end.cancel();
        }
    }

    fn change_splits(&self, change: impl FnOnce(&mut Vec<Vec<MachineId>>)) {
        let mut state = self.lock();
        let State { wires, splits, .. } = &mut *state;

        change(splits);

        for (ends, wire) in wires {
            let split = is_split(splits, ends);
            wire.condition
                .send_modify(|condition| condition.split = split);
        }
    }

    fn change(&self, one: &MachineId, other: &MachineId, change: impl FnOnce(&mut Condition)) {
        self.lock().wire(one, other).condition.send_modify(change);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn wire(&mut self, one: &MachineId, other: &MachineId) -> &mut Wire {
        let ends = [one.min(other).clone(), one.max(other).clone()];

        let split = is_split(&self.splits, &ends);

        self.wires.entry(ends).or_insert_with(|| Wire {
            condition: watch::Sender::new(Condition {
                split,
                ..Condition::default()
            }),
            connections: Vec::new(),
        })
    }
}

fn is_split(splits: &[Vec<MachineId>], [one, other]: &[MachineId; 2]) -> bool {
    splits
        .iter()
        .any(|side| side.contains(one) != side.contains(other))
}

pub struct MemoryTransport {
    machine: MachineId,
    network: MemoryNetwork,
}

impl MemoryTransport {
    pub async fn connect(
        &self,
        machine: &MachineId,
        purpose: Purpose,
    ) -> io::Result<MemoryConnection> {
        let (arrivals, condition) = {
            let mut state = self.network.lock();
            let arrivals = state.machines.get(machine).cloned();

            (
                arrivals,
                state.wire(&self.machine, machine).condition.subscribe(),
            )
        };
        let arrivals = arrivals.ok_or(io::ErrorKind::HostUnreachable)?;
        let round_trip = condition.borrow().delay * 2;

        sleep(round_trip).await;

        if condition.borrow().is_silent() {
            return Err(io::ErrorKind::TimedOut.into());
        }

        let (own, theirs) = connection_pair(condition);
        let arrival = Connection {
            machine: self.machine.clone(),
            purpose,
            link: Link::Memory(theirs),
        };

        arrivals
            .send(arrival)
            .await
            .map_err(|_| io::ErrorKind::ConnectionRefused)?;

        let mut state = self.network.lock();
        let connections = &mut state.wire(&self.machine, machine).connections;

        connections.retain(|ends| ends.iter().any(|end| !end.is_cancelled()));
        connections.push([own.ended.clone(), own.ended_there.clone()]);

        Ok(own)
    }
}

/// The state of the ledger by which the other side says that this one was removed.
type Removal = Arc<Mutex<Option<u64>>>;

/// One machine's end of a connection. It closes when its last clone is
/// dropped.
#[derive(Clone)]
pub struct MemoryConnection {
    condition: watch::Receiver<Condition>,
    ended: CancellationToken,
    ended_there: CancellationToken,
    removed: Removal,
    removed_there: Removal,
    to_there: mpsc::UnboundedSender<Stream>,
    from_there: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Stream>>>,
    _close: Arc<DropGuard>,
}

fn connection_pair(condition: watch::Receiver<Condition>) -> (MemoryConnection, MemoryConnection) {
    let (to_second, from_first) = mpsc::unbounded_channel();
    let (to_first, from_second) = mpsc::unbounded_channel();
    let first_ended = CancellationToken::new();
    let second_ended = CancellationToken::new();
    let [first_removed, second_removed] = [Removal::default(), Removal::default()];

    tokio::spawn(notice_loss(
        condition.clone(),
        first_ended.clone(),
        second_ended.clone(),
        [first_removed.clone(), second_removed.clone()],
    ));

    let first = MemoryConnection {
        _close: Arc::new(first_ended.clone().drop_guard()),
        condition: condition.clone(),
        ended: first_ended.clone(),
        ended_there: second_ended.clone(),
        removed: first_removed.clone(),
        removed_there: second_removed.clone(),
        to_there: to_second,
        from_there: Arc::new(tokio::sync::Mutex::new(from_second)),
    };
    let second = MemoryConnection {
        _close: Arc::new(second_ended.clone().drop_guard()),
        condition,
        ended: second_ended,
        ended_there: first_ended,
        removed: second_removed,
        removed_there: first_removed,
        to_there: to_first,
        from_there: Arc::new(tokio::sync::Mutex::new(from_first)),
    };

    (first, second)
}

/// Ends both sides once the link was cut for too long, and passes on that one
/// side closed the connection as soon as the link lets it through.
async fn notice_loss(
    mut condition: watch::Receiver<Condition>,
    first: CancellationToken,
    second: CancellationToken,
    removals: [Removal; 2],
) {
    let lose = || {
        for removal in &removals {
            lock(removal).take();
        }

        first.cancel();
        second.cancel();
    };

    loop {
        tokio::select! {
            () = first.cancelled() => break,
            () = second.cancelled() => break,
            cut = condition.wait_for(Condition::is_silent) => if cut.is_err() { break },
        }

        if timeout(LOST_AFTER, passing(&mut condition)).await.is_err() {
            lose();
            return;
        }
    }

    let delay = condition.borrow().delay;

    sleep(delay).await;

    if timeout(LOST_AFTER, passing(&mut condition)).await.is_err() {
        lose();
    }

    first.cancel();
    second.cancel();
}

async fn passing(condition: &mut watch::Receiver<Condition>) {
    let _ = condition.wait_for(|condition| !condition.is_silent()).await;
}

impl MemoryConnection {
    pub fn round_trip(&self) -> Duration {
        self.condition.borrow().delay * 2
    }

    pub fn open(&self) -> io::Result<Stream> {
        if self.is_closed() {
            return Err(io::ErrorKind::ConnectionReset.into());
        }

        let (send_here, recv_there) = pipe(&self.condition, &self.ended, &self.ended_there);
        let (send_there, recv_here) = pipe(&self.condition, &self.ended_there, &self.ended);

        self.to_there
            .send(stream(send_there, recv_there))
            .map_err(|_| io::ErrorKind::ConnectionReset)?;

        Ok(stream(send_here, recv_here))
    }

    pub async fn accept(&self) -> io::Result<Stream> {
        let mut from_there = self.from_there.lock().await;

        tokio::select! {
            biased;
            () = self.ended.cancelled() => Err(io::ErrorKind::ConnectionReset.into()),
            stream = from_there.recv() => stream.ok_or(io::ErrorKind::ConnectionReset.into()),
        }
    }

    pub async fn closed(&self) {
        self.ended.cancelled().await;
    }

    pub fn is_closed(&self) -> bool {
        self.ended.is_cancelled()
    }

    pub fn removed_at(&self) -> Option<u64> {
        self.is_closed().then(|| *lock(&self.removed)).flatten()
    }

    pub fn close_as_removed(&self, at: u64) {
        *lock(&self.removed_there) = Some(at);
        self.close();
    }

    pub fn close(&self) {
        self.ended.cancel();
    }
}

fn stream(send: SendPipe, recv: RecvPipe) -> Stream {
    Stream {
        send: SendStream(SendHalf::Memory(send)),
        recv: RecvStream(RecvHalf::Memory(recv)),
    }
}

#[derive(Debug)]
pub struct SendPipe(DuplexStream);

#[derive(Debug)]
pub struct RecvPipe {
    bytes: DuplexStream,
    complete: Arc<AtomicBool>,
}

/// One direction of a stream. Each side of it ends when its own machine
/// learns that the connection is gone.
fn pipe(
    condition: &watch::Receiver<Condition>,
    sender_ended: &CancellationToken,
    receiver_ended: &CancellationToken,
) -> (SendPipe, RecvPipe) {
    let (send, mut outgoing) = duplex(PIPE_BYTES);
    let (mut arriving, recv) = duplex(PIPE_BYTES);
    let (on_the_way, mut chunks) = mpsc::channel::<(Instant, Option<Bytes>)>(CHUNKS_ON_THE_WAY);
    let complete = Arc::new(AtomicBool::new(false));

    let clock = condition.clone();
    let depart = async move {
        loop {
            let mut chunk = vec![0; CHUNK_BYTES];
            let Ok(length) = outgoing.read(&mut chunk).await else {
                return;
            };
            let arrives = Instant::now() + clock.borrow().delay;
            let is_end = length == 0;

            chunk.truncate(length);

            let content = (!is_end).then(|| Bytes::from(chunk));
            let sent = on_the_way.send((arrives, content)).await;

            if is_end || sent.is_err() {
                return;
            }
        }
    };

    let mut condition = condition.clone();
    let is_complete = complete.clone();
    let ended = receiver_ended.clone();
    let arrive = async move {
        while let Some((arrives, content)) = chunks.recv().await {
            sleep_until(arrives).await;
            passing(&mut condition).await;

            let Some(content) = content else {
                is_complete.store(true, Ordering::Release);
                return;
            };

            if arriving.write_all(&content).await.is_err() {
                return;
            }
        }

        ended.cancelled().await;
    };

    tokio::spawn(sender_ended.clone().run_until_cancelled_owned(depart));
    tokio::spawn(receiver_ended.clone().run_until_cancelled_owned(arrive));

    (
        SendPipe(send),
        RecvPipe {
            bytes: recv,
            complete,
        },
    )
}

impl AsyncWrite for SendPipe {
    fn poll_write(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(context, bytes)
    }

    fn poll_flush(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(context)
    }

    fn poll_shutdown(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(context)
    }
}

impl AsyncRead for RecvPipe {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let pipe = self.get_mut();
        let already = buffer.filled().len();

        ready!(Pin::new(&mut pipe.bytes).poll_read(context, buffer))?;

        let is_end = buffer.filled().len() == already && buffer.remaining() > 0;

        if is_end && !pipe.complete.load(Ordering::Acquire) {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }

        Poll::Ready(Ok(()))
    }
}

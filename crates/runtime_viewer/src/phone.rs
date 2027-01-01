use std::{future::pending, io, time::Duration};

use futures_util::{StreamExt, stream::FuturesUnordered};
use runtime_client::{Request, Update};
use runtime_protocol::id::MachineId;
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt, copy},
    net::UnixStream,
    sync::{mpsc, watch},
    time::{sleep, timeout},
};

use crate::{
    connection::{LOOKS_FOR, Nodes, RETRY, keep_connected, lost},
    member::{Member, Visit},
    notice::NoticeArriving,
};

/// How long it stays connected after it was used or called, so that what
/// follows at once needs no second call.
const STAYS_FOR: Duration = Duration::from_secs(30);
const TRY_AGAIN: Duration = Duration::from_secs(5);

/// What the phone tells about itself.
#[derive(Clone)]
pub struct Signals {
    /// How many need the network now: a window in front, or an answer from a
    /// notification.
    pub uses: watch::Receiver<usize>,
    /// Goes up when the phone has another network or has slept.
    pub network: watch::Receiver<u64>,
}

/// The other ends of what a window is given.
pub struct App {
    pub requests: mpsc::UnboundedReceiver<Request>,
    pub updates: mpsc::UnboundedSender<Update>,
}

/// Why a [`Phone`] runs no more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Nothing can send an app any more.
    Gone,
    /// A control plane node said that this phone was removed from the network. It never
    /// follows from silence, from an older node or from one that is behind.
    Removed,
}

/// Connects a member while the phone is used or called, and rests otherwise.
pub struct Phone {
    pub member: Member,
    pub signals: Signals,
    /// The newest takes over from the one before, because the phone outlives
    /// its windows.
    pub apps: mpsc::UnboundedReceiver<App>,
    /// Connections of another app on this phone, a [`Guest`](crate::Guest). Each goes to a
    /// control plane node as it is, so the two apps may have different versions. It closes
    /// when the node goes away or none is found, and is a use of the phone until then.
    pub streams: mpsc::UnboundedReceiver<UnixStream>,
    pub notices: mpsc::UnboundedSender<NoticeArriving>,
    /// Whether it is connected. The phone must not sleep in that time.
    pub connected: watch::Sender<bool>,
}

impl Phone {
    /// Its connections are closed when it returns, so that another app can run the same
    /// member.
    pub async fn run(mut self) -> Ended {
        let Some(mut app) = self.apps.recv().await else {
            return Ended::Gone;
        };

        loop {
            let begins = match self.rest(&mut app).await {
                Rested::Begins(begins) => begins,
                Rested::Gone => return Ended::Gone,
            };

            self.connected.send_replace(true);
            let ended = self.visit(begins, &mut app).await;
            self.connected.send_replace(false);

            if let Some(ended) = ended {
                return ended;
            }

            tell_not_in_use(&app);
        }
    }

    async fn rest(&mut self, app: &mut App) -> Rested {
        loop {
            tokio::select! {
                biased;
                newer = self.apps.recv() => match newer {
                    Some(newer) => *app = newer,
                    None => return Rested::Gone,
                },
                Some(stream) = self.streams.recv() => {
                    return Rested::Begins(Begins::Stream(stream));
                }
                used = self.signals.uses.wait_for(|uses| *uses > 0) => {
                    return match used {
                        Ok(_) => Rested::Begins(Begins::Used),
                        Err(_) => Rested::Gone,
                    };
                }
                changed = self.signals.network.changed() => {
                    if changed.is_err() {
                        return Rested::Gone;
                    }
                }
                caller = self.member.rest() => return Rested::Begins(Begins::Called(caller)),
            }
        }
    }

    /// Returns nothing if the phone is to rest.
    async fn visit(&mut self, begins: Begins, app: &mut App) -> Option<Ended> {
        let (caller, first) = match begins {
            Begins::Used => (None, None),
            Begins::Called(caller) => (Some(caller), None),
            Begins::Stream(stream) => (None, Some(stream)),
        };
        let Ok(visit) = self.member.visit(caller.as_ref()).await else {
            drop(first);
            sleep(TRY_AGAIN).await;
            return None;
        };
        let Self {
            signals,
            apps,
            streams,
            notices,
            ..
        } = self;
        let open = watch::Sender::new(0);
        let ended = {
            let notices = async {
                loop {
                    let _ = notices.send(visit.next_notice().await);
                }
            };
            let machines = async {
                if caller.is_some() {
                    used(signals.uses.clone(), open.subscribe()).await;
                    visit.connect_to_all();
                }

                visit.follow_settings().await;
            };
            let over = async {
                tokio::select! {
                    () = notices => {}
                    () = machines => {}
                    () = carry_all(&visit, first, streams, &open) => {}
                    () = tell_network_changes(&visit, signals.network.clone()) => {}
                    () = unused(signals.uses.clone(), open.subscribe()) => {}
                }
            };
            tokio::pin!(over);

            loop {
                tokio::select! {
                    newer = apps.recv() => match newer {
                        Some(newer) => *app = newer,
                        None => break Some(Ended::Gone),
                    },
                    () = serve(&visit, signals.uses.clone(), app) => {}
                    () = visit.removed() => break Some(Ended::Removed),
                    () = &mut over => break None,
                }
            }
        };
        visit.close().await;

        ended
    }
}

/// Never returns. The app has no connection before it is used, also while another app is.
async fn serve(visit: &Visit<'_>, mut uses: watch::Receiver<usize>, app: &mut App) {
    let _ = uses.wait_for(|uses| *uses > 0).await;
    keep_connected(visit, &mut app.requests, &app.updates).await;

    pending().await
}

pub(crate) fn tell_not_in_use(app: &App) {
    let _ = app
        .updates
        .send(Update::Disconnected(lost("Not in use".to_owned())));
}

/// Never returns. `open` is how many streams there are.
async fn carry_all(
    visit: &Visit<'_>,
    first: Option<UnixStream>,
    streams: &mut mpsc::UnboundedReceiver<UnixStream>,
    open: &watch::Sender<usize>,
) {
    let mut carried: FuturesUnordered<_> = first
        .into_iter()
        .map(|stream| carry(visit, stream))
        .collect();

    loop {
        open.send_replace(carried.len());

        tokio::select! {
            Some(stream) = streams.recv() => carried.push(carry(visit, stream)),
            Some(()) = carried.next() => {}
            else => return pending().await,
        }
    }
}

/// Returns once one of the ends is gone, and everything it sent is passed on.
async fn carry(visit: &Visit<'_>, stream: UnixStream) {
    let node = timeout(LOOKS_FOR, async {
        loop {
            for node in visit.nodes() {
                if let Ok(opened) = visit.open(&node).await {
                    return opened;
                }
            }

            sleep(RETRY).await;
        }
    });
    let Ok((from_node, to_node)) = node.await else {
        return;
    };
    let (from_app, to_app) = stream.into_split();

    tokio::select! {
        _ = pass_on(from_node, to_app) => {}
        _ = pass_on(from_app, to_node) => {}
    }
}

async fn pass_on(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    copy(&mut from, &mut to).await?;
    to.shutdown().await
}

/// Returns once the app is gone.
async fn tell_network_changes(visit: &Visit<'_>, mut network: watch::Receiver<u64>) {
    while network.changed().await.is_ok() {
        visit.network_changed().await;
    }
}

/// Returns once nobody has used the phone for a while, and no stream was open.
pub(crate) async fn unused(mut uses: watch::Receiver<usize>, mut streams: watch::Receiver<usize>) {
    loop {
        if uses.wait_for(|uses| *uses == 0).await.is_err()
            || streams.wait_for(|streams| *streams == 0).await.is_err()
        {
            return;
        }

        tokio::select! {
            () = sleep(STAYS_FOR) => return,
            () = used(uses.clone(), streams.clone()) => {
                if uses.has_changed().is_err() {
                    return;
                }
            }
        }
    }
}

/// Returns once there is a use or a stream, or nothing can tell any more.
async fn used(mut uses: watch::Receiver<usize>, mut streams: watch::Receiver<usize>) {
    tokio::select! {
        _ = uses.wait_for(|uses| *uses > 0) => {}
        _ = streams.wait_for(|streams| *streams > 0) => {}
    }
}

enum Rested {
    Begins(Begins),
    Gone,
}

/// Why it connects.
enum Begins {
    Used,
    Called(MachineId),
    Stream(UnixStream),
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tokio::time::Instant;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_open_stream_is_a_use_until_it_closes() {
        let (uses, streams) = (watch::Sender::new(0), watch::Sender::new(1));
        let over = tokio::spawn(unused(uses.subscribe(), streams.subscribe()));

        sleep(STAYS_FOR * 10).await;
        assert!(!over.is_finished());

        let closed = Instant::now();
        streams.send_replace(0);
        over.await.unwrap();
        assert_eq!(closed.elapsed(), STAYS_FOR);
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_used_once_nobody_can_tell() {
        let (uses, streams) = (watch::Sender::new(0), watch::Sender::new(0));
        let over = tokio::spawn(unused(uses.subscribe(), streams.subscribe()));

        drop(uses);

        timeout(STAYS_FOR / 2, over).await.unwrap().unwrap();
    }
}

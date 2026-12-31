use std::{future::pending, time::Duration};

use runtime_client::{Request, Update};
use runtime_protocol::id::MachineId;
use tokio::{
    sync::{mpsc, watch},
    time::sleep,
};

use crate::{
    connection::{keep_connected, lost},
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

/// Connects a member while the phone is used or called, and rests otherwise.
pub struct Phone {
    pub member: Member,
    pub signals: Signals,
    /// The newest takes over from the one before, because the phone outlives
    /// its windows.
    pub apps: mpsc::UnboundedReceiver<App>,
    pub notices: mpsc::UnboundedSender<NoticeArriving>,
    /// Whether it is connected. The phone must not sleep in that time.
    pub connected: watch::Sender<bool>,
}

impl Phone {
    /// Returns once nothing can send an app any more.
    pub async fn run(mut self) {
        let Some(mut app) = self.apps.recv().await else {
            return;
        };

        loop {
            let caller = match self.rest(&mut app).await {
                Rested::Used => None,
                Rested::Called(caller) => Some(caller),
                Rested::Gone => return,
            };

            self.connected.send_replace(true);
            let is_gone = self.visit(caller, &mut app).await;
            self.connected.send_replace(false);

            if is_gone {
                return;
            }

            let _ = app
                .updates
                .send(Update::Disconnected(lost("Not in use".to_owned())));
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
                used = self.signals.uses.wait_for(|uses| *uses > 0) => {
                    return match used {
                        Ok(_) => Rested::Used,
                        Err(_) => Rested::Gone,
                    };
                }
                changed = self.signals.network.changed() => {
                    if changed.is_err() {
                        return Rested::Gone;
                    }
                }
                caller = self.member.rest() => return Rested::Called(caller),
            }
        }
    }

    /// Returns whether nothing can send an app any more.
    async fn visit(&mut self, caller: Option<MachineId>, app: &mut App) -> bool {
        let Ok(visit) = self.member.visit(caller.as_ref()).await else {
            sleep(TRY_AGAIN).await;
            return false;
        };
        let is_called = caller.is_some();
        let uses = &self.signals.uses;
        let is_gone = {
            let notices = async {
                loop {
                    let _ = self.notices.send(visit.next_notice().await);
                }
            };
            let over = async {
                tokio::select! {
                    () = notices => {}
                    () = tell_network_changes(&visit, self.signals.network.clone()) => {}
                    () = unused(uses.clone()) => {}
                }
            };
            tokio::pin!(over);

            loop {
                tokio::select! {
                    newer = self.apps.recv() => match newer {
                        Some(newer) => *app = newer,
                        None => break true,
                    },
                    () = serve(&visit, is_called, uses.clone(), app) => {}
                    () = &mut over => break false,
                }
            }
        };
        visit.close().await;

        is_gone
    }
}

/// Never returns. After a call it looks for the other machines only once the
/// phone is used.
async fn serve(
    visit: &Visit<'_>,
    is_called: bool,
    mut uses: watch::Receiver<usize>,
    app: &mut App,
) {
    if is_called {
        let _ = uses.wait_for(|uses| *uses > 0).await;
        visit.connect_to_all();
    }

    tokio::select! {
        () = keep_connected(visit, &mut app.requests, &app.updates) => {}
        () = visit.follow_settings() => {}
    }

    pending().await
}

/// Returns once the app is gone.
async fn tell_network_changes(visit: &Visit<'_>, mut network: watch::Receiver<u64>) {
    while network.changed().await.is_ok() {
        visit.network_changed().await;
    }
}

/// Returns once nobody has used the phone for a while.
async fn unused(mut uses: watch::Receiver<usize>) {
    loop {
        if uses.wait_for(|uses| *uses == 0).await.is_err() {
            return;
        }

        tokio::select! {
            () = sleep(STAYS_FOR) => return,
            used = uses.wait_for(|uses| *uses > 0) => {
                if used.is_err() {
                    return;
                }
            }
        }
    }
}

enum Rested {
    Used,
    Called(MachineId),
    Gone,
}

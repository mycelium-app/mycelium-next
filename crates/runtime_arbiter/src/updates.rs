use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use runtime_protocol::{
    id::Timestamp,
    updates::{ArbiterOrder, ArbiterReport, Installed, UpdateState, UpdateStatus},
    version::is_newer,
};
use runtime_update::{Error, Installation};
use tokio::time::{Instant, sleep};

const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(5 * 60);
const DOWNLOAD_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);

/// What this arbiter knows about new versions, and does when it is told to.
pub struct Updates {
    installation: Installation,
    known: Mutex<Known>,
}

#[derive(Default)]
struct Known {
    newer: Option<String>,
    /// The version that a person wants here.
    ordered: Option<String>,
    not_downloaded: Option<NotDownloaded>,
}

struct NotDownloaded {
    version: String,
    since: Instant,
    again_at: Timestamp,
}

impl Updates {
    pub fn new(installation: Installation) -> Self {
        Self {
            installation,
            known: Mutex::default(),
        }
    }

    pub async fn keep_looking(&self) -> Infallible {
        loop {
            let wait = match self.installation.newest().await {
                Ok(newest) => {
                    let newer = is_newer(&newest, self.installation.version()).then_some(newest);
                    self.lock().newer = newer;
                    LOOK_EVERY
                }
                Err(_) => LOOK_AGAIN_AFTER,
            };
            sleep(wait).await;
        }
    }

    /// The report already says that the update runs, if it could start.
    pub fn follow(self: &Arc<Self>, order: ArbiterOrder) -> ArbiterReport {
        match order {
            ArbiterOrder::Report => {}
            ArbiterOrder::Wait { to } => self.wait_for_turn(to),
            ArbiterOrder::Update { to } => self.update(to),
        }

        let known = self.lock();
        let state = self.installation.state();
        let failed = match &state {
            UpdateState::Failed { version, .. } => Some(version.clone()),
            _ => None,
        };
        ArbiterReport {
            version: self.installation.version().to_owned(),
            updates: UpdateStatus {
                installed: self.installation.installed(),
                newer: known.newer.clone(),
                state: known.state(state),
            },
            failed,
            remembers_orders: true,
        }
    }

    fn wait_for_turn(&self, to: String) {
        let mut known = self.lock();
        let can_update = self.installation.installed() == Installed::Download;
        if can_update && is_newer(&to, self.installation.version()) {
            known.ordered = Some(to);
            known.not_downloaded = None;
        }
    }

    fn update(self: &Arc<Self>, to: String) {
        let mut known = self.lock();
        let was_replaced = known.ordered.as_ref().is_some_and(|it| is_newer(it, &to));
        if self.is_updating() || was_replaced {
            return;
        }

        let prepared = self.installation.prepare(&to);
        let has_begun = self.is_updating();
        let is_ordered = has_begun && known.ordered.take().is_some();
        if has_begun {
            known.not_downloaded = None;
        }

        drop(known);
        let updates = self.clone();
        tokio::spawn(async move {
            let switched = match prepared.await {
                Ok(prepared) => updates.installation.switch(prepared),
                Err(error) => Err(error),
            };
            let Err(error) = switched else {
                return;
            };
            eprintln!("The update to {to} did not work: {error}");
            if !has_begun {
                return;
            }

            let mut known = updates.lock();
            let has_another_order = known.ordered.as_ref().is_some_and(|it| *it != to);
            if has_another_order {
                return;
            }

            if !matches!(error, Error::Download { .. }) {
                known.ordered = None;
                return;
            }

            known.not_downloaded = Some(NotDownloaded {
                version: to.clone(),
                since: Instant::now(),
                again_at: in_an_hour(),
            });
            if is_ordered {
                known.ordered = Some(to);
            }
        });
    }

    fn is_updating(&self) -> bool {
        matches!(self.installation.state(), UpdateState::Updating { .. })
    }

    pub fn started(&self) {
        if let Err(error) = self.installation.started() {
            eprintln!("The arbiter could not save that it started: {error}");
        }
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Known {
    /// After the hour an arbiter that nobody gave an order is idle again. Only the leader
    /// knows whether the network can spare this vote.
    fn state(&self, installation: UpdateState) -> UpdateState {
        if matches!(installation, UpdateState::Updating { .. }) {
            return installation;
        }

        let not_downloaded = self.not_downloaded.as_ref();
        if let Some(it) = not_downloaded.filter(|it| it.since.elapsed() < DOWNLOAD_AGAIN_AFTER) {
            return UpdateState::NotDownloaded {
                version: it.version.clone(),
                again_at: it.again_at,
            };
        }

        let to = self.ordered.clone();
        to.map_or(installation, |to| UpdateState::Waiting { to })
    }
}

fn in_an_hour() -> Timestamp {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let then = now.unwrap_or_default() + DOWNLOAD_AGAIN_AFTER;
    Timestamp(u64::try_from(then.as_millis()).unwrap_or(u64::MAX))
}

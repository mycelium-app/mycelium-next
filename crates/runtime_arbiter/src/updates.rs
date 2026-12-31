use std::{
    convert::Infallible,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use runtime_protocol::{
    id::Timestamp,
    updates::{ArbiterOrder, ArbiterReport, UpdateState, UpdateStatus},
    version::is_newer,
};
use runtime_update::{Error, Installation};
use tokio::time::sleep;

const LOOK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(5 * 60);
const DOWNLOAD_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);

/// What this arbiter knows about new versions, and does when it is told to.
pub struct Updates {
    installation: Installation,
    newer: Mutex<Option<String>>,
    not_downloaded: Mutex<Option<NotDownloaded>>,
}

struct NotDownloaded {
    version: String,
    again_at: Timestamp,
}

impl Updates {
    pub fn new(installation: Installation) -> Self {
        Self {
            installation,
            newer: Mutex::new(None),
            not_downloaded: Mutex::new(None),
        }
    }

    pub async fn keep_looking(&self) -> Infallible {
        loop {
            let wait = match self.installation.newest().await {
                Ok(newest) => {
                    let newer = is_newer(&newest, self.installation.version()).then_some(newest);
                    *lock(&self.newer) = newer;
                    LOOK_EVERY
                }
                Err(_) => LOOK_AGAIN_AFTER,
            };
            sleep(wait).await;
        }
    }

    /// The report already says that the update runs, if it could start.
    pub fn follow(self: &Arc<Self>, order: ArbiterOrder) -> ArbiterReport {
        if let ArbiterOrder::Update { to } = order {
            let updates = self.clone();
            let prepared = self.installation.prepare(&to);
            tokio::spawn(async move {
                let prepared = prepared.await;
                let again_at = after(DOWNLOAD_AGAIN_AFTER);
                *lock(&updates.not_downloaded) = matches!(prepared, Err(Error::Download { .. }))
                    .then(|| NotDownloaded {
                        version: to.clone(),
                        again_at,
                    });
                let switched = match prepared {
                    Ok(prepared) => updates.installation.switch(prepared),
                    Err(error) => Err(error),
                };
                if let Err(error) = switched {
                    eprintln!("The update to {to} did not work: {error}");
                }
            });
        }

        ArbiterReport {
            version: self.installation.version().to_owned(),
            updates: UpdateStatus {
                installed: self.installation.installed(),
                newer: lock(&self.newer).clone(),
                state: self.state(),
            },
        }
    }

    /// After the hour it is idle again, and waits for the next order: only the
    /// leader knows whether the network can spare this vote.
    fn state(&self) -> UpdateState {
        let state = self.installation.state();
        match &*lock(&self.not_downloaded) {
            Some(NotDownloaded { version, again_at })
                if !matches!(state, UpdateState::Updating { .. })
                    && *again_at > after(Duration::ZERO) =>
            {
                UpdateState::NotDownloaded {
                    version: version.clone(),
                    again_at: *again_at,
                }
            }
            _ => state,
        }
    }

    pub fn started(&self) {
        if let Err(error) = self.installation.started() {
            eprintln!("The arbiter could not save that it started: {error}");
        }
    }
}

/// The moment that comes `wait` from now.
fn after(wait: Duration) -> Timestamp {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    let then = now.unwrap_or_default() + wait;
    Timestamp(u64::try_from(then.as_millis()).unwrap_or(u64::MAX))
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

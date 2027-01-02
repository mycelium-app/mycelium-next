//! What this machine knows about new versions of Runtime, and its own update.

use std::{
    sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError},
    time::Duration,
};

use futures_util::future::BoxFuture;
use runtime_protocol::{
    id::Timestamp,
    updates::{Installed, UpdateState, UpdateStatus},
    version::is_newer,
};
use runtime_update::{Error, Installation};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::{clock::now, routing::Routing};

const TRY_AGAIN_AFTER: Duration = Duration::from_secs(60 * 60);

/// Replaces the Runtime of this machine.
pub trait Installer: Send + Sync + 'static {
    /// The version that runs.
    fn version(&self) -> String;
    fn installed(&self) -> Installed;
    /// What the last update did, also after a restart.
    fn state(&self) -> UpdateState;
    fn newest(&self) -> BoxFuture<'_, anyhow::Result<String>>;
    /// The state is `Updating` once this returns, before the future is polled. Any other
    /// state says that the update could not begin.
    /// This program is stopped soon after the future succeeds.
    fn install(&self, version: &str) -> BoxFuture<'static, Result<(), NotInstalled>>;
}

pub struct NotInstalled {
    pub reason: String,
    /// The version may be fine: its download could not be fetched.
    pub is_out_of_reach: bool,
}

impl Installer for Installation {
    fn version(&self) -> String {
        Installation::version(self).to_owned()
    }

    fn installed(&self) -> Installed {
        Installation::installed(self)
    }

    fn state(&self) -> UpdateState {
        Installation::state(self)
    }

    fn newest(&self) -> BoxFuture<'_, anyhow::Result<String>> {
        Box::pin(async move { Ok(Installation::newest(self).await?) })
    }

    fn install(&self, version: &str) -> BoxFuture<'static, Result<(), NotInstalled>> {
        let preparing = self.prepare(version);
        let installation = self.clone();
        Box::pin(async move {
            let switched = match preparing.await {
                Ok(prepared) => installation.switch(prepared),
                Err(error) => Err(error),
            };
            switched.map_err(|error| NotInstalled {
                reason: error.to_string(),
                is_out_of_reach: matches!(error, Error::Download { .. }),
            })
        })
    }
}

/// What the leader of the ledger asks of a machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    /// Only asks for what it tells.
    Report,
    /// A person wants this version there. It is installed once its turn comes.
    Wait {
        to: String,
    },
    Update {
        to: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Told {
    pub status: UpdateStatus,
    /// The version that does not work on this machine.
    pub failed: Option<String>,
}

#[derive(Clone)]
pub struct OwnUpdates(Arc<Shared>);

struct Shared {
    routing: Routing,
    installer: OnceLock<Box<dyn Installer>>,
    known: Mutex<Known>,
}

struct Known {
    /// When a leader last asked, or when this program started.
    asked_at: Instant,
    newest: Option<String>,
    /// The version that a person wants here.
    ordered: Option<String>,
    not_downloaded: Option<NotDownloaded>,
}

struct NotDownloaded {
    version: String,
    since: Instant,
    again_at: Timestamp,
}

impl OwnUpdates {
    pub fn new(routing: Routing) -> Self {
        Self(Arc::new(Shared {
            routing,
            installer: OnceLock::new(),
            known: Mutex::new(Known {
                asked_at: Instant::now(),
                newest: None,
                ordered: None,
                not_downloaded: None,
            }),
        }))
    }

    /// Until this is called, the machine tells nothing about updates.
    pub fn start(&self, installer: impl Installer) {
        let _ = self.0.installer.set(Box::new(installer));
        self.tell();
    }

    pub async fn look(&self) -> anyhow::Result<()> {
        if let Some(installer) = self.0.installer.get() {
            let newest = installer.newest().await?;
            self.lock().newest = Some(newest);
            self.tell();
        }

        Ok(())
    }

    /// Has every machine see what this one tells now.
    pub fn tell(&self) {
        if let Some(told) = self.told() {
            self.0.routing.tell_updates(told.status);
        }
    }

    /// `None` from a machine that tells nothing about updates.
    pub fn follow(&self, order: Order) -> Option<Told> {
        self.lock().asked_at = Instant::now();
        match order {
            Order::Report => {}
            Order::Wait { to } => {
                let mut known = self.lock();
                known.ordered = Some(to);
                known.not_downloaded = None;
                drop(known);
                self.tell();
            }
            Order::Update { to } => self.install(&to),
        }

        self.told()
    }

    /// How long no leader has given an order or asked for a report.
    pub fn unasked_for(&self) -> Duration {
        self.lock().asked_at.elapsed()
    }

    /// Installs a newer version, unless it failed here before. Returns whether there is one.
    pub fn install_newest(&self) -> bool {
        let Some(told) = self.told() else {
            return false;
        };
        let newer = told
            .status
            .newer
            .filter(|it| told.failed.as_ref() != Some(it));
        let (Installed::Download, Some(newer)) = (told.status.installed, newer) else {
            return false;
        };
        self.install(&newer);
        true
    }

    fn told(&self) -> Option<Told> {
        let installer = self.0.installer.get()?;
        let state = installer.state();
        let failed = failed_version(&state);
        let is_updating = matches!(state, UpdateState::Updating { .. });
        let known = self.lock();
        let state = if is_updating {
            state
        } else {
            known.state().unwrap_or(state)
        };
        let version = installer.version();
        let newer = known.newest.clone().filter(|it| is_newer(it, &version));
        Some(Told {
            status: UpdateStatus {
                installed: installer.installed(),
                newer,
                state,
            },
            failed,
        })
    }

    fn install(&self, to: &str) {
        let Some(installer) = self.0.installer.get() else {
            return;
        };
        let mut known = self.lock();
        let is_updating = matches!(installer.state(), UpdateState::Updating { .. });
        let was_replaced = known.ordered.as_ref().is_some_and(|it| is_newer(it, to));
        if is_updating || was_replaced {
            return;
        }

        let installing = installer.install(to);
        let has_begun = matches!(installer.state(), UpdateState::Updating { .. });
        let is_ordered = has_begun && known.ordered.take().is_some();
        if has_begun {
            known.not_downloaded = None;
        }

        drop(known);
        self.tell();
        let (updates, to) = (self.clone(), to.to_owned());
        tokio::spawn(async move {
            let Err(error) = installing.await else {
                return;
            };
            eprintln!("Mycelium Runtime was not updated: {}", error.reason);
            if has_begun {
                updates.lock().ended(to, is_ordered, error.is_out_of_reach);
            }

            updates.tell();
        });
    }

    fn lock(&self) -> MutexGuard<'_, Known> {
        self.0.known.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Known {
    /// After an update that did not work. An order for another version came meanwhile.
    fn ended(&mut self, version: String, is_ordered: bool, is_out_of_reach: bool) {
        if self.ordered.as_ref().is_some_and(|it| *it != version) {
            return;
        }

        if !is_out_of_reach {
            self.ordered = None;
            return;
        }

        self.not_downloaded = Some(NotDownloaded {
            version: version.clone(),
            since: Instant::now(),
            again_at: Timestamp(now().0 + TRY_AGAIN_AFTER.as_millis() as u64),
        });
        if is_ordered {
            self.ordered = Some(version);
        }
    }

    /// `None` if there is nothing to say but what the installation says itself.
    fn state(&self) -> Option<UpdateState> {
        let not_downloaded = self.not_downloaded.as_ref();
        if let Some(it) = not_downloaded.filter(|it| it.since.elapsed() < TRY_AGAIN_AFTER) {
            return Some(UpdateState::NotDownloaded {
                version: it.version.clone(),
                again_at: it.again_at,
            });
        }

        let to = self.ordered.clone()?;
        Some(UpdateState::Waiting { to })
    }
}

pub fn failed_version(state: &UpdateState) -> Option<String> {
    match state {
        UpdateState::Failed { version, .. } => Some(version.clone()),
        _ => None,
    }
}

#[cfg(test)]
pub mod tests {
    #![allow(clippy::unwrap_used)]

    use runtime_protocol::version::DEVELOPMENT;
    use tokio::sync::{Semaphore, watch};

    use super::*;

    impl OwnUpdates {
        pub fn was_asked(&self, ago: Duration) {
            self.lock().asked_at = Instant::now() - ago;
        }
    }

    /// Says it is another version once an update succeeds, instead of a restart.
    #[derive(Clone)]
    pub struct StandIn(Arc<Inner>);

    struct Inner {
        name: &'static str,
        machine: watch::Sender<(String, UpdateState)>,
        all: Arc<All>,
    }

    /// The updates of every stand-in that shares this.
    pub struct All {
        pub begun: watch::Sender<Vec<&'static str>>,
        /// Each update takes one permit before it ends.
        pub may_end: Semaphore,
        pub outcome: watch::Sender<Outcome>,
    }

    #[derive(Clone, Copy, Default)]
    pub enum Outcome {
        #[default]
        Works,
        Fails,
        OutOfReach,
        /// Another update runs on the machine.
        CannotBegin,
    }

    impl All {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                begun: watch::Sender::default(),
                may_end: Semaphore::new(0),
                outcome: watch::Sender::default(),
            })
        }

        /// Waits until this many updates have begun.
        pub async fn begun(&self, count: usize) -> Vec<&'static str> {
            let mut begun = self.begun.subscribe();
            let begun = begun.wait_for(|begun| begun.len() >= count).await;
            begun.unwrap().clone()
        }
    }

    impl StandIn {
        pub fn new(name: &'static str, all: &Arc<All>) -> Self {
            Self(Arc::new(Inner {
                name,
                machine: watch::Sender::new(("1.0.0".to_owned(), UpdateState::Idle)),
                all: all.clone(),
            }))
        }

        pub async fn wait_for(&self, version: &str, state: &UpdateState) {
            let mut machine = self.0.machine.subscribe();
            let reached = machine.wait_for(|(runs, now)| runs == version && now == state);
            reached.await.unwrap();
        }
    }

    impl Installer for StandIn {
        fn version(&self) -> String {
            self.0.machine.borrow().0.clone()
        }

        fn installed(&self) -> Installed {
            Installed::Download
        }

        fn state(&self) -> UpdateState {
            self.0.machine.borrow().1.clone()
        }

        fn newest(&self) -> BoxFuture<'_, anyhow::Result<String>> {
            Box::pin(async { Ok("1.1.0".to_owned()) })
        }

        fn install(&self, version: &str) -> BoxFuture<'static, Result<(), NotInstalled>> {
            if matches!(*self.0.all.outcome.borrow(), Outcome::CannotBegin) {
                let reason = "another update is running on this machine".to_owned();
                return Box::pin(async {
                    Err(NotInstalled {
                        reason,
                        is_out_of_reach: false,
                    })
                });
            }

            let (inner, to) = (self.0.clone(), version.to_owned());
            let updating = UpdateState::Updating { to: to.clone() };
            inner.machine.send_modify(|(_, state)| *state = updating);
            inner.all.begun.send_modify(|begun| begun.push(inner.name));
            Box::pin(async move {
                inner.all.may_end.acquire().await.unwrap().forget();
                let outcome = *inner.all.outcome.borrow();
                let reason = format!("{to} did not start");
                inner.machine.send_modify(|(version, state)| {
                    *state = UpdateState::Idle;
                    match outcome {
                        Outcome::Works => *version = to,
                        Outcome::Fails => {
                            *state = UpdateState::Failed {
                                version: to,
                                reason: reason.clone(),
                            }
                        }
                        Outcome::OutOfReach | Outcome::CannotBegin => {}
                    }
                });
                match outcome {
                    Outcome::Works => Ok(()),
                    outcome => Err(NotInstalled {
                        reason,
                        is_out_of_reach: matches!(outcome, Outcome::OutOfReach),
                    }),
                }
            })
        }
    }

    #[tokio::test]
    async fn a_development_build_offers_and_starts_no_update() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), DEVELOPMENT).await;
        let updates = OwnUpdates::new(routing);
        let all = All::new();
        let atlas = StandIn::new("atlas", &all);
        let idle = (DEVELOPMENT.to_owned(), UpdateState::Idle);
        atlas.0.machine.send_replace(idle);
        updates.start(atlas);
        updates.look().await.unwrap();

        let told = updates.follow(Order::Report).unwrap();

        assert_eq!(told.status.newer, None);
        assert!(!updates.install_newest());
        assert!(all.begun.borrow().is_empty());
    }

    #[tokio::test]
    async fn an_update_to_an_older_version_than_the_ordered_one_does_not_begin() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), "1.0.0").await;
        let updates = OwnUpdates::new(routing);
        let all = All::new();
        updates.start(StandIn::new("atlas", &all));
        let to = "1.1.0".to_owned();
        updates.follow(Order::Wait { to: to.clone() });

        let late = Order::Update {
            to: "1.0.9".to_owned(),
        };
        let told = updates.follow(late).unwrap();

        assert_eq!(told.status.state, UpdateState::Waiting { to });
        assert!(all.begun.borrow().is_empty());
    }

    #[tokio::test]
    async fn an_order_for_a_version_that_then_fails_does_not_run_it_again() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), "1.0.0").await;
        let mut news = routing.follow_own();
        let updates = OwnUpdates::new(routing);
        let all = All::new();
        all.outcome.send_replace(Outcome::Fails);
        updates.start(StandIn::new("atlas", &all));
        let to = "1.1.0".to_owned();
        updates.follow(Order::Update { to: to.clone() });
        updates.follow(Order::Wait { to: to.clone() });

        all.may_end.add_permits(1);

        let ended = async {
            loop {
                let state = updates.follow(Order::Report).unwrap().status.state;
                if matches!(state, UpdateState::Failed { .. }) {
                    return;
                }

                news.changed().await.unwrap();
            }
        };
        let within = Duration::from_secs(10);
        tokio::time::timeout(within, ended).await.unwrap();
    }

    #[tokio::test]
    async fn an_order_outlasts_an_update_that_could_not_begin() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), "1.0.0").await;
        let updates = OwnUpdates::new(routing);
        let all = All::new();
        all.outcome.send_replace(Outcome::CannotBegin);
        updates.start(StandIn::new("atlas", &all));
        updates.look().await.unwrap();
        let to = "1.1.0".to_owned();
        updates.follow(Order::Wait { to: to.clone() });

        let refused = updates.follow(Order::Update { to: to.clone() }).unwrap();

        let waiting = UpdateState::Waiting { to: to.clone() };
        assert_eq!(refused.status.state, waiting);
        all.outcome.send_replace(Outcome::Works);
        let begun = updates.follow(Order::Update { to: to.clone() }).unwrap();
        assert_eq!(begun.status.state, UpdateState::Updating { to });
    }

    #[tokio::test(start_paused = true)]
    async fn an_ordered_update_whose_download_is_out_of_reach_waits_again_after_an_hour() {
        let folder = tempfile::tempdir().unwrap();
        let routing = Routing::open(folder.path().join("usage.json"), "1.0.0").await;
        let mut news = routing.follow_own();
        let updates = OwnUpdates::new(routing);
        let all = All::new();
        all.outcome.send_replace(Outcome::OutOfReach);
        all.may_end.add_permits(1);
        updates.start(StandIn::new("atlas", &all));
        updates.look().await.unwrap();
        let to = "1.1.0".to_owned();

        updates.follow(Order::Wait { to: to.clone() });
        updates.follow(Order::Update { to: to.clone() });
        let shown = loop {
            let told = updates.follow(Order::Report).unwrap();
            if !matches!(told.status.state, UpdateState::Updating { .. }) {
                break told;
            }

            news.changed().await.unwrap();
        };

        let state = shown.status.state;
        assert!(
            matches!(&state, UpdateState::NotDownloaded { version, .. } if *version == to),
            "{state:?}"
        );
        assert_eq!(shown.failed, None);

        tokio::time::advance(TRY_AGAIN_AFTER).await;
        let later = updates.follow(Order::Report).unwrap();
        assert_eq!(later.status.state, UpdateState::Waiting { to });
    }
}

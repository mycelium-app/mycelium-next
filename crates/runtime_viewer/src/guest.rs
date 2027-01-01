use std::future::{Future, pending};

use tokio::{
    net::{
        UnixStream,
        unix::{OwnedReadHalf, OwnedWriteHalf},
    },
    sync::{mpsc, watch},
};

use crate::{
    connection::{Nodes, NotOpened, keep_connected},
    phone::{App, tell_not_in_use, unused},
};

/// An app without a connection to the network of its own. It uses that of another app on
/// the same phone, which gives the streams to its [`Phone`](crate::Phone).
pub struct Guest<F> {
    /// How many need the network now, as in [`Signals`](crate::Signals).
    pub uses: watch::Receiver<usize>,
    /// The newest takes over from the one before.
    pub apps: mpsc::UnboundedReceiver<App>,
    /// Asks the other app for a stream. `None` if it cannot be reached.
    pub open: F,
}

impl<F, O> Guest<F>
where
    F: Fn() -> O + Sync,
    O: Future<Output = Option<UnixStream>> + Send,
{
    /// Connects while the app is used, and again whenever the connection is lost. Returns
    /// once nothing can send an app or a use any more. No stream is open then.
    pub async fn run(mut self) {
        let Some(mut app) = self.apps.recv().await else {
            return;
        };
        let streams = watch::Sender::new(0);

        loop {
            tokio::select! {
                biased;
                newer = self.apps.recv() => match newer {
                    Some(newer) => {
                        app = newer;
                        continue;
                    }
                    None => return,
                },
                used = self.uses.wait_for(|uses| *uses > 0) => {
                    if used.is_err() {
                        return;
                    }
                }
            }

            let over = unused(self.uses.clone(), streams.subscribe());
            tokio::pin!(over);
            let other = OtherApp(&self.open);

            loop {
                let served = async {
                    keep_connected(&other, &mut app.requests, &app.updates).await;
                    pending().await
                };

                tokio::select! {
                    newer = self.apps.recv() => match newer {
                        Some(newer) => app = newer,
                        None => return,
                    },
                    () = served => {}
                    () = &mut over => break,
                }
            }

            tell_not_in_use(&app);
        }
    }
}

struct OtherApp<'a, F>(&'a F);

impl<F, O> Nodes for OtherApp<'_, F>
where
    F: Fn() -> O + Sync,
    O: Future<Output = Option<UnixStream>> + Send,
{
    type Node = ();
    type Read = OwnedReadHalf;
    type Write = OwnedWriteHalf;

    fn nodes(&self) -> Vec<()> {
        vec![()]
    }

    async fn open(&self, (): &()) -> Result<(OwnedReadHalf, OwnedWriteHalf), NotOpened> {
        let stream = (self.0)().await.ok_or(NotOpened::NoNode)?;

        Ok(stream.into_split())
    }
}

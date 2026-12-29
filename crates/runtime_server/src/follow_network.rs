use runtime_protocol::command::FromServer;
use tokio::sync::{mpsc, watch};

use crate::network::{Gone, Network};

/// Tells one client whenever a list about the network may be different.
pub struct FollowingNetwork {
    to_client: mpsc::Sender<FromServer>,
    settings: watch::Receiver<()>,
    heard: watch::Receiver<()>,
    own: watch::Receiver<()>,
    links: watch::Receiver<Gone>,
}

impl FollowingNetwork {
    /// Every change after this call is told.
    pub fn begin(network: &Network, to_client: mpsc::Sender<FromServer>) -> Self {
        let settings = network.follow_settings();
        let heard = network.routing().follow();
        let own = network.routing().follow_own();
        let links = network.follow_links();
        Self {
            to_client,
            settings,
            heard,
            own,
            links,
        }
    }

    pub async fn run(mut self) {
        while self.changed().await {
            let sent = self.to_client.send(FromServer::NetworkChanged).await;
            if sent.is_err() {
                return;
            }
        }
    }

    /// `false` once nothing can change any more.
    async fn changed(&mut self) -> bool {
        let changed = tokio::select! {
            changed = self.settings.changed() => changed,
            changed = self.heard.changed() => changed,
            changed = self.own.changed() => changed,
            changed = self.links.changed() => changed,
        };
        changed.is_ok()
    }
}

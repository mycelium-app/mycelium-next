use std::{
    convert::Infallible,
    future::Future,
    sync::{Arc, OnceLock},
};

use rmcp::{
    RoleClient,
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::Transport,
};
use runtime_protocol::{app::ChannelId, id::AppId, mcp::FromMcp, raw::RawJson};
use tokio::sync::mpsc;

use crate::link::Link;

/// A channel to an app's server on this machine, which carries MCP. Closes when
/// it is dropped.
pub struct AppChannel {
    link: Arc<Link>,
    id: ChannelId,
    messages: mpsc::UnboundedReceiver<RawJson>,
    closed_because: Arc<OnceLock<String>>,
}

impl AppChannel {
    pub fn open(link: &Arc<Link>, app: &AppId) -> Self {
        let closed_because = Arc::default();
        let (id, messages) = link.open_channel(app.clone(), Arc::clone(&closed_because));
        Self {
            link: Arc::clone(link),
            id,
            messages,
            closed_because,
        }
    }

    /// Holds the reason once the other end closed the channel and gave one.
    pub fn closed_because(&self) -> Arc<OnceLock<String>> {
        Arc::clone(&self.closed_because)
    }
}

impl Transport<RoleClient> for AppChannel {
    type Error = Infallible;

    fn send(
        &mut self,
        message: TxJsonRpcMessage<RoleClient>,
    ) -> impl Future<Output = Result<(), Infallible>> + Send + 'static {
        if let Ok(message) = RawJson::of(&message) {
            self.link.send(FromMcp::ToApp {
                channel: self.id,
                message,
            });
        }

        std::future::ready(Ok(()))
    }

    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleClient>> {
        loop {
            let message = self.messages.recv().await?;
            if let Ok(message) = message.read() {
                return Some(message);
            }
        }
    }

    async fn close(&mut self) -> Result<(), Infallible> {
        self.link.close_channel(self.id);
        Ok(())
    }
}

impl Drop for AppChannel {
    fn drop(&mut self) {
        self.link.close_channel(self.id);
    }
}

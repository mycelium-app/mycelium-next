use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use reqwest::{StatusCode, Upgraded, header};
use runtime_protocol::mcp::Secret;
use serde::Deserialize;
use tokio::time::timeout;
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message, Utf8Bytes,
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Role, frame::coding::CloseCode},
    },
};

use crate::{
    Address, Problem,
    client::{accept, http, not_artefacts, unreachable},
};

const QUIET: Duration = Duration::from_secs(30);
/// The service closes with this when the connection was removed.
const REMOVED: u16 = 4401;
const TOLD: [&str; 9] = [
    "artefact",
    "page",
    "collection",
    "comments",
    "access",
    "groups",
    "connections",
    "requests",
    "stars",
];

/// Says when something changed. What was missed while it was closed is not
/// repeated.
pub struct Changes {
    address: Address,
    socket: WebSocketStream<Upgraded>,
}

#[derive(Deserialize)]
struct Change {
    #[serde(rename = "type")]
    kind: String,
}

impl Changes {
    pub(crate) async fn open(address: &Address, token: &Secret) -> Result<Self, Problem> {
        let key = generate_key();
        let request = http(address)?
            .get(address.at("/api/live"))
            .bearer_auth(token.expose())
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, &key);
        let answer = request.send().await.map_err(|_| unreachable(address))?;
        let answer = accept(address, answer).await?;
        let accepted = answer.headers().get(header::SEC_WEBSOCKET_ACCEPT);
        let is_accepted = accepted.is_some_and(|accepted| {
            accepted.as_bytes() == derive_accept_key(key.as_bytes()).as_bytes()
        });
        if answer.status() != StatusCode::SWITCHING_PROTOCOLS || !is_accepted {
            return Err(not_artefacts(address));
        }

        let stream = answer.upgrade().await.map_err(|_| unreachable(address))?;
        Ok(Self {
            address: address.clone(),
            socket: WebSocketStream::from_raw_socket(stream, Role::Client, None).await,
        })
    }

    /// Waits until something that this client can read has changed. After an error
    /// it has to be opened again.
    pub async fn next(&mut self) -> Result<(), Problem> {
        let mut is_waiting = false;
        loop {
            let Ok(heard) = timeout(QUIET, self.socket.next()).await else {
                let ping = Message::Ping(Vec::new().into());
                let sent = self.socket.send(ping).await;
                if is_waiting || sent.is_err() {
                    return Err(unreachable(&self.address));
                }

                is_waiting = true;
                continue;
            };
            is_waiting = false;
            match heard {
                Some(Ok(Message::Text(text))) if is_told(&text) => return Ok(()),
                Some(Ok(Message::Close(Some(frame)))) if frame.code == CloseCode::from(REMOVED) => {
                    return Err(Problem::SignedOut);
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => {
                    return Err(unreachable(&self.address));
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

fn is_told(text: &Utf8Bytes) -> bool {
    let change: Option<Change> = serde_json::from_str(text).ok();
    change.is_some_and(|change| TOLD.contains(&change.kind.as_str()))
}

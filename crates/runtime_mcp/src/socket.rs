//! Opens a WebSocket with a token.

use http::{HeaderValue, StatusCode, header};
use tokio_websockets::{ClientBuilder, Limits, WebSocketStream};
use url::Url;

use crate::address;

/// The close code with which a server ends the token that opened the socket.
pub const TOKEN_ENDED: u16 = 4401;
/// The key of the example in RFC 6455, and what a WebSocket server answers to it.
const SOCKET_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPTED_KEY: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

pub enum NotOpened {
    Lost,
    /// What the server answered in place of opening it.
    Answered(StatusCode),
}

/// `client` must speak HTTP/1.1, and must not follow a redirect to another origin.
pub async fn open(
    client: &reqwest::Client,
    address: &Url,
    bearer: HeaderValue,
    allow_private_addresses: bool,
    limits: Limits,
) -> Result<WebSocketStream<reqwest::Upgraded>, NotOpened> {
    let checked = address::check_as_written(address.as_str(), allow_private_addresses);
    checked.map_err(|_| NotOpened::Lost)?;
    let request = client
        .get(address.clone())
        .header(header::AUTHORIZATION, bearer)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, SOCKET_KEY);
    let answer = request.send().await.map_err(|_| NotOpened::Lost)?;
    if answer.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(NotOpened::Answered(answer.status()));
    }

    let accepted = answer.headers().get(header::SEC_WEBSOCKET_ACCEPT);
    let is_accepted = accepted.is_some_and(|key| key == ACCEPTED_KEY);
    if !is_accepted {
        return Err(NotOpened::Lost);
    }

    let stream = answer.upgrade().await.map_err(|_| NotOpened::Lost)?;
    Ok(ClientBuilder::new().limits(limits).take_over(stream))
}

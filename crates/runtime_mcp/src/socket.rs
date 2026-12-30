//! Opens a WebSocket with a token.

use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderValue, StatusCode, header};
use sha1::{Digest, Sha1};
use tokio_websockets::{ClientBuilder, Limits, WebSocketStream};
use url::Url;
use uuid::Uuid;

use crate::address;

/// The close code with which a server ends the token that opened the socket.
pub const TOKEN_ENDED: u16 = 4401;
/// What RFC 6455 has a server add to the key before it answers with the hash.
const ACCEPT_SUFFIX: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub enum NotOpened {
    Lost,
    /// What the server answered in place of opening it.
    Answered(StatusCode),
}

fn accepted(key: &str) -> String {
    STANDARD.encode(Sha1::digest(format!("{key}{ACCEPT_SUFFIX}")))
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
    let key = STANDARD.encode(Uuid::new_v4());
    let request = client
        .get(address.clone())
        .header(header::AUTHORIZATION, bearer)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_VERSION, "13")
        .header(header::SEC_WEBSOCKET_KEY, &key);
    let answer = request.send().await.map_err(|_| NotOpened::Lost)?;
    if answer.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(NotOpened::Answered(answer.status()));
    }

    let answered = answer.headers().get(header::SEC_WEBSOCKET_ACCEPT);
    let is_accepted = answered.is_some_and(|answered| answered == accepted(&key).as_str());
    if !is_accepted {
        return Err(NotOpened::Lost);
    }

    let stream = answer.upgrade().await.map_err(|_| NotOpened::Lost)?;
    Ok(ClientBuilder::new().limits(limits).take_over(stream))
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    use tokio_websockets::ServerBuilder;

    use super::*;

    async fn open_at(
        listener: &TcpListener,
    ) -> Result<WebSocketStream<reqwest::Upgraded>, NotOpened> {
        let address = format!("http://{}/live", listener.local_addr().unwrap());
        let client = reqwest::Client::builder().no_proxy().http1_only();
        open(
            &client.build().unwrap(),
            &address.parse().unwrap(),
            HeaderValue::from_static("Bearer synthetic"),
            true,
            Limits::default(),
        )
        .await
    }

    #[test]
    fn the_example_of_the_standard_is_accepted() {
        let answer = accepted("dGhlIHNhbXBsZSBub25jZQ==");

        assert_eq!(answer, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
    }

    #[tokio::test]
    async fn each_socket_opens_with_a_key_of_its_own() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut keys = Vec::new();
        for _ in 0..2 {
            let serving = async {
                let (stream, _) = listener.accept().await.unwrap();
                ServerBuilder::new().accept(stream).await.unwrap()
            };
            let ((request, _socket), opened) = tokio::join!(serving, open_at(&listener));
            assert!(opened.is_ok());
            keys.push(request.headers()[header::SEC_WEBSOCKET_KEY].clone());
        }

        assert_eq!(STANDARD.decode(&keys[0]).unwrap().len(), 16);
        assert_ne!(keys[0], keys[1]);
    }

    #[tokio::test]
    async fn an_answer_to_another_key_opens_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let serving = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = stream.read(&mut [0; 4096]).await.unwrap();
            let answer = "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
                Upgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n";
            stream.write_all(answer.as_bytes()).await.unwrap();
            stream
        };
        let (_stream, opened) = tokio::join!(serving, open_at(&listener));

        assert!(matches!(opened, Err(NotOpened::Lost)));
    }
}

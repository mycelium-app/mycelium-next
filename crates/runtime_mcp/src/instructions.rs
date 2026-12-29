use std::{future::Future, time::Duration};

use futures::StreamExt;
use http::{HeaderValue, StatusCode, header};
use runtime_protocol::mcp::{HttpServer, Instructions, NamedGroup};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    sync::watch,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_websockets::{ClientBuilder, WebSocketStream};
use url::Url;

use crate::address::{self, Audience};

const ANSWERING_LASTS: Duration = Duration::from_secs(15);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// For a server that never sent instructions: most MCP servers have none.
const LONGEST_RETRY_ELSEWHERE: Duration = Duration::from_secs(60 * 60);
/// Artefacts sends a ping far more often than this.
const LONGEST_SILENCE: Duration = Duration::from_secs(3 * 60);
const DISCONNECTED_BY_PERSON: u16 = 4401;
/// The key of the example in RFC 6455, and what a WebSocket server answers to it.
const SOCKET_KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";
const ACCEPTED_KEY: &str = "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=";

#[derive(Deserialize)]
struct Page {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    groups: Option<Vec<String>>,
    text: String,
}

#[derive(Deserialize)]
struct Snapshot {
    instructions: Vec<Page>,
}

impl From<Snapshot> for Instructions {
    fn from(snapshot: Snapshot) -> Self {
        let mut read = Self::default();
        let append = |text: &mut String, page: &str| {
            if !text.is_empty() {
                text.push_str("\n\n");
            }

            text.push_str(page);
        };
        let written = snapshot.instructions.into_iter();
        for page in written.filter(|page| !page.text.trim().is_empty()) {
            let Some(groups) = page.groups else {
                append(&mut read.for_all, &page.text);
                continue;
            };
            for group in groups.iter().filter_map(|group| group.parse().ok()) {
                append(read.groups.entry(group).or_default(), &page.text);
            }
        }

        read
    }
}

/// Why following a server's instructions ended for good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// A person disconnected Runtime there.
    Disconnected,
    /// The server has no instructions for this token.
    NotOffered,
}

enum Lost {
    ForGood(End),
    ForNow,
}

struct Source {
    groups_address: Url,
    socket_address: Url,
    bearer: HeaderValue,
    client: reqwest::Client,
    allow_private_addresses: bool,
}

/// Passes on each complete set of instructions, and tells the server the names
/// of all groups. Reconnects by itself until it returns.
///
/// `is_known` says that this server sent instructions before.
pub async fn follow(
    http: HttpServer,
    mut is_known: bool,
    mut groups: watch::Receiver<Vec<NamedGroup>>,
    pass_on: impl Fn(Instructions),
) -> End {
    let Some(source) = Source::of(&http) else {
        return End::NotOffered;
    };
    let mut retry = Retry(FIRST_RETRY);
    loop {
        let started = Instant::now();
        let lost = source.listen(&mut is_known, &mut groups, &pass_on).await;
        if let Lost::ForGood(end) = lost {
            return end;
        }

        sleep(retry.after(started.elapsed(), is_known)).await;
    }
}

/// How long to wait before the next attempt.
struct Retry(Duration);

impl Retry {
    fn after(&mut self, connected_for: Duration, is_known: bool) -> Duration {
        if connected_for > LONGEST_RETRY {
            self.0 = FIRST_RETRY;
        }

        let longest = if is_known {
            LONGEST_RETRY
        } else {
            LONGEST_RETRY_ELSEWHERE
        };
        let wait = longest.min(self.0);
        self.0 = wait * 2;
        wait
    }
}

impl Source {
    /// `None` if the server cannot have instructions.
    fn of(http: &HttpServer) -> Option<Self> {
        let token = http.token.as_ref()?;
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.expose())).ok()?;
        bearer.set_sensitive(true);
        let entered = Url::parse(http.address.expose()).ok()?;
        let allow_private_addresses = http.allow_private_addresses;
        let client =
            address::client_builder(&entered, allow_private_addresses, Audience::default())
                .http1_only()
                .build()
                .ok()?;

        Some(Self {
            groups_address: entered.join("/api/connected-app/groups").ok()?,
            socket_address: entered.join("/api/live/instructions").ok()?,
            bearer,
            client,
            allow_private_addresses,
        })
    }

    async fn listen(
        &self,
        is_known: &mut bool,
        groups: &mut watch::Receiver<Vec<NamedGroup>>,
        pass_on: &impl Fn(Instructions),
    ) -> Lost {
        let mut socket = match timeout(ANSWERING_LASTS, self.open_socket(*is_known)).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(lost)) => return lost,
            Err(_) => return Lost::ForNow,
        };

        let mut heard = Instant::now();
        let mut tell_groups_at = Some(Instant::now());
        let mut groups_retry = Retry(FIRST_RETRY);
        loop {
            tokio::select! {
                changed = groups.changed() => {
                    if changed.is_err() {
                        return Lost::ForNow;
                    }

                    groups_retry = Retry(FIRST_RETRY);
                    tell_groups_at = Some(Instant::now());
                }
                () = sleep_until(tell_groups_at.unwrap_or(heard)), if tell_groups_at.is_some() => {
                    let named = groups.borrow_and_update().clone();
                    let answer = self.replace_groups(&named).await;
                    if answer == Some(reqwest::StatusCode::UNAUTHORIZED) {
                        return refused(*is_known);
                    }

                    let is_told = answer.is_some_and(|status| status.is_success());
                    let wait = groups_retry.after(Duration::ZERO, true);
                    tell_groups_at = (!is_told).then(|| Instant::now() + wait);
                }
                message = timeout_at(heard + LONGEST_SILENCE, socket.next()) => {
                    let Ok(Some(Ok(message))) = message else {
                        return Lost::ForNow;
                    };
                    heard = Instant::now();
                    if let Some((code, _)) = message.as_close() {
                        return if u16::from(code) == DISCONNECTED_BY_PERSON {
                            Lost::ForGood(End::Disconnected)
                        } else {
                            Lost::ForNow
                        };
                    }

                    let Some(text) = message.as_text() else {
                        continue;
                    };
                    let Ok(snapshot) = serde_json::from_str::<Snapshot>(text) else {
                        return Lost::ForNow;
                    };
                    *is_known = true;
                    pass_on(snapshot.into());
                }
            }
        }
    }

    async fn open_socket(
        &self,
        is_known: bool,
    ) -> Result<WebSocketStream<reqwest::Upgraded>, Lost> {
        let address = self.socket_address.as_str();
        let checked = address::check(address, self.allow_private_addresses).await;
        checked.map_err(|_| Lost::ForNow)?;
        let request = self
            .client
            .get(self.socket_address.clone())
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::CONNECTION, "Upgrade")
            .header(header::UPGRADE, "websocket")
            .header(header::SEC_WEBSOCKET_VERSION, "13")
            .header(header::SEC_WEBSOCKET_KEY, SOCKET_KEY);
        let answer = request.send().await.map_err(|_| Lost::ForNow)?;
        if answer.status() == StatusCode::UNAUTHORIZED {
            return Err(refused(is_known));
        }

        let accepted = answer.headers().get(header::SEC_WEBSOCKET_ACCEPT);
        let is_accepted = accepted.is_some_and(|key| key == ACCEPTED_KEY);
        if answer.status() != StatusCode::SWITCHING_PROTOCOLS || !is_accepted {
            return Err(Lost::ForNow);
        }

        let stream = answer.upgrade().await.map_err(|_| Lost::ForNow)?;
        Ok(ClientBuilder::new().take_over(stream))
    }

    fn replace_groups(
        &self,
        groups: &[NamedGroup],
    ) -> impl Future<Output = Option<reqwest::StatusCode>> + use<> {
        let request = self
            .client
            .put(self.groups_address.clone())
            .header(header::AUTHORIZATION, self.bearer.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .body(json!({ "groups": groups }).to_string())
            .timeout(ANSWERING_LASTS);
        async move { request.send().await.ok().map(|answer| answer.status()) }
    }
}

/// The token does not count any more, or never did for instructions.
fn refused(is_known: bool) -> Lost {
    Lost::ForGood(if is_known {
        End::Disconnected
    } else {
        End::NotOffered
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use runtime_protocol::{id::GroupId, mcp::Secret};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    #[test]
    fn pages_of_one_group_are_joined_in_order_and_unknown_groups_left_out() {
        let [work, home] = [GroupId::generate(), GroupId::generate()];
        let snapshot = json!({ "instructions": [
            { "groups": null, "text": "Be brief.", "version": 1 },
            { "groups": [work.to_string(), home.to_string()], "text": "First." },
            { "groups": [work.to_string(), "g-other"], "text": "Second." },
            { "groups": [home.to_string()], "text": " \n" },
        ] });

        let snapshot: Snapshot = serde_json::from_value(snapshot).unwrap();
        let read = Instructions::from(snapshot);

        assert_eq!(read.for_all, "Be brief.");
        assert_eq!(read.groups[&work], "First.\n\nSecond.");
        assert_eq!(read.groups[&home], "First.");
        assert_eq!(read.groups.len(), 2);
    }

    #[test]
    fn a_server_with_instructions_is_never_left_alone_for_long() {
        let mut retry = Retry(FIRST_RETRY);
        let waits: Vec<_> = (0..20)
            .map(|_| retry.after(Duration::ZERO, false))
            .collect();
        assert_eq!(waits[..3], [1, 2, 4].map(Duration::from_secs));
        assert_eq!(waits[19], LONGEST_RETRY_ELSEWHERE);

        assert_eq!(retry.after(Duration::ZERO, true), LONGEST_RETRY);
        assert_eq!(retry.after(LONGEST_RETRY * 2, true), FIRST_RETRY);
    }

    #[tokio::test]
    async fn only_a_server_that_had_instructions_can_disconnect_runtime() {
        for (is_known, expected) in [(false, End::NotOffered), (true, End::Disconnected)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http = HttpServer {
                signing: None,
                address: Secret::new(format!("http://{}/mcp", listener.local_addr().unwrap())),
                allow_private_addresses: true,
                headers: BTreeMap::new(),
                token: Some(Secret::new("synthetic")),
                client: None,
                login: None,
            };
            let (_groups, current) = watch::channel(Vec::new());
            let refuse = async {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(stream.read_u8().await.unwrap());
                }

                let answer = b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n";
                stream.write_all(answer).await.unwrap();
                stream
            };

            let (end, _stream) = tokio::join!(follow(http, is_known, current, |_| ()), refuse);

            assert_eq!(end, expected);
        }
    }

    #[test]
    fn a_page_without_its_groups_is_not_taken_for_one_for_all() {
        let page = json!({ "instructions": [{ "text": "For one group only." }] });

        assert!(serde_json::from_value::<Snapshot>(page).is_err());
    }
}

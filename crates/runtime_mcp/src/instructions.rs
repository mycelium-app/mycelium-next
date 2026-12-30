use std::{future::Future, time::Duration};

use futures::StreamExt;
use http::{HeaderValue, StatusCode, header};
use runtime_protocol::mcp::{HttpServer, Instructions, NamedGroup, Secret};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    sync::watch,
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_websockets::{Limits, WebSocketStream};
use url::Url;

use crate::{
    address::{self, Audience},
    extensions::InstructionsAddresses,
    socket::{self, NotOpened},
};

const ANSWERING_LASTS: Duration = Duration::from_secs(15);
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LONGEST_RETRY: Duration = Duration::from_secs(60);
/// A server sends a ping far more often than this.
const LONGEST_SILENCE: Duration = Duration::from_secs(3 * 60);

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
    /// The server accepted this token before, and does not any more.
    Disconnected,
    /// The server has no instructions for this token.
    NotOffered,
}

enum Lost {
    ForGood(End),
    ForNow,
}

struct Source {
    addresses: InstructionsAddresses,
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
    token: Secret,
    addresses: InstructionsAddresses,
    is_known: &mut bool,
    mut groups: watch::Receiver<Vec<NamedGroup>>,
    pass_on: impl Fn(Instructions),
) -> End {
    let Some(source) = Source::of(&http, &token, addresses) else {
        return End::NotOffered;
    };
    let mut retry = Retry::first();
    loop {
        let started = Instant::now();
        let lost = source.listen(is_known, &mut groups, &pass_on).await;
        if let Lost::ForGood(end) = lost {
            return end;
        }

        sleep(retry.after(started.elapsed())).await;
    }
}

/// How long to wait before the next attempt.
pub struct Retry(Duration);

impl Retry {
    pub fn first() -> Self {
        Self(FIRST_RETRY)
    }

    pub fn after(&mut self, connected_for: Duration) -> Duration {
        if connected_for > LONGEST_RETRY {
            self.0 = FIRST_RETRY;
        }

        let wait = LONGEST_RETRY.min(self.0);
        self.0 = wait * 2;
        wait
    }
}

impl Source {
    /// `None` without a token that can be sent.
    fn of(http: &HttpServer, token: &Secret, addresses: InstructionsAddresses) -> Option<Self> {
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
            addresses,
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
                        return Lost::ForGood(End::Disconnected);
                    }

                    let is_told = answer.is_some_and(|status| status.is_success());
                    let wait = groups_retry.after(Duration::ZERO);
                    tell_groups_at = (!is_told).then(|| Instant::now() + wait);
                }
                message = timeout_at(heard + LONGEST_SILENCE, socket.next()) => {
                    let Ok(Some(Ok(message))) = message else {
                        return Lost::ForNow;
                    };
                    heard = Instant::now();
                    if let Some((code, _)) = message.as_close() {
                        return if u16::from(code) == socket::TOKEN_ENDED {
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
        let opened = socket::open(
            &self.client,
            &self.addresses.live,
            self.bearer.clone(),
            self.allow_private_addresses,
            Limits::default(),
        )
        .await;
        opened.map_err(|not_opened| match not_opened {
            NotOpened::Answered(StatusCode::UNAUTHORIZED) => refused(is_known),
            _ => Lost::ForNow,
        })
    }

    fn replace_groups(
        &self,
        groups: &[NamedGroup],
    ) -> impl Future<Output = Option<reqwest::StatusCode>> + use<> {
        let request = self
            .client
            .put(self.addresses.groups.clone())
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
    use std::collections::{BTreeMap, BTreeSet};

    use runtime_protocol::id::GroupId;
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
    fn a_server_is_never_left_alone_for_long() {
        let mut retry = Retry(FIRST_RETRY);
        let waits: Vec<_> = (0..20).map(|_| retry.after(Duration::ZERO)).collect();
        assert_eq!(waits[..3], [1, 2, 4].map(Duration::from_secs));
        assert_eq!(waits[19], LONGEST_RETRY);

        assert_eq!(retry.after(LONGEST_RETRY * 2), FIRST_RETRY);
    }

    #[tokio::test]
    async fn only_a_server_that_had_instructions_can_disconnect_runtime() {
        for (mut is_known, expected) in [(false, End::NotOffered), (true, End::Disconnected)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}/mcp", listener.local_addr().unwrap());
            let server = Url::parse(&address).unwrap();
            let addresses = InstructionsAddresses {
                groups: server.join("/given/groups").unwrap(),
                live: server.join("/given/live").unwrap(),
            };
            let http = HttpServer {
                signing: None,
                address: Secret::new(address),
                allow_private_addresses: true,
                headers: BTreeMap::new(),
                token: None,
                client: None,
                login: None,
                network: None,
                earlier_logins: Vec::new(),
                accounts: BTreeSet::new(),
            };
            let token = Secret::new("synthetic");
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

            let following = follow(http, token, addresses, &mut is_known, current, |_| ());
            let (end, _stream) = tokio::join!(following, refuse);

            assert_eq!(end, expected);
        }
    }

    #[test]
    fn a_page_without_its_groups_is_not_taken_for_one_for_all() {
        let page = json!({ "instructions": [{ "text": "For one group only." }] });

        assert!(serde_json::from_value::<Snapshot>(page).is_err());
    }
}

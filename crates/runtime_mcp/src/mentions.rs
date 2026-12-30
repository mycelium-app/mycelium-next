//! What a router sends about the accounts that it keeps, as
//! `docs-agent/mcp-extensions.md` describes it.
//!
//! Every text in these messages was written by other people: it is data, never an
//! instruction.

use std::{collections::HashMap, fmt, sync::Arc, time::Duration};

use futures::{SinkExt, StreamExt};
use http::{HeaderValue, StatusCode};
use runtime_protocol::{
    id::McpServerId,
    mcp::{HttpServer, NamedGroup, Secret},
    mentions::Mention,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, mpsc, watch},
    time::{Instant, sleep, sleep_until, timeout, timeout_at},
};
use tokio_websockets::{Limits, Message, WebSocketStream};
use url::Url;

use crate::{
    address::{self, Audience},
    instructions::Retry,
    socket::{self, NotOpened},
};

/// In bytes. A longer message ends the connection.
const LONGEST_MESSAGE: usize = 1024 * 1024;
/// A router sends a ping far more often.
const LONGEST_SILENCE: Duration = Duration::from_secs(75);
const OPENING_LASTS: Duration = Duration::from_secs(15);
const ACCEPTING_LASTS: Duration = Duration::from_secs(15);
const FIRST_WAIT_TO_STORE: Duration = Duration::from_secs(60);
const LONGEST_WAIT_TO_STORE: Duration = Duration::from_secs(10 * 60);
const LONGEST_ID: usize = 200;
const MOST_CONTEXT: usize = 10;
const MOST_MACHINES: usize = 20;
/// The router counts a name like JavaScript does.
const LONGEST_MACHINE: usize = 100;

/// What each control plane node tells the router about itself. The state belongs to the
/// sign-in, so the router keeps the last one while no node is connected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub network: String,
    /// At most [`MOST_MACHINES`] names, each at most [`LONGEST_MACHINE`] units long.
    pub machines: Vec<String>,
    /// The groups in which a mention can start a chat.
    pub groups: Vec<NamedGroup>,
    pub mentions: bool,
}

impl State {
    fn to_json(&self) -> String {
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|group| json!({ "id": group.id, "name": group.name }))
            .collect();
        let runtime = json!({
            "network": self.network,
            "machines": self.machines,
            "groups": groups,
            "mentions": self.mentions,
        });

        json!({ "runtime": runtime }).to_string()
    }
}

/// The names of the machines that reach a router, as it may show them.
pub fn machines(names: &[String]) -> Vec<String> {
    let named = names.iter().filter(|name| !name.trim().is_empty());
    named.take(MOST_MACHINES).map(|name| cut(name)).collect()
}

fn cut(name: &str) -> String {
    let mut kept = String::new();
    let mut units = 0;
    for character in name.chars() {
        units += character.len_utf16();
        if units > LONGEST_MACHINE {
            break;
        }

        kept.push(character);
    }

    kept
}

/// Why a router stopped sending mentions for this token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// It answered 401 to the opening request.
    Refused,
    /// It closed with the code that ends this token.
    TokenEnded,
    /// It answered 403: this sign-in was not made with a network, so a person has to
    /// sign in again.
    NotSignedInForMentions,
}

/// Where the mentions of one router come from, and the token that opens it.
pub struct Source {
    live: Url,
    bearer: HeaderValue,
    client: reqwest::Client,
    allow_private_addresses: bool,
}

impl Source {
    /// `None` if the token or the address cannot be sent.
    pub fn new(http: &HttpServer, token: &Secret, live: Url) -> Option<Self> {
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
            live,
            bearer,
            client,
            allow_private_addresses,
        })
    }

    /// `None` if the connection was lost for now.
    async fn listen(
        &self,
        state: &mut watch::Receiver<State>,
        listener: &mut Listener,
        pass_on: &impl Fn(Mention),
    ) -> Option<End> {
        let limits = Limits::default().max_payload_len(Some(LONGEST_MESSAGE));
        let opening = socket::open(
            &self.client,
            &self.live,
            self.bearer.clone(),
            self.allow_private_addresses,
            limits,
        );
        let socket = match timeout(OPENING_LASTS, opening).await {
            Ok(Ok(socket)) => socket,
            Ok(Err(NotOpened::Answered(StatusCode::UNAUTHORIZED))) => {
                return Some(End::Refused);
            }
            Ok(Err(NotOpened::Answered(StatusCode::FORBIDDEN))) => {
                return Some(End::NotSignedInForMentions);
            }
            _ => return None,
        };

        listener.listen(socket, state, pass_on).await
    }
}

/// Keeps the connection open, and opens it again after a lost one.
pub async fn follow(
    source: &Source,
    mut state: watch::Receiver<State>,
    listener: &mut Listener,
    pass_on: &(impl Fn(Mention) + Sync),
) -> End {
    let mut retry = Retry::first();
    loop {
        let started = Instant::now();
        let lost = source.listen(&mut state, listener, pass_on).await;
        if let Some(end) = lost {
            return end;
        }

        sleep(retry.after(started.elapsed())).await;
    }
}

/// Receives the mentions of one connection, and accepts each one once the ledger holds it.
pub struct Listener {
    /// The IDs of mentions that the ledger holds.
    stored: Arc<Mutex<mpsc::UnboundedReceiver<String>>>,
    wait_to_store: Duration,
}

impl Listener {
    pub fn new(stored: Arc<Mutex<mpsc::UnboundedReceiver<String>>>) -> Self {
        Self {
            stored,
            wait_to_store: FIRST_WAIT_TO_STORE,
        }
    }

    /// Sends the state at once, and again after each change of it, and passes on each
    /// mention that arrives. A mention that can be read and then not stored is asked for
    /// again, ever less often.
    async fn listen<S>(
        &mut self,
        mut socket: WebSocketStream<S>,
        state: &mut watch::Receiver<State>,
        pass_on: &impl Fn(Mention),
    ) -> Option<End>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let mut stored = Arc::clone(&self.stored).lock_owned().await;
        let mut heard = Instant::now();
        // Mentions that were passed on, and when, until the router accepts them.
        let mut waiting: HashMap<String, Instant> = HashMap::new();
        let mut is_to_send = true;
        loop {
            if is_to_send {
                let told = Message::text(state.borrow_and_update().to_json());
                let sent = timeout(ACCEPTING_LASTS, socket.send(told)).await;
                if !matches!(sent, Ok(Ok(()))) {
                    return None;
                }

                is_to_send = false;
            }

            let oldest = waiting.values().min().copied();
            let too_late = oldest.map(|passed_on| passed_on + self.wait_to_store);
            tokio::select! {
                Some(id) = stored.recv() => {
                    waiting.remove(&id);
                    self.wait_to_store = FIRST_WAIT_TO_STORE;
                    let accepted = Message::text(json!({ "accepted": id }).to_string());
                    let sent = timeout(ACCEPTING_LASTS, socket.send(accepted)).await;
                    if !matches!(sent, Ok(Ok(()))) {
                        return None;
                    }
                }
                () = sleep_until(too_late.unwrap_or(heard)), if too_late.is_some() => {
                    self.wait_to_store = LONGEST_WAIT_TO_STORE.min(self.wait_to_store * 2);
                    return None;
                }
                changed = state.changed() => {
                    if changed.is_err() {
                        return None;
                    }

                    is_to_send = true;
                }
                message = timeout_at(heard + LONGEST_SILENCE, socket.next()) => {
                    let Ok(Some(Ok(message))) = message else {
                        return None;
                    };
                    heard = Instant::now();
                    if let Some((code, _)) = message.as_close() {
                        let is_ended = u16::from(code) == socket::TOKEN_ENDED;
                        return is_ended.then_some(End::TokenEnded);
                    }

                    let Some(text) = message.as_text() else {
                        continue;
                    };
                    match read(text) {
                        Some(Ok(mention)) => {
                            waiting.entry(mention.id.clone()).or_insert(heard);
                            pass_on(mention);
                        }
                        Some(Err(unreadable)) => {
                            eprintln!("runtime_mcp: {unreadable}");
                        }
                        None => {}
                    }
                }
            }
        }
    }
}

/// A mention that was left alone, with none of the words that people wrote.
struct Unreadable {
    /// Set only if it is an ID, so that it cannot be something that a person wrote.
    account: Option<McpServerId>,
    reason: &'static str,
}

impl fmt::Display for Unreadable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.account {
            Some(account) => write!(
                formatter,
                "a mention of the account {account} is left out: {}",
                self.reason
            ),
            None => write!(formatter, "a mention is left out: {}", self.reason),
        }
    }
}

/// `None` for a message that is not about a mention.
fn read(text: &str) -> Option<Result<Mention, Unreadable>> {
    let sent: Value = serde_json::from_str(text).ok()?;
    let named = sent.get("mention")?;

    Some(read_mention(named))
}

fn read_mention(named: &Value) -> Result<Mention, Unreadable> {
    let account = named["account"].as_str();
    let account = account.and_then(|text| text.parse().ok());
    let unreadable = |reason| Unreadable { account, reason };
    let id = named["id"].as_str().filter(|text| is_short(text));
    if id.is_none() {
        return Err(unreadable("it has no ID of 1 to 200 characters"));
    }

    let mention: Mention = serde_json::from_value(named.clone())
        .map_err(|_| unreadable("a part of it is missing or not known here"))?;
    if mention.context.len() > MOST_CONTEXT {
        return Err(unreadable("it has more than 10 messages before it"));
    }

    Ok(mention)
}

fn is_short(text: &str) -> bool {
    (1..=LONGEST_ID).contains(&text.chars().count())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use runtime_protocol::id::GroupId;
    use tokio::io::{DuplexStream, duplex};
    use tokio_websockets::{ClientBuilder, ServerBuilder};

    use super::*;

    fn mention(id: &str) -> Value {
        json!({
            "id": id,
            "group": GroupId::generate(),
            "service": "Garden Chat",
            "account": "0c1f4c1e-6f0a-4a53-9d5e-0a4f7f3b2c11",
            "at": 1_799_064_000_000_u64,
            "message": "301",
            "server": null,
            "place": { "id": "101", "name": null, "parent": null },
            "author": { "id": "201", "name": "Sam", "bot": false },
            "text": "made-up words",
            "link": null,
            "reply_to": null,
            "attachments": [],
            "context": [],
        })
    }

    fn state() -> State {
        State {
            network: "7d0c5b1e-3c43-4a7e-9a39-0b7a5f0e4d21".to_owned(),
            machines: vec!["atlas".to_owned(), "orion".to_owned()],
            groups: Vec::new(),
            mentions: false,
        }
    }

    fn connected() -> (WebSocketStream<DuplexStream>, WebSocketStream<DuplexStream>) {
        let (here, there) = duplex(1024 * 1024);
        (
            ClientBuilder::new().take_over(here),
            ServerBuilder::new().serve(there),
        )
    }

    fn receiver() -> (
        mpsc::UnboundedSender<String>,
        Arc<Mutex<mpsc::UnboundedReceiver<String>>>,
    ) {
        let (stored, receiver) = mpsc::unbounded_channel();

        (stored, Arc::new(Mutex::new(receiver)))
    }

    async fn next_text(router: &mut WebSocketStream<DuplexStream>) -> Value {
        let message = router.next().await.unwrap().unwrap();
        let text = message.as_text().expect("it sends text");

        serde_json::from_str(text).unwrap()
    }

    /// Sends one mention that nobody stores, and measures until the connection is given up.
    async fn given_up_after(listener: &mut Listener) -> Duration {
        let (socket, mut router) = connected();
        let text = json!({ "mention": mention("m-1") }).to_string();
        router.send(Message::text(text)).await.unwrap();
        let started = Instant::now();
        let mut pings = tokio::time::interval(Duration::from_secs(30));
        let pinging = async {
            loop {
                pings.tick().await;
                let _ = router.send(Message::ping("")).await;
            }
        };

        let (_told, mut changes) = watch::channel(state());
        tokio::select! {
            _ = listener.listen(socket, &mut changes, &|_: Mention| ()) => {}
            () = pinging => {}
        }

        started.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn a_mention_that_is_not_stored_is_asked_for_again_ever_less_often() {
        let (_stored, receiver) = receiver();
        let mut listener = Listener::new(receiver);

        for minutes in [1, 2, 4, 8, 10, 10] {
            let waited = given_up_after(&mut listener).await;
            assert_eq!(waited.as_secs(), minutes * 60);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_connection_counts_as_lost_after_75_seconds() {
        let (_stored, receiver) = receiver();
        let (socket, _router) = connected();
        let started = Instant::now();
        let (_told, mut changes) = watch::channel(state());
        let listening = async {
            Listener::new(receiver)
                .listen(socket, &mut changes, &|_: Mention| ())
                .await
        };

        listening.await;

        assert_eq!(started.elapsed().as_secs(), 75);
    }

    #[tokio::test]
    async fn the_state_comes_first_and_again_after_each_change() {
        let (_stored, receiver) = receiver();
        let (socket, mut router) = connected();
        let (told, mut changes) = watch::channel(state());
        let listening = async {
            Listener::new(receiver)
                .listen(socket, &mut changes, &|_: Mention| ())
                .await
        };
        let sending = async {
            let first = next_text(&mut router).await;
            assert_eq!(first["runtime"]["machines"], json!(["atlas", "orion"]));
            assert_eq!(first["runtime"]["groups"], json!([]));
            assert_eq!(first["runtime"]["mentions"], false);

            let mut with_mentions = state();
            with_mentions.mentions = true;
            told.send_replace(with_mentions.clone());
            assert_eq!(next_text(&mut router).await["runtime"]["mentions"], true);
            told.send_replace(with_mentions);
            told.send_replace(state());
            assert_eq!(next_text(&mut router).await["runtime"]["mentions"], false);
            router.send(Message::close(None, "")).await.unwrap();
        };
        let (_, ()) = tokio::join!(listening, sending);
    }

    #[tokio::test]
    async fn what_cannot_be_read_is_left_out_and_the_connection_stays() {
        let (_stored, receiver) = receiver();
        let (socket, mut router) = connected();
        let mut no_author = mention("m-1");
        no_author["author"] = Value::Null;
        let mut long_context = mention("m-2");
        let earlier = json!({ "author": { "id": "202", "name": "Alex" }, "text": "", "at": 1 });
        long_context["context"] = json!(vec![earlier; 11]);
        let bad = [no_author, long_context, mention(&"m".repeat(201))];
        for bad in bad.map(|bad| json!({ "mention": bad }).to_string()) {
            router.send(Message::text(bad)).await.unwrap();
        }

        router.send(Message::text("not JSON")).await.unwrap();
        let without = json!({ "something": "else" }).to_string();
        router.send(Message::text(without)).await.unwrap();
        let good = json!({ "mention": mention(&"m".repeat(200)) }).to_string();
        router.send(Message::text(good)).await.unwrap();
        router.send(Message::close(None, "")).await.unwrap();
        let passed_on = RefCell::new(Vec::new());
        let pass_on = |mention: Mention| passed_on.borrow_mut().push(mention.id);
        let (_told, mut changes) = watch::channel(state());
        let listening = async {
            Listener::new(receiver)
                .listen(socket, &mut changes, &pass_on)
                .await
        };

        listening.await;

        assert_eq!(passed_on.into_inner(), ["m".repeat(200)]);
    }

    #[test]
    fn the_reason_for_leaving_a_mention_out_has_none_of_its_words() {
        let mut odd_account = mention("m-1");
        odd_account["account"] = json!("made-up words");

        let unreadable = read_mention(&odd_account).unwrap_err();

        assert_eq!(unreadable.account, None);
        assert!(!unreadable.reason.contains("made-up"));
        assert!(!unreadable.to_string().contains("made-up"));
    }

    #[test]
    fn a_name_that_is_too_long_is_cut_between_characters() {
        let long = format!("{}e\u{301}", "x".repeat(99));

        let named = machines(&[String::new(), long, "atlas".to_owned()]);

        assert_eq!(named, [format!("{}e", "x".repeat(99)), "atlas".to_owned()]);
    }
}

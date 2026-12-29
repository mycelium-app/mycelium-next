//! The last stop before the network. `nono` sends every connection here,
//! because it cannot tell where a name leads or ask about a site itself.

use std::{
    collections::HashMap,
    io::{self, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, bail};
use rustix::process::Signal;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixListener, UnixStream, lookup_host},
    sync::watch,
    time::{sleep, timeout},
};

use crate::{
    address::{Place, place, plain},
    commands::Commands,
    question::{Question, ask},
    sites::{Sites, Verdict},
    start::end_with,
};

/// No policy opens these ports to an agent, so an agent cannot use a filter
/// directly, its own or another chat's. It gets the one port for its commands.
pub const PORTS: std::ops::RangeInclusive<u16> = 61000..=65535;

const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const PAUSE_AFTER_ERROR: Duration = Duration::from_millis(100);

#[derive(Debug, Serialize, Deserialize)]
pub struct FilterSettings {
    pub sites: Sites,
    pub local_network: bool,
    pub approvals: PathBuf,
    /// Where `nono` asks about requests made with a login.
    pub login_questions: PathBuf,
    /// `None` if no command has a rule.
    pub commands: Option<Commands>,
    pub parent: u32,
}

/// What the filter prints once it listens.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Ports {
    pub sites: u16,
    pub commands: Option<u16>,
}

type PendingAnswer = watch::Receiver<Option<bool>>;

struct Filter {
    settings: FilterSettings,
    /// Several connections to one site at once are one question.
    asked: Mutex<HashMap<(String, u16), PendingAnswer>>,
}

/// Runs until the process that started it ends, and prints its port when ready.
pub fn run(settings: FilterSettings) -> anyhow::Result<()> {
    if !end_with(settings.parent, Signal::KILL)? {
        bail!("the sandbox ended before its filter started");
    }

    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?
        .block_on(serve(settings))
}

async fn serve(settings: FilterSettings) -> anyhow::Result<()> {
    let connections = listen().await?;
    let login_questions = UnixListener::bind(&settings.login_questions)?;
    let port = connections.local_addr()?.port();
    let calls = match &settings.commands {
        Some(_) => Some(listen().await?),
        None => None,
    };
    let calls_port = match &calls {
        Some(calls) => Some(calls.local_addr()?.port()),
        None => None,
    };
    let mut output = io::stdout();
    serde_json::to_writer(
        &output,
        &Ports {
            sites: port,
            commands: calls_port,
        },
    )?;
    writeln!(output)?;
    output.flush()?;

    let filter = Arc::new(Filter {
        settings,
        asked: Mutex::default(),
    });
    loop {
        let filter = Arc::clone(&filter);
        tokio::select! {
            accepted = connections.accept() => {
                let Some(stream) = taken(accepted).await else { continue };
                tokio::spawn(async move { report(filter.connect(stream).await) });
            }
            accepted = login_questions.accept() => {
                let Some(stream) = taken(accepted).await else { continue };
                tokio::spawn(async move { report(filter.login_question(stream).await) });
            }
            accepted = accept(calls.as_ref()) => {
                let Some(stream) = taken(accepted).await else { continue };
                tokio::spawn(async move {
                    if let Some(commands) = &filter.settings.commands {
                        report(commands.answer(stream).await);
                    }
                });
            }
        }
    }
}

/// Waits for ever if nothing listens.
async fn accept(listener: Option<&TcpListener>) -> io::Result<(TcpStream, SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// Too many open files must not end the filter, and with it the chat's network.
async fn taken<S, A>(accepted: io::Result<(S, A)>) -> Option<S> {
    match accepted {
        Ok((stream, _)) => Some(stream),
        Err(error) => {
            eprintln!("runtime_sandbox: {error}");
            sleep(PAUSE_AFTER_ERROR).await;
            None
        }
    }
}

fn report(result: anyhow::Result<()>) {
    if let Err(error) = result {
        eprintln!("runtime_sandbox: {error:#}");
    }
}

async fn listen() -> anyhow::Result<TcpListener> {
    let size = u32::from(PORTS.end() - PORTS.start()) + 1;
    let offset = std::process::id() % size;
    for step in 0..size {
        let port = PORTS.start() + u16::try_from((offset + step) % size)?;
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok(listener);
        }
    }

    bail!("no port from {} to {} is free", PORTS.start(), PORTS.end())
}

impl Filter {
    async fn connect(&self, mut client: TcpStream) -> anyhow::Result<()> {
        let head = read_head(&mut client).await?;
        let (host, port) = parse_connect(&head.bytes)?;
        let addresses = tokio::select! {
            addresses = self.addresses(&host, port) => addresses,
            () = hung_up(&client) => return Ok(()),
        };
        let Some(addresses) = addresses else {
            client
                .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        };

        let Some(mut site) = connect_to(&addresses).await else {
            client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .await?;
            return Ok(());
        };

        client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
        site.write_all(&head.rest).await?;
        // Either side hanging up is how a connection normally ends.
        let _ = copy_bidirectional(&mut client, &mut site).await;

        Ok(())
    }

    /// Where a connection to `host` may go, or `None` if it may not be made.
    async fn addresses(&self, host: &str, port: u16) -> Option<Vec<SocketAddr>> {
        let verdict = self.settings.sites.verdict(host, port);
        let literal = host.parse::<IpAddr>().ok();
        let is_local = literal.is_some_and(|address| place(address) != Place::Internet);
        let closed = verdict == Verdict::Deny && !self.settings.local_network;
        // The rules of `nono` do not recognise a name that ends in a dot.
        if verdict == Verdict::Never || closed || host.ends_with('.') {
            return None;
        }

        if verdict == Verdict::Ask && !is_local && !self.ask_about(host, port).await {
            return None;
        }

        let found: Vec<SocketAddr> = match literal {
            Some(address) => vec![SocketAddr::new(address, port)],
            None => lookup_host((host, port)).await.ok()?.collect(),
        };
        let is_closed = |found: &SocketAddr| {
            let address = plain(found.ip()).to_string();
            address != host && self.settings.sites.limits(&address)
        };
        if found.iter().any(is_closed) {
            return None;
        }

        let allowed: Vec<SocketAddr> = found
            .into_iter()
            .filter(|address| match place(address.ip()) {
                Place::Loopback => false,
                Place::LocalNetwork => self.settings.local_network,
                Place::Internet => verdict != Verdict::Deny,
            })
            .collect();

        (!allowed.is_empty()).then_some(allowed)
    }

    async fn ask_about(&self, host: &str, port: u16) -> bool {
        let key = (host.to_owned(), port);
        let sender = loop {
            let mut answer = {
                let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
                match asked.get(&key) {
                    Some(answer) if answer.has_changed().is_ok() => answer.clone(),
                    _ => {
                        let (sender, answer) = watch::channel(None);
                        asked.insert(key.clone(), answer);
                        break sender;
                    }
                }
            };

            // Fails if the connection that asked is gone. Then this one asks.
            if let Ok(answer) = answer.wait_for(Option::is_some).await {
                return *answer == Some(true);
            }
        };

        let question = Question::Site {
            host: host.to_owned(),
            port,
        };
        let allowed = ask(&self.settings.approvals, &question).await;
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
        sender.send_replace(Some(allowed));

        allowed
    }

    async fn login_question(&self, mut stream: UnixStream) -> anyhow::Result<()> {
        let head = read_head(&mut stream).await?;
        let mut body = head.rest;
        let length = content_length(&head.bytes)?;
        if length > MAX_BODY {
            bail!("nono asked a question that is too long");
        }

        while body.len() < length {
            if stream.read_buf(&mut body).await? == 0 {
                bail!("nono hung up halfway through a question");
            }
        }

        let allowed = match serde_json::from_slice(&body) {
            Ok(NonoQuestion {
                request: NonoRequest::Endpoint(request),
            }) => {
                let question = request.into();
                tokio::select! {
                    allowed = ask(&self.settings.approvals, &question) => allowed,
                    _ = stream.read_u8() => return Ok(()),
                }
            }
            Err(error) => {
                eprintln!("runtime_sandbox: refused a question from nono: {error}");
                false
            }
        };
        let decision = if allowed { "granted" } else { "denied" };
        let answer = format!(r#"{{"decision":"{decision}","reason":"not approved"}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
            answer.len(),
        );
        stream.write_all(response.as_bytes()).await?;

        Ok(())
    }
}

#[derive(Deserialize)]
struct NonoQuestion {
    request: NonoRequest,
}

#[derive(Deserialize)]
#[serde(tag = "capability_type", rename_all = "snake_case")]
enum NonoRequest {
    Endpoint(NonoLoginRequest),
}

#[derive(Deserialize)]
struct NonoLoginRequest {
    route_id: String,
    upstream: String,
    method: String,
    path: String,
}

impl From<NonoLoginRequest> for Question {
    fn from(request: NonoLoginRequest) -> Self {
        Self::Login {
            command: request.route_id,
            method: request.method,
            address: request.upstream,
            path: request.path,
        }
    }
}

async fn hung_up(client: &TcpStream) {
    if matches!(client.peek(&mut [0]).await, Ok(1)) {
        std::future::pending::<()>().await;
    }
}

struct Head {
    bytes: Vec<u8>,
    /// What arrived after it.
    rest: Vec<u8>,
}

async fn read_head(stream: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<Head> {
    let mut bytes = Vec::new();
    loop {
        if let Some(end) = bytes.windows(4).position(|four| four == b"\r\n\r\n") {
            let rest = bytes.split_off(end + 4);
            return Ok(Head { bytes, rest });
        }

        if bytes.len() > MAX_HEAD {
            bail!("a request header is too long");
        }

        if stream.read_buf(&mut bytes).await? == 0 {
            bail!("a request ended before its header did");
        }
    }
}

fn parse_connect(head: &[u8]) -> anyhow::Result<(String, u16)> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(head)?;
    if request.method != Some("CONNECT") {
        bail!("nono sent something other than CONNECT");
    }

    let target = request.path.context("CONNECT names no site")?;
    let (host, port) = target.rsplit_once(':').context("CONNECT names no port")?;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let host = host.to_ascii_lowercase();

    Ok((host, port.parse()?))
}

fn content_length(head: &[u8]) -> anyhow::Result<usize> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(head)?;
    let length = request
        .headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("content-length"))
        .context("nono asked a question without a length")?;

    Ok(std::str::from_utf8(length.value)?.trim().parse()?)
}

async fn connect_to(addresses: &[SocketAddr]) -> Option<TcpStream> {
    for address in addresses {
        if let Ok(Ok(stream)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            return Some(stream);
        }
    }

    None
}

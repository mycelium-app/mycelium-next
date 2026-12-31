//! The connection that an agent's Git opens for one command.

use std::{convert::Infallible, future::pending, io, net::SocketAddr, sync::Arc, time::Duration};

use base64::{Engine, prelude::BASE64_STANDARD};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::Watcher,
};
use reqwest::Url;
use runtime_proxy::messages::git::Session;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::{interval, timeout},
};
use tokio_io_timeout::TimeoutStream;
use tokio_rustls::TlsAcceptor;

use super::{
    authority,
    files::new_session,
    request::{self, Allowed, Source},
};
use crate::{STALLED_TIME, request::Proxy};

const LARGEST_HEAD: usize = 16 * 1024;
const OPENING_TIME: Duration = Duration::from_secs(30);
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// Git can work for long between two requests of a command. One that never goes on must
/// not keep this program running.
const NEXT_REQUEST_TIME: Duration = Duration::from_secs(60 * 60);

/// The Git command at the other end of a connection.
pub struct Agent {
    pub pass: String,
    pub session: Session,
    pub server: Url,
    pub allowed: Allowed,
    /// Git's end of it.
    connection: String,
}

impl Agent {
    /// Ends once Git has gone. While a person is asked, nothing reads what Git sent, and then
    /// only the system's list of connections shows that it has. Without that list this
    /// never ends.
    pub async fn leaves(&self) {
        let mut looks = interval(LOOK_AGAIN);
        loop {
            looks.tick().await;
            let Ok(connections) = tokio::fs::read_to_string("/proc/net/tcp").await else {
                return pending().await;
            };
            if !connections.contains(&self.connection) {
                return;
            }
        }
    }
}

/// How the system lists an open connection from `from` to `to`.
fn listed(from: SocketAddr, to: SocketAddr) -> Option<String> {
    let (SocketAddr::V4(from), SocketAddr::V4(to)) = (from, to) else {
        return None;
    };
    let [from, to] = [from, to].map(|address| {
        let host = u32::from_ne_bytes(address.ip().octets());

        format!("{host:08X}:{:04X}", address.port())
    });

    Some(format!("{from} {to} 01 "))
}

/// Whether an agent wants a tunnel rather than a reply. `None` if it says nothing.
pub async fn is_wanted(stream: &TcpStream) -> Option<bool> {
    let mut first = [0];
    let read = timeout(OPENING_TIME, stream.peek(&mut first)).await;

    matches!(read, Ok(Ok(1))).then_some(first == *b"C")
}

pub async fn open(proxy: Arc<Proxy>, mut stream: TcpStream, running: Watcher) -> io::Result<()> {
    let head = timeout(OPENING_TIME, read_head(&mut stream)).await??;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some("CONNECT"), Some(server)) = (first.next(), first.next()) else {
        return refuse(&mut stream, "400 Bad Request", "").await;
    };
    let server = server.to_ascii_lowercase();
    let config = match proxy.authority.answer_as(&server) {
        Ok(Some(config)) => config,
        Ok(None) => return refuse(&mut stream, "403 Not a Git server of Runtime", "").await,
        Err(_) => return refuse(&mut stream, "500 Internal Server Error", "").await,
    };
    let Some(pass) = lines.find_map(pass) else {
        let wanted = "Proxy-Authenticate: Basic realm=\"Runtime\"\r\n";

        return refuse(&mut stream, "407 Proxy Authentication Required", wanted).await;
    };
    let server = authority::https(&format!("https://{server}/"))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
    let connection =
        listed(stream.peer_addr()?, stream.local_addr()?).ok_or(io::ErrorKind::AddrNotAvailable)?;
    let agent = Agent {
        pass,
        session: new_session(),
        server,
        allowed: Allowed::default(),
        connection,
    };
    stream
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
        .await?;
    let stream = timeout(OPENING_TIME, TlsAcceptor::from(config).accept(stream)).await??;
    serve(&proxy, Source::Agent(agent), stream, running).await;

    Ok(())
}

pub async fn serve(
    proxy: &Proxy,
    source: Source,
    stream: impl AsyncRead + AsyncWrite + Unpin + 'static,
    running: Watcher,
) {
    let source = &source;
    let service = service_fn(move |request| async move {
        Ok::<_, Infallible>(request::answer(proxy, source, request).await)
    });
    let mut stream = TimeoutStream::new(stream);
    stream.set_write_timeout(Some(STALLED_TIME));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(NEXT_REQUEST_TIME)
        .serve_connection(TokioIo::new(Box::pin(stream)), service);
    let _ = running.watch(connection).await;
}

/// Git waits for the answer before it says more.
async fn read_head(stream: &mut TcpStream) -> io::Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > LARGEST_HEAD {
            return Err(io::ErrorKind::InvalidData.into());
        }

        if stream.read_buf(&mut head).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }

    String::from_utf8(head).map_err(|_| io::ErrorKind::InvalidData.into())
}

fn pass(line: &str) -> Option<String> {
    let (name, value) = line.split_once(':')?;
    let (kind, login) = value.trim().split_once(' ')?;
    let is_login =
        name.eq_ignore_ascii_case("proxy-authorization") && kind.eq_ignore_ascii_case("basic");
    let login = BASE64_STANDARD
        .decode(login.trim())
        .ok()
        .filter(|_| is_login)?;
    let (_, pass) = str::from_utf8(&login).ok()?.split_once(':')?;

    Some(pass.to_owned()).filter(|pass| !pass.is_empty())
}

async fn refuse(stream: &mut TcpStream, status: &str, header: &str) -> io::Result<()> {
    let reply =
        format!("HTTP/1.1 {status}\r\n{header}Connection: close\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(reply.as_bytes()).await?;

    stream.shutdown().await
}

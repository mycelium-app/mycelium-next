//! Runs beside the agents of one machine, and outlives the server.

mod bao;
mod git;
mod models;
mod offered;
mod provider;
mod request;
mod spending;
mod usage;

use std::{
    convert::Infallible,
    fmt::Display,
    fs::{self, File},
    io,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, bail};
use clap::Parser;
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    server::graceful::{GracefulShutdown, Watcher},
};
use runtime_protocol::release_version;
use runtime_proxy::messages::{self, Caller, Command, Reply, git::Servers};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    time::timeout,
};
use tokio_io_timeout::TimeoutStream;

use crate::{
    bao::token,
    git::{
        authority::Authority,
        forge::{self, ForgeError},
        login,
        request::Source,
        tunnel,
    },
    provider::CallError,
    request::Proxy,
    spending::Book,
};

const VERSION: &str = release_version!();

/// How long the server may take to say what it wants.
const COMMAND_TIME: Duration = Duration::from_secs(10);
const LIST_TIME: Duration = Duration::from_secs(30);

/// An agent that stops reading its reply must not keep this program running.
const STALLED_TIME: Duration = Duration::from_secs(5 * 60);

/// Passes provider requests from this machine's agents on, without their key.
///
/// On SIGTERM it takes no new requests, finishes the running ones and exits.
#[derive(Parser)]
#[command(version = VERSION)]
struct Arguments {
    /// The server's socket for questions.
    #[arg(long)]
    server: PathBuf,
    /// This program's own socket, for the server. Its folder must be private.
    #[arg(long)]
    listen: PathBuf,
    /// A private folder that is kept, for what each account's requests cost.
    #[arg(long)]
    spending: PathBuf,
    /// Where agents send requests, on 127.0.0.1. 0 takes a free one.
    #[arg(long, default_value_t = 0)]
    port: u16,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let arguments = Arguments::parse();
    let mut stop = signal(SignalKind::terminate())?;
    let book = Book::open(arguments.spending).context("cannot use the spending folder")?;
    let (commands, lock) = listen(&arguments.listen)?;
    let agents = TcpListener::bind((Ipv4Addr::LOCALHOST, arguments.port))
        .await
        .with_context(|| format!("cannot listen on port {}", arguments.port))?;
    let port = agents.local_addr()?.port();
    let proxy = Arc::new(Proxy {
        server: arguments.server,
        client: provider::client()?,
        book: Arc::new(book),
        git: provider::client_of_git()?,
        authority: Authority::open(arguments.listen.with_added_extension("git")),
        bao: provider::client_of_bao()?,
        bao_authority: Authority::open(arguments.listen.with_added_extension("bao")),
        transfers: Arc::default(),
    });
    let running = GracefulShutdown::new();
    println!("{port}");

    loop {
        tokio::select! {
            _ = stop.recv() => break,
            agent = agents.accept() => {
                if let Ok((stream, _)) = agent {
                    tokio::spawn(serve_agent(proxy.clone(), stream, running.watcher()));
                }
            }
            command = commands.accept() => {
                if let Ok((stream, _)) = command {
                    let command = obey(proxy.clone(), port, stream, running.watcher());
                    tokio::spawn(command);
                }
            }
        }
    }

    drop((agents, commands, lock));
    running.shutdown().await;

    Ok(())
}

/// The lock is held for as long as the socket is in use.
fn listen(socket: &Path) -> anyhow::Result<(UnixListener, File)> {
    let lock = File::create(socket.with_added_extension("lock"))?;
    if lock.try_lock().is_err() {
        bail!("another runtime_proxy uses {}", socket.display());
    }

    match fs::remove_file(socket) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }

    let listener = UnixListener::bind(socket)
        .with_context(|| format!("cannot listen on {}", socket.display()))?;

    Ok((listener, lock))
}

async fn serve_agent(proxy: Arc<Proxy>, stream: TcpStream, running: Watcher) {
    match tunnel::is_wanted(&stream).await {
        Some(true) => {
            let _ = tunnel::open(proxy, stream, running).await;
        }
        Some(false) => serve(proxy, None, stream, running).await,
        None => {}
    }
}

/// A connection that breaks concerns only its caller, who sees it break too.
async fn serve(
    proxy: Arc<Proxy>,
    chat: Option<Caller>,
    stream: impl AsyncRead + AsyncWrite + Unpin + 'static,
    running: Watcher,
) {
    let service = service_fn(|request| {
        let answer = request::answer(proxy.clone(), chat.clone(), request);
        async { Ok::<_, Infallible>(answer.await) }
    });
    let mut stream = TimeoutStream::new(stream);
    stream.set_write_timeout(Some(STALLED_TIME));
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .serve_connection(TokioIo::new(Box::pin(stream)), service);
    let _ = running.watch(connection).await;
}

async fn obey(
    proxy: Arc<Proxy>,
    port: u16,
    stream: UnixStream,
    running: Watcher,
) -> io::Result<()> {
    let mut stream = BufReader::new(stream);
    let command = timeout(COMMAND_TIME, messages::read(&mut stream)).await??;
    let reply = match command {
        Command::Serve { machine, chat } => {
            let caller = Caller::Chat { machine, chat };
            serve(proxy, Some(caller), stream, running).await;

            return Ok(());
        }
        Command::ServeGit(serve) => {
            let source = Source::Machine(serve);
            tunnel::serve(
                |request| git::request::answer(&proxy, &source, request),
                stream,
                running,
            )
            .await;

            return Ok(());
        }
        Command::ServeBao(serve) => {
            let source = bao::request::Source::Machine(serve);
            tunnel::serve(
                |request| bao::request::answer(&proxy, &source, request),
                stream,
                running,
            )
            .await;

            return Ok(());
        }
        Command::UseGitServers(servers) => certificate(&proxy.authority, &servers),
        Command::UseBaoServers(servers) => certificate(&proxy.bao_authority, &servers),
        Command::CheckToken(login) => {
            forge_reply(forge::check(&proxy.git, &login), Reply::TokenChecked).await
        }
        Command::ListRepositories(list) => {
            forge_reply(
                forge::list(&proxy.git, &list.login, &list.search),
                |(found, next)| Reply::Repositories { found, next },
            )
            .await
        }
        Command::TryLogin(asked) => {
            forge_reply(login::try_out(&proxy.git, &asked), |()| {
                Reply::LoginAccepted
            })
            .await
        }
        Command::CheckBaoToken(login) => {
            forge_reply(token::check(&proxy.bao, &login), Reply::BaoToken).await
        }
        Command::RenewBaoToken(login) => {
            forge_reply(token::renew(&proxy.bao, &login), Reply::BaoToken).await
        }
        Command::LookAtBao(look) => {
            forge_reply(token::look(&proxy.bao, &look), Reply::Looked).await
        }
        Command::Status => Reply::Status {
            port,
            version: VERSION.to_owned(),
        },
        Command::ListModels(provider) => {
            in_time(
                provider::list_models(&proxy.client, &provider),
                Reply::Models,
            )
            .await
        }
        Command::ReadKey { account, provider } => {
            in_time(
                proxy.book.read_key(&proxy.client, account, &provider),
                Reply::Key,
            )
            .await
        }
        Command::CheckKey(provider) => {
            in_time(
                provider::check_key(&proxy.client, &provider),
                Reply::KeyChecked,
            )
            .await
        }
    };

    messages::write(&mut stream, &reply).await
}

fn certificate(authority: &Authority, servers: &Servers) -> Reply {
    match authority.use_servers(&servers.0) {
        Ok(pem) => Reply::Certificate { pem },
        Err(error) => failed(error),
    }
}

async fn in_time<T>(
    call: impl Future<Output = Result<T, CallError>>,
    reply: impl FnOnce(T) -> Reply,
) -> Reply {
    match timeout(LIST_TIME, call).await {
        Ok(Ok(found)) => reply(found),
        Ok(Err(error)) => Reply::Failed {
            reason: error.to_string(),
        },
        Err(_) => Reply::Failed {
            reason: "the provider took too long to answer".to_owned(),
        },
    }
}

async fn forge_reply<T>(
    call: impl Future<Output = Result<T, ForgeError>>,
    reply: impl FnOnce(T) -> Reply,
) -> Reply {
    match timeout(LIST_TIME, call).await {
        Ok(Ok(found)) => reply(found),
        Ok(Err(ForgeError::LoginRefused)) => Reply::LoginRefused,
        Ok(Err(error)) => failed(error),
        Err(_) => failed(ForgeError::Unreachable),
    }
}

fn failed(error: impl Display) -> Reply {
    Reply::Failed {
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::io::{AsyncWriteExt, duplex};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_never_reads_its_reply_is_dropped() {
        let folder = tempfile::tempdir().unwrap();
        let proxy = Arc::new(Proxy {
            server: PathBuf::from("/nowhere/server"),
            client: provider::client().unwrap(),
            book: Arc::new(Book::open(folder.path().to_owned()).unwrap()),
            git: provider::client_of_git().unwrap(),
            authority: Authority::open(folder.path().join("git")),
            bao: provider::client_of_bao().unwrap(),
            bao_authority: Authority::open(folder.path().join("bao")),
            transfers: Arc::default(),
        });
        let (mut agent, stream) = duplex(64);
        let running = GracefulShutdown::new();
        let served = tokio::spawn(serve(proxy, None, stream, running.watcher()));

        let request = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n";
        agent.write_all(request).await.unwrap();

        let hour = Duration::from_secs(60 * 60);
        timeout(hour, served).await.unwrap().unwrap();
    }
}

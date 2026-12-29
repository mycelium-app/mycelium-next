//! The desktops of chats, and who may see them.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex, PoisonError},
};

use runtime_access::ChatPolicy;
use runtime_log::{ChatState, Log};
use runtime_mesh::Stream;
use runtime_protocol::{
    app::OpenedBy,
    command::{CommandError, ErrorReason},
    desktop::{Command, Event, Request},
    id::{AppId, ChatId, GroupId, Term},
    log::ChatFolder,
    mcp::Secret,
};
use runtime_worker_vnc::{Desktop, Session};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, duplex,
        split,
    },
    net::UnixStream,
    sync::{Mutex as AsyncMutex, mpsc, watch},
    time::{Duration, Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    blocking::blocking,
    chat::wait_for,
    desktop_relay::{receive_desktop, send_desktop},
    network::Network,
    refusal::refusal,
    rights::Right,
    setup::Setup,
};

/// The only app whose server may open desktops.
const WORKSPACES: &str = "workspaces";
const TICKET_LASTS: Duration = Duration::from_secs(30);
const LONGEST_REQUEST: u64 = 4096;
const PIPE: usize = 64 * 1024;
/// The last events of a desktop still reach another machine this long.
const ENDS_WITHIN: Duration = Duration::from_secs(5);

pub struct RunningDesktop {
    pub access: DesktopAccess,
    pub worker: Desktop,
}

#[derive(Clone, PartialEq, Eq)]
pub struct DesktopAccess {
    chat: ChatId,
    group: Option<GroupId>,
    term: Term,
    folder: ChatFolder,
    policy: Option<ChatPolicy>,
}

impl DesktopAccess {
    pub fn resolve(
        network: &Network,
        chat: ChatId,
        state: &ChatState,
    ) -> Result<Self, CommandError> {
        network.may_host_here(state.group)?;
        let term = state.newest.term;
        let place = network.chosen_place(chat, state)?;
        if !may_run(network, chat, term)
            || place.machine.is_some() && place.machine != network.machine()
        {
            return Err(refusal(
                ErrorReason::Unavailable,
                "Reconnect to the chat's current worker",
            ));
        }

        Ok(Self {
            chat,
            group: state.group,
            term,
            folder: state.folder.clone(),
            policy: network.policy(chat, state)?,
        })
    }

    /// Whether `by` may use the desktop at this moment.
    pub fn authorise(&self, network: &Network, by: &OpenedBy) -> Result<(), CommandError> {
        if !may_run(network, self.chat, self.term) {
            return Err(refusal(
                ErrorReason::Unavailable,
                "This machine may not run the chat now",
            ));
        }

        match by {
            OpenedBy::Window(None) if network.machine().is_none() => Ok(()),
            OpenedBy::Window(Some(machine)) | OpenedBy::Server(machine) => {
                network.may_open(self.group, machine)?;
                network.check_desktop_role(machine, matches!(by, OpenedBy::Server(_)))
            }
            _ => Err(refusal(
                ErrorReason::NotAllowed,
                "This client cannot open a desktop",
            )),
        }
    }

    async fn is_current(&self, network: &Network, log: Arc<Log>) -> io::Result<bool> {
        let chat = self.chat;
        let state = blocking(move || log.state(chat))
            .await
            .map_err(io::Error::other)?;
        let current = Self::resolve(network, chat, &state);

        Ok(current.as_ref().ok() == Some(self))
    }

    /// When the desktop has to close unless the control plane answers before.
    pub fn ends_at(&self, network: &Network) -> Option<Instant> {
        network.may_start_until(self.chat)
    }

    async fn check(&self, network: &Network, log: Arc<Log>) -> io::Result<()> {
        if !network.desktop_enabled() || !self.is_current(network, log).await? {
            return Err(io::ErrorKind::PermissionDenied.into());
        }

        Ok(())
    }

    /// The error is also written to the server's log, so it names no path.
    async fn launch(
        &self,
        network: &Network,
        log: Arc<Log>,
        setup: &Setup,
    ) -> io::Result<(UnixStream, impl Send + 'static + use<>)> {
        self.check(network, log.clone()).await?;
        if let Some(policy) = &self.policy {
            if let Some(problem) = setup.unenforceable_policy(policy).await {
                return Err(io::Error::other(problem));
            }

            let unusable = setup.unusable_folder(self.chat, &self.folder, policy);
            if unusable.await.is_some() {
                return Err(io::Error::other(
                    "the chat may not use one of its folders. Its agent says which one when it starts",
                ));
            }
        }

        let has_policy = self.policy.is_some();
        let launched = setup.sandbox.launch_desktop(self.chat, has_policy).await;
        let service = launched.map_err(|error| io::Error::other(format!("{error:#}")))?;
        self.check(network, log).await?;

        Ok(service)
    }

    pub fn start_worker(
        self,
        network: Network,
        log: Arc<Log>,
        setup: Arc<Setup>,
        socket: Arc<AsyncMutex<()>>,
    ) -> RunningDesktop {
        let access = self.clone();
        let worker = Desktop::new(self.chat, network.desktop_enabled(), move || {
            let (access, network, log, setup) =
                (access.clone(), network.clone(), log.clone(), setup.clone());
            let socket = socket.clone();

            async move {
                let held = socket.lock_owned().await;
                let (screen, service) = access.launch(&network, log, &setup).await?;

                Ok((screen, (service, held)))
            }
        });

        let (chat, mut problem) = (self.chat, worker.problem());
        tokio::spawn(async move {
            while problem.changed().await.is_ok() {
                if let Some(problem) = problem.borrow_and_update().as_ref() {
                    eprintln!("Chat {chat}: {problem}");
                }
            }
        });

        RunningDesktop {
            access: self,
            worker,
        }
    }
}

fn may_run(network: &Network, chat: ChatId, term: Term) -> bool {
    match network.right(chat) {
        Right::Free => true,
        Right::Owned {
            term: held,
            may_start,
            ..
        } => held == term && may_start,
        _ => false,
    }
}

/// What lets the server of Workspaces open a desktop on a connection of its own.
#[derive(Default)]
pub struct Tickets(Mutex<HashMap<Uuid, Ticket>>);

struct Ticket {
    chat: ChatId,
    owner: CancellationToken,
    expires: Instant,
}

impl Ticket {
    fn valid(&self) -> bool {
        !self.owner.is_cancelled() && Instant::now() < self.expires
    }
}

impl Tickets {
    /// It lasts no longer than `owner`, the connection of the app's server.
    pub fn issue(
        &self,
        app: &AppId,
        chat: ChatId,
        owner: &CancellationToken,
    ) -> Result<Secret, CommandError> {
        if app.as_str() != WORKSPACES {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "Only Workspaces can request a desktop ticket",
            ));
        }

        let id = Uuid::new_v4();
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        pending.retain(|_, ticket| ticket.valid());
        pending.insert(
            id,
            Ticket {
                chat,
                owner: owner.clone(),
                expires: Instant::now() + TICKET_LASTS,
            },
        );

        Ok(Secret::new(id.to_string()))
    }

    /// Works once. The desktop has to close when the token is cancelled.
    pub fn redeem(&self, ticket: &Secret) -> Result<(ChatId, CancellationToken), CommandError> {
        let id = Uuid::parse_str(ticket.expose()).ok();
        let mut pending = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        id.and_then(|id| pending.remove(&id))
            .filter(Ticket::valid)
            .map(|ticket| (ticket.chat, ticket.owner))
            .ok_or_else(|| {
                refusal(
                    ErrorReason::NotAllowed,
                    "Request a new desktop ticket from Workspaces",
                )
            })
    }
}

pub enum Viewer {
    Local {
        session: Session,
        problem: watch::Receiver<Option<String>>,
        access: Box<DesktopAccess>,
        network: Network,
        log: Arc<Log>,
        by: OpenedBy,
    },
    Remote(Stream),
}

/// The next line, or `None` at the end.
pub async fn read_request(from: &mut (impl AsyncBufRead + Unpin)) -> io::Result<Option<String>> {
    let mut line = String::new();
    let mut limited = from.take(LONGEST_REQUEST);
    if limited.read_line(&mut line).await? == 0 {
        return Ok(None);
    }

    if !line.ends_with('\n') {
        return Err(io::ErrorKind::InvalidData.into());
    }

    Ok(Some(line))
}

impl Viewer {
    /// Serves a client of the machine at the other end of the stream.
    pub async fn serve_elsewhere(self, Stream { send, recv }: Stream) {
        let (viewer, passed_on) = duplex(PIPE);
        let (read, write) = split(viewer);
        let sending = send_desktop(passed_on, recv, send);
        tokio::pin!(sending);
        tokio::select! {
            _ = &mut sending => return,
            _ = self.serve(BufReader::new(read), write) => {}
        }

        let _ = timeout(ENDS_WITHIN, sending).await;
    }

    pub async fn serve(
        self,
        mut read: impl AsyncBufRead + Unpin,
        mut write: impl AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let (session, mut problem, access, network, log, by) = match self {
            Self::Remote(Stream { send, recv }) => {
                return receive_desktop(read, write, recv, send).await;
            }
            Self::Local {
                session,
                problem,
                access,
                network,
                log,
                by,
            } => (session, problem, access, network, log, by),
        };

        let mut settings = network.follow_settings();
        let mut rights = network.follow_rights();
        let mut state = session.watch();
        let mut frames = session.frames();
        state.mark_changed();
        frames.mark_changed();
        let (errors, mut refused) = mpsc::channel(1);
        let authorise = || {
            access
                .authorise(&network, &by)
                .map_err(|_| io::ErrorKind::PermissionDenied)
        };
        let monitor = async {
            loop {
                authorise()?;
                tokio::select! {
                    result = settings.changed() => result.map_err(io::Error::other)?,
                    result = rights.changed() => result.map_err(io::Error::other)?,
                    () = wait_for(access.ends_at(&network)) => {}
                }

                if !access.is_current(&network, log.clone()).await? {
                    return Ok(());
                }
            }
        };
        let incoming = async {
            loop {
                let Some(line) = read_request(&mut read).await? else {
                    return Ok(());
                };

                authorise()?;
                let request: Request = serde_json::from_str(&line)?;
                if matches!(request, Request::Command(Command::Start | Command::Restart)) {
                    if !access.is_current(&network, log.clone()).await? {
                        return Ok(());
                    }

                    authorise()?;
                }

                let result = match request {
                    _ if !network.desktop_enabled() => Err(io::ErrorKind::PermissionDenied.into()),
                    Request::Command(command) => session.command(command).await,
                    Request::Input(input) => session.input(input).await,
                };

                if result.is_err() {
                    let _ = errors.try_send(Event::Error {
                        message: "The desktop refused this action".to_owned(),
                    });
                }
            }
        };
        let outgoing = async {
            loop {
                let (event, pixels) = tokio::select! {
                    biased;
                    changed = state.changed() => {
                        if changed.is_err() {
                            return Ok(());
                        }

                        let event = Event::State {
                            state: state.borrow_and_update().clone(),
                            has_control: session.has_control(),
                        };

                        (event, None)
                    }
                    changed = problem.changed() => {
                        if changed.is_err() {
                            return Ok(());
                        }

                        let Some(message) = problem.borrow_and_update().clone() else {
                            continue;
                        };

                        (Event::Error { message }, None)
                    }
                    Some(error) = refused.recv() => (error, None),
                    changed = frames.changed() => {
                        if changed.is_err() {
                            return Ok(());
                        }

                        let Some(frame) = frames.borrow_and_update().clone() else {
                            continue;
                        };

                        (Event::Frame { width: frame.width, height: frame.height }, Some(frame.pixels))
                    }
                };

                authorise()?;
                let mut line = serde_json::to_vec(&event)?;
                line.push(b'\n');
                write.write_all(&line).await?;
                if let Some(pixels) = pixels {
                    write.write_all(&pixels).await?;
                }
            }
        };

        tokio::select! {
            result = monitor => result,
            result = incoming => result,
            result = outgoing => result,
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn issued(tickets: &Tickets, owner: &CancellationToken) -> Secret {
        let app = AppId::new(WORKSPACES);
        tickets.issue(&app, ChatId::generate(), owner).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_ticket_works_only_for_half_a_minute() {
        let (tickets, owner) = (Tickets::default(), CancellationToken::new());
        let [in_time, late] = [(); 2].map(|()| issued(&tickets, &owner));

        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(tickets.redeem(&in_time).is_ok());

        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(tickets.redeem(&late).is_err());
    }
}

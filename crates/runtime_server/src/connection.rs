use std::{
    collections::{BTreeSet, HashMap},
    io, mem,
    sync::Arc,
    time::Duration,
};

use runtime_mesh::{Joining, Stream};
use runtime_protocol::{
    account::Login,
    app::{self, Manifest, Started},
    command::{
        Command, CommandError, ErrorReason, FollowFrom, FromClient, FromServer, Picture, Reply,
        StartChat, VERSION,
    },
    id::{AppId, ChatId, MachineId, Tag, Timestamp},
    log::PromptQueued,
    mcp::Secret,
    notifications,
    settings::{LimitChoices, PlaceChoice, SettingId},
};
use serde::Deserialize;
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
        BufReader,
    },
    sync::{
        Mutex,
        mpsc::{self, error::TrySendError},
        oneshot,
    },
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    channels::Channels,
    chat::{Change, LARGEST_PROMPT},
    chats::Chats,
    clock,
    desktop::Viewer,
    follow_network::FollowingNetwork,
    harness_settings::list_harness_settings,
    live::{AskElsewhere, LiveList, list_elsewhere},
    network::{FollowingStore, FoundNetwork, Network, Query, router_of},
    notifications::Window,
    reader::Reader,
    refusal::refusal,
};

const MESSAGES_WAITING_FOR_CLIENT: usize = 16;
const LONGEST_LINE: u64 = 64 * 1024 * 1024;
const INVITATION_LASTS: Duration = Duration::from_mins(15);

/// Who is at the other end of a connection.
pub enum Client<'a> {
    /// A program of the person at this machine.
    Window,
    /// The server of an app.
    App(&'a Manifest),
    Phone(MachineId),
}

/// Serves an app of a phone until it is gone, or is no phone of this network any more. That
/// closes its channels and desktops, also those on other machines. It also ends when the
/// phone gets or loses the right to change settings, and the app then connects again.
pub async fn serve_phone(stream: Stream, phone: MachineId, chats: Chats) {
    let network = chats.network().clone();
    let mut settings = network.follow_settings();
    let until_refused = async {
        let may_change = || {
            let rules = network.rules();
            rules.is_ok_and(|rules| rules.may_change_settings(&phone).is_ok())
        };
        let before = may_change();
        while network.admit_phone(&phone).is_ok()
            && may_change() == before
            && settings.changed().await.is_ok()
        {}
    };
    let Stream { send, recv } = stream;
    let client = Client::Phone(phone.clone());
    let served = serve(recv, send, client, chats, network.clone());

    tokio::select! {
        () = served => {}
        () = until_refused => {}
    }
}

/// Returns once the client is gone or breaks the protocol.
pub async fn serve(
    read: impl AsyncRead + Unpin,
    write: impl AsyncWrite + Unpin,
    client: Client<'_>,
    chats: Chats,
    network: Network,
) {
    let name = match &client {
        Client::Window => "a client".to_owned(),
        Client::App(manifest) => format!("the server of the app {}", manifest.app),
        Client::Phone(_) => "a phone".to_owned(),
    };
    let (app, opens_desktops) = match &client {
        Client::App(manifest) => (Some(manifest.app.clone()), manifest.opens_desktops),
        Client::Window | Client::Phone(_) => (None, false),
    };
    let reader = match client {
        Client::Phone(phone) => Reader::at_phone(network.clone(), phone),
        Client::Window | Client::App(_) => Reader::here(network.clone()),
    };
    let (to_client, messages) = mpsc::channel(MESSAGES_WAITING_FOR_CLIENT);
    let mut from_client = BufReader::new(read);
    let connection = Connection {
        from_client: &mut from_client,
        channels: Channels::new(
            to_client.clone(),
            network.clone(),
            app.clone(),
            reader.phone().cloned(),
        ),
        to_client,
        app,
        opens_desktops,
        elsewhere: AskElsewhere::new(reader.clone()),
        reader,
        chats,
        network,
        joining: Arc::default(),
        found: Arc::default(),
        following: HashMap::new(),
        following_list: None,
        following_network: None,
        following_store: None,
        signing_in: None,
        starting: HashMap::new(),
        window: None,
        answers: JoinSet::new(),
        lasting: CancellationToken::new(),
    };
    let result = tokio::try_join!(connection.run(), write_messages(write, messages));
    let result = match result {
        Ok((Some(OpenedDesktop { viewer, owner }), write)) => {
            let served = owner.run_until_cancelled(viewer.serve(from_client, write));
            served.await.unwrap_or(Ok(()))
        }
        Ok((None, _)) => Ok(()),
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        eprintln!("Closed the connection of {name}: {error}");
    }
}

/// Gives `write` back once nothing more is to be sent.
async fn write_messages<W: AsyncWrite + Unpin>(
    mut write: W,
    mut messages: mpsc::Receiver<FromServer>,
) -> io::Result<W> {
    while let Some(message) = messages.recv().await {
        let mut line = serde_json::to_vec(&message)?;
        line.push(b'\n');
        write.write_all(&line).await?;
    }

    Ok(write)
}

/// What the rest of a connection is for, once its first request opened a desktop.
struct OpenedDesktop {
    viewer: Viewer,
    /// The desktop closes when this is cancelled.
    owner: CancellationToken,
}

struct Connection<R> {
    from_client: R,
    to_client: mpsc::Sender<FromServer>,
    /// Set if the client is this app's server.
    app: Option<AppId>,
    /// Whether that server may open the desktops of chats.
    opens_desktops: bool,
    reader: Reader,
    channels: Channels,
    elsewhere: AskElsewhere,
    chats: Chats,
    network: Network,
    /// The machine that used this connection's invitation and waits.
    joining: Arc<Mutex<Option<Joining>>>,
    /// The network this machine may join.
    found: Arc<Mutex<Option<FoundNetwork>>>,
    following: HashMap<ChatId, JoinHandle<()>>,
    following_list: Option<JoinHandle<()>>,
    following_network: Option<JoinHandle<()>>,
    /// To the task that follows an app's records.
    following_store: Option<mpsc::Sender<StoreRequest>>,
    signing_in: Option<SignInTask>,
    /// Chats that this client started a moment ago.
    starting: HashMap<ChatId, JoinHandle<()>>,
    /// Set once the client said which chat its window shows.
    window: Option<Window>,
    /// What takes a while to answer.
    answers: JoinSet<()>,
    /// Cancelled when the connection closes. Desktops that it got tickets for close then.
    lasting: CancellationToken,
}

struct SignInTask {
    inputs: mpsc::Sender<Secret>,
    /// Cancels the sign-in when it is dropped.
    cancel: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

enum StoreRequest {
    Follow { id: u64, query: Query },
    Unfollow { id: u64, query: Query },
}

/// The part of a request that never changes between versions.
#[derive(Deserialize)]
struct AnyRequest {
    request: AnyRequestId,
}

#[derive(Deserialize)]
struct AnyRequestId {
    id: u64,
}

impl<R: AsyncBufRead + Unpin> Connection<R> {
    async fn run(mut self) -> io::Result<Option<OpenedDesktop>> {
        if !self.greet().await? {
            return Ok(None);
        }

        if let Some(app) = self.app.clone() {
            let network = self.network.identity_for_apps().await;
            let following = FollowingStore::new(self.network.clone(), app.clone());
            let started = Started {
                app: app.clone(),
                network,
            };
            if !self
                .send(FromServer::App(app::Event::Started(started.clone())))
                .await
            {
                return Ok(None);
            }

            let telling = tell_network(self.network.clone(), started, self.to_client.clone());
            self.answers.spawn(telling);
            let (requests, asked) = mpsc::channel(MESSAGES_WAITING_FOR_CLIENT);
            let to_server = self.to_client.clone();
            self.answers
                .spawn(follow_store(following, asked, to_server));
            self.following_store = Some(requests);
            let arriving = self.network.register_server(app);
            self.answers.spawn(self.channels.clone().accept(arriving));
        }

        let mut may_become_desktop = self.app.is_none();
        while let Some(line) = self.next_line().await? {
            let is_for_desktop = mem::take(&mut may_become_desktop);
            while self.answers.try_join_next().is_some() {}
            self.starting.retain(|_, starting| !starting.is_finished());

            let (id, result) = match serde_json::from_str(&line) {
                Ok(FromClient::Request {
                    id,
                    command:
                        Command::App(
                            command @ (app::Command::OpenDesktop { .. }
                            | app::Command::AttachDesktop { .. }),
                        ),
                }) if is_for_desktop => match self.open_desktop(command).await {
                    Ok(desktop) => {
                        let result = Ok(Reply::Done);
                        let is_sent = self.send(FromServer::Answer { id, result }).await;
                        return Ok(is_sent.then_some(desktop));
                    }
                    Err(error) => (id, Some(Err(error))),
                },
                Ok(FromClient::Request { id, command }) => (id, self.carry_out(id, command).await),
                Ok(FromClient::Hello { .. }) => return Err(protocol_error("a second hello")),
                Err(error) => {
                    let request: AnyRequest = serde_json::from_str(&line)?;
                    (request.request.id, Some(Err(not_understood(&error))))
                }
            };
            if let Some(result) = result
                && !self.send(FromServer::Answer { id, result }).await
            {
                return Ok(None);
            }
        }

        Ok(None)
    }

    async fn open_desktop(&mut self, command: app::Command) -> Result<OpenedDesktop, CommandError> {
        let phone = self.reader.phone().cloned();
        if let Some(phone) = &phone {
            let command = Command::App(command.clone());
            self.check_phone(phone, &command).await?;
        }

        let (chat, owner, is_server) = match command {
            app::Command::AttachDesktop { ticket } => {
                let (chat, owner) = self.chats.desktop_tickets().redeem(&ticket)?;
                (chat, owner, true)
            }
            app::Command::OpenDesktop { chat } => (chat, CancellationToken::new(), false),
            _ => return Err(no_desktop_here()),
        };
        let viewer = self.chats.open_desktop(chat, is_server, phone.as_ref());
        let viewer = viewer.await?;
        Ok(OpenedDesktop { viewer, owner })
    }

    /// `None` once the client is gone, also in the middle of a line.
    async fn next_line(&mut self) -> io::Result<Option<String>> {
        let mut line = String::new();
        let mut limited = (&mut self.from_client).take(LONGEST_LINE);
        let length = limited.read_line(&mut line).await?;
        if line.ends_with('\n') {
            return Ok(Some(line));
        }

        if length as u64 == LONGEST_LINE {
            return Err(protocol_error("a line that is too long"));
        }

        Ok(None)
    }

    /// Whether the client speaks a version this server supports.
    async fn greet(&mut self) -> io::Result<bool> {
        let Some(line) = self.next_line().await? else {
            return Ok(false);
        };
        let FromClient::Hello { version } = serde_json::from_str(&line)? else {
            return Err(protocol_error("a request before hello"));
        };
        let sent = self.send(FromServer::Hello { version: VERSION }).await;
        Ok(sent && version == VERSION)
    }

    /// The answer, or `None` if a task was started that sends it.
    async fn carry_out(
        &mut self,
        id: u64,
        command: Command,
    ) -> Option<Result<Reply, CommandError>> {
        if self.app.is_some() && !may_app_ask(&command) {
            return Some(Err(refusal(
                ErrorReason::NotAllowed,
                "Only a person can do this, not the server of an app",
            )));
        }

        if let Some(phone) = self.reader.phone().cloned()
            && let Err(error) = self.check_phone(&phone, &command).await
        {
            let is_gone = error.reason == ErrorReason::ChatNotFound;
            let is_deleted = is_gone && matches!(command, Command::DeleteChat { .. });
            return Some(if is_deleted {
                Ok(Reply::Done)
            } else {
                Err(error)
            });
        }

        let is_persons_work = matches!(
            command,
            Command::StartChat(_)
                | Command::SendPrompt { .. }
                | Command::StopTurn { .. }
                | Command::StopOwnTurn { .. }
                | Command::AnswerAgent { .. }
        );
        if is_persons_work && let Some(window) = &self.window {
            window.used();
        }

        if let Some(chat) = asked_where_it_lives(&command)
            && let Some(may_open) = self.chats.may_open_elsewhere(&self.reader, chat).await
        {
            if let Err(error) = may_open {
                return Some(Err(error));
            }

            let answer = self.elsewhere.ask(chat, command);
            return self.answer_later(id, answer);
        }

        let result = match command {
            Command::StartChat(start) => {
                let (chats, chat) = (self.chats.clone(), start.chat);
                self.wait_until_started(chat).await;
                let (to_client, app) = (self.to_client.clone(), self.app.clone());
                let starting = tokio::spawn(async move {
                    let result = chats.start(start, app, false).await;
                    let _ = to_client.send(FromServer::Answer { id, result }).await;
                });
                self.starting.insert(chat, starting);
                return None;
            }
            Command::ListChats { tags } => {
                let (chats, reader) = (self.chats.clone(), self.reader.clone());
                return self.answer_later(id, async move {
                    let elsewhere = list_elsewhere(&reader, &tags).await;
                    let mut listed = chats.list(&reader, tags).await?;
                    listed.extend(elsewhere);
                    Ok(Reply::Chats(listed))
                });
            }
            Command::SearchChats { text, tags, limit } => {
                let (chats, reader) = (self.chats.clone(), self.reader.clone());
                return self.answer_later(id, async move {
                    chats.search_here(reader, text, tags, limit).await
                });
            }
            Command::FollowChats { tags } => return self.follow_list(id, tags).await,
            Command::ListHarnesses => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move { Ok(chats.harnesses().await) });
            }
            Command::ListMachines => {
                let mut machines = self.network.machines();
                if self.reader.phone().is_some() {
                    for running in machines.iter_mut().filter_map(|it| it.chats.as_mut()) {
                        running.retain(|it| self.reader.may_open(it.chat, it.group).is_ok());
                    }
                }

                Ok(Reply::Machines(machines))
            }
            Command::UpdateMachine { machine } => {
                let network = self.network.clone();
                return self.answer_later(id, async move {
                    network.update_machine(&machine).await?;
                    Ok(Reply::Done)
                });
            }
            Command::CreateNetwork { name } => {
                let network = self.network.clone();
                return self.answer_later(id, async move {
                    network.create(name).await?;
                    Ok(Reply::Done)
                });
            }
            Command::LeaveNetwork => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move { chats.leave_network().await });
            }
            Command::Invite => self.invite(),
            Command::ConfirmMachine {
                machine,
                name,
                role,
            } => {
                let (network, joining) = (self.network.clone(), self.joining.clone());
                return self.answer_later(id, async move {
                    let joining = joining
                        .lock()
                        .await
                        .take_if(|joining| *joining.machine() == machine);
                    let joining = joining.ok_or_else(nobody_waits)?;
                    network.admit(joining, name, role).await?;
                    Ok(Reply::Done)
                });
            }
            Command::JoinNetwork { code, name } => {
                let (network, waiting) = (self.network.clone(), self.found.clone());
                return self.answer_later(id, async move {
                    let found = network.find(&code, name.as_deref()).await?;
                    let reply = Reply::Joining {
                        machine: found.joining.machine().clone(),
                        pictures: pictures(&found.joining),
                    };
                    *waiting.lock().await = Some(found);
                    Ok(reply)
                });
            }
            Command::ConfirmNetwork => {
                let (network, found) = (self.network.clone(), self.found.clone());
                return self.answer_later(id, async move {
                    let found = found.lock().await.take().ok_or_else(nobody_waits)?;
                    network.join(found).await?;
                    Ok(Reply::Done)
                });
            }
            Command::ReadSettings => self.network.settings().map(|mut settings| {
                settings.retain(|(id, _)| {
                    !matches!(id, SettingId::Models(_) | SettingId::Instructions(_))
                        && router_of(id).is_none()
                });
                Reply::Settings(settings)
            }),
            Command::ChangeSettings { changes, based_on } => {
                let network = self.network.clone();
                return self.answer_later(id, async move {
                    network.change_settings(changes, based_on).await?;
                    Ok(Reply::Done)
                });
            }
            Command::SetSecret(change) => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move {
                    chats.set_secret(change).await?;
                    Ok(Reply::Done)
                });
            }
            Command::NetworkIdentity => self.network.identity().map(Reply::NetworkIdentity),
            Command::FollowNetwork => return self.follow_network(id).await,
            Command::ListAccounts => self.network.accounts().map(Reply::Accounts),
            Command::ListRoutes => self.network.routes().map(Reply::Routes),
            Command::StartSignIn(login) => return self.start_sign_in(id, login).await,
            Command::SendSignInInput(input) => self.send_sign_in_input(input),
            Command::CancelSignIn => {
                self.cancel_sign_in().await;
                Ok(Reply::Done)
            }
            Command::SignOut(login) => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move {
                    chats.sign_out(login).await?;
                    Ok(Reply::Done)
                });
            }
            Command::CheckAccount { kind, key } => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move {
                    chats.check_account(kind, key).await?;
                    Ok(Reply::Done)
                });
            }
            Command::ListModels { account, refresh } => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move {
                    chats.models(account, refresh).await.map(Reply::Models)
                });
            }
            Command::ListRelays => {
                let network = self.network.clone();
                return self
                    .answer_later(id, async move { network.relays().await.map(Reply::Relays) });
            }
            Command::CheckCommandLogin { machine, login } => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move {
                    chats.check_login(machine, login).await?;
                    Ok(Reply::Done)
                });
            }
            Command::ListHarnessSettings { harness } => {
                return self.answer_later(id, async move {
                    let settings = list_harness_settings(harness).await?;
                    Ok(Reply::HarnessSettings(settings))
                });
            }
            Command::ListMcpServers => {
                let network = self.network.clone();
                return self.answer_later(id, async move {
                    network.mcp_servers().await.map(Reply::McpServers)
                });
            }
            Command::Mcp(request) => {
                let network = self.network.clone();
                return self.answer_later(
                    id,
                    async move { network.mcp(request).await.map(Reply::Mcp) },
                );
            }
            Command::Git(request) => {
                let chats = self.chats.clone();
                return self
                    .answer_later(id, async move { chats.git(request).await.map(Reply::Git) });
            }
            Command::Bao(request) => {
                let chats = self.chats.clone();
                return self
                    .answer_later(id, async move { chats.bao(request).await.map(Reply::Bao) });
            }
            Command::App(command) => return self.answer_app(id, command).await,
            Command::Backup(request) => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move { chats.backup(request).await });
            }
            Command::ImportChats(request) => {
                let chats = self.chats.clone();
                return self.answer_later(id, async move { chats.import(request).await });
            }
            Command::SetTags { chat, tags } => {
                return self.change(id, chat, Change::SetTags(tags)).await;
            }
            Command::SetArchived { chat, archived } => {
                return self.change(id, chat, Change::SetArchived(archived)).await;
            }
            Command::SetLimits { chat, limits } => {
                return self.change(id, chat, Change::SetLimits(limits)).await;
            }
            Command::SetPlace { chat, place } => {
                self.wait_until_started(chat).await;
                let (chats, reader) = (self.chats.clone(), self.reader.clone());
                return self.answer_later(id, async move {
                    chats.set_place(chat, place, reader.phone()).await
                });
            }
            Command::SetRoute { chat, route, agent } => {
                let change = Change::SetRoute { route, agent };
                return self.change(id, chat, change).await;
            }
            Command::DeleteChat { chat } => return self.change(id, chat, Change::Delete).await,
            Command::MoveChat { chat, to } => {
                return self.change(id, chat, Change::Move { to }).await;
            }
            Command::SendPrompt {
                chat,
                prompt,
                content,
            } => {
                if content.as_str().len() > LARGEST_PROMPT {
                    return Some(Err(refusal(
                        ErrorReason::InvalidRequest,
                        "The message is larger than 16 MiB. Send fewer or smaller images",
                    )));
                }

                let queued = PromptQueued { prompt, content };
                return self.change(id, chat, Change::SendPrompt(queued)).await;
            }
            Command::WithdrawPrompt { chat, prompt } => {
                return self.change(id, chat, Change::WithdrawPrompt(prompt)).await;
            }
            Command::CloneAgain { chat } => {
                return self.change(id, chat, Change::CloneAgain).await;
            }
            Command::StopTurn { chat, prompt } => {
                return self.change(id, chat, Change::StopTurn(prompt)).await;
            }
            Command::StopOwnTurn { chat, started } => {
                return self.change(id, chat, Change::StopOwnTurn(started)).await;
            }
            Command::SetOption {
                chat,
                option,
                value,
            } => {
                let change = Change::SetOption { option, value };
                return self.change(id, chat, change).await;
            }
            Command::AnswerAgent {
                chat,
                request,
                result,
            } => {
                let change = Change::AnswerAgent { request, result };
                return self.change(id, chat, change).await;
            }
            Command::Notifications(notifications::Request::InFront { chat })
                if self.reader.phone().is_some() =>
            {
                if let Some(chat) = chat {
                    let notifications = self.chats.notifications().clone();
                    self.answers
                        .spawn(async move { notifications.seen(chat).await });
                }

                Ok(Reply::Done)
            }
            Command::Notifications(notifications::Request::InFront { chat }) => {
                let chats = &self.chats;
                let window = self
                    .window
                    .get_or_insert_with(|| chats.notifications().window());
                window.in_front(chat);
                Ok(Reply::Done)
            }
            Command::Notifications(notifications::Request::NotInFront) => {
                if let Some(window) = &self.window {
                    window.not_in_front();
                }

                Ok(Reply::Done)
            }
            Command::Notifications(notifications::Request::SendTest) => {
                let notifications = self.chats.notifications().clone();
                return self.answer_later(id, async move {
                    notifications.send_test().await?;
                    Ok(Reply::Done)
                });
            }
            Command::Follow { chat, from } => return self.follow(id, chat, from).await,
            Command::ReadEarlier {
                chat,
                before,
                count,
                back_to,
            } => {
                self.wait_until_started(chat).await;
                let (chats, reader) = (self.chats.clone(), self.reader.clone());
                return self.answer_later(id, async move {
                    let reading = chats.read_earlier(reader, chat, before, count, back_to);
                    reading.await.map(Reply::Earlier)
                });
            }
            Command::Unfollow { chat } => {
                stop(self.following.remove(&chat)).await;
                Ok(Reply::Done)
            }
        };
        Some(result)
    }

    async fn answer_app(
        &mut self,
        id: u64,
        command: app::Command,
    ) -> Option<Result<Reply, CommandError>> {
        use app::Command::{
            AttachDesktop, CloseChannel, Follow, List, Mycelium, OpenChannel, OpenDesktop,
            OpenPersonChannel, PrepareTerminal, Read, Send, Unfollow, Write,
        };

        match (command, self.app.clone()) {
            (OpenChannel { app, machine }, _) => {
                self.answers
                    .spawn(self.channels.clone().open(id, app, machine));
                None
            }
            (OpenPersonChannel { server }, None) => {
                self.answers
                    .spawn(self.channels.clone().open_person(id, server));
                None
            }
            (OpenPersonChannel { .. }, Some(_)) => Some(Err(refusal(
                ErrorReason::NotAllowed,
                "The server of an app cannot use an MCP server as a person",
            ))),
            (Send { channel, message }, _) => Some(self.channels.send(channel, message).await),
            (CloseChannel { channel }, _) => Some(self.channels.close(channel).await),
            (OpenDesktop { chat }, Some(_)) if self.opens_desktops => {
                let ticket = self.chats.desktop_tickets().issue(chat, &self.lasting);
                Some(Ok(Reply::App(app::Reply::DesktopTicket { ticket })))
            }
            (OpenDesktop { .. }, Some(_)) => Some(Err(refusal(
                ErrorReason::NotAllowed,
                "The manifest of this app does not let it open desktops",
            ))),
            (OpenDesktop { .. } | AttachDesktop { .. }, _) => Some(Err(no_desktop_here())),
            (_, None) => Some(Err(refusal(
                ErrorReason::NotAllowed,
                "Only the server of an app can ask for this",
            ))),
            (command @ (Read { .. } | List { .. } | Write { .. }), Some(app)) => {
                let network = self.network.clone();
                self.answer_later(id, async move {
                    network.store(&app, command).await.map(Reply::App)
                })
            }
            (Follow { scope, prefix }, Some(_)) => {
                let query = Query { scope, prefix };
                self.change_followed(StoreRequest::Follow { id, query })
                    .await
            }
            (Unfollow { scope, prefix }, Some(_)) => {
                let query = Query { scope, prefix };
                self.change_followed(StoreRequest::Unfollow { id, query })
                    .await
            }
            (Mycelium { channel, question }, Some(_)) => {
                let (chats, channels) = (self.chats.clone(), self.channels.clone());
                self.answer_later(id, async move {
                    chats.ask_mycelium(&channels, channel, question).await
                })
            }
            (PrepareTerminal { chat, command }, Some(_)) => {
                let chats = self.chats.clone();
                self.answer_later(
                    id,
                    async move { chats.prepare_terminal(chat, command).await },
                )
            }
        }
    }

    async fn change_followed(&self, request: StoreRequest) -> Option<Result<Reply, CommandError>> {
        if let Some(following) = &self.following_store {
            let _ = following.send(request).await;
        }

        None
    }

    /// Changes of one chat are made in order. Other chats do not wait for them.
    async fn change(
        &mut self,
        id: u64,
        chat: ChatId,
        change: Change,
    ) -> Option<Result<Reply, CommandError>> {
        self.wait_until_started(chat).await;
        let requested = self.chats.request(chat, change).await;
        let chats = self.chats.clone();
        self.answer_later(id, async move { chats.finish(requested).await })
    }

    /// Refuses what a phone may not ask, or not of this chat.
    async fn check_phone(
        &mut self,
        phone: &MachineId,
        command: &Command,
    ) -> Result<(), CommandError> {
        match may_phone_ask(command) {
            PhoneMay::Ask => Ok(()),
            PhoneMay::AskOf(chat) => {
                self.wait_until_started(chat).await;
                self.chats.may_open(&self.reader, chat).await
            }
            PhoneMay::Start(start) => {
                self.wait_until_started(start.chat).await;
                match self.chats.may_open(&self.reader, start.chat).await {
                    Err(error) if error.reason == ErrorReason::ChatNotFound => self
                        .network
                        .may_start_at_phone(phone, start.group, &start.place),
                    known => known,
                }
            }
            PhoneMay::Never => Err(refusal(
                ErrorReason::NotAllowed,
                "A phone cannot do this. Do it on another machine of the network",
            )),
        }
    }

    /// What a client asks of a chat waits for its earlier request to start it.
    async fn wait_until_started(&mut self, chat: ChatId) {
        if let Some(starting) = self.starting.remove(&chat) {
            let _ = starting.await;
        }
    }

    /// Other requests do not wait for this one.
    fn answer_later(
        &mut self,
        id: u64,
        work: impl Future<Output = Result<Reply, CommandError>> + Send + 'static,
    ) -> Option<Result<Reply, CommandError>> {
        let to_client = self.to_client.clone();
        self.answers.spawn(async move {
            let result = work.await;
            let _ = to_client.send(FromServer::Answer { id, result }).await;
        });
        None
    }

    /// Reports each machine that uses the invitation, until the connection
    /// closes, the invitation expires or another one takes its place.
    fn invite(&mut self) -> Result<Reply, CommandError> {
        let mut invitation = self.network.invite()?;
        let code = invitation.code().to_string();
        let (waiting, to_client) = (self.joining.clone(), self.to_client.clone());
        let report = async move {
            while let Some(joining) = invitation.next().await {
                let message = FromServer::MachineJoining {
                    machine: joining.machine().clone(),
                    name: joining.name().map(str::to_owned),
                    pictures: pictures(&joining),
                };
                *waiting.lock().await = Some(joining);
                if to_client.send(message).await.is_err() {
                    return;
                }
            }
        };
        self.answers.spawn(async move {
            let _ = timeout(INVITATION_LASTS, report).await;
        });
        let expires_at = Timestamp(clock::now().0 + INVITATION_LASTS.as_millis() as u64);
        Ok(Reply::Invitation { code, expires_at })
    }

    async fn follow(
        &mut self,
        id: u64,
        chat: ChatId,
        from: FollowFrom,
    ) -> Option<Result<Reply, CommandError>> {
        self.wait_until_started(chat).await;
        stop(self.following.remove(&chat)).await;
        let (to_client, reader) = (self.to_client.clone(), self.reader.clone());
        let following = self
            .chats
            .follow(reader.clone(), chat, from, to_client.clone());
        let (reply, following) = match following.await {
            Ok(following) => following,
            Err(error) => return Some(Err(error)),
        };
        let following = following.run(self.chats.clone(), reader, chat, to_client.clone());
        let task = tokio::spawn(answer_first(to_client, id, reply, following));
        self.following.insert(chat, task);
        None
    }

    async fn follow_list(
        &mut self,
        id: u64,
        tags: BTreeSet<Tag>,
    ) -> Option<Result<Reply, CommandError>> {
        stop(self.following_list.take()).await;
        let (to_client, reader) = (self.to_client.clone(), self.reader.clone());
        let elsewhere = LiveList::new(reader.clone(), tags.clone(), to_client.clone());
        let (reply, following) = match self.chats.follow_list(reader, tags, to_client).await {
            Ok(following) => following,
            Err(error) => return Some(Err(error)),
        };
        self.following_list = Some(tokio::spawn(answer_first(
            self.to_client.clone(),
            id,
            reply,
            async move {
                tokio::join!(following.run(), elsewhere.run());
            },
        )));
        None
    }

    async fn follow_network(&mut self, id: u64) -> Option<Result<Reply, CommandError>> {
        stop(self.following_network.take()).await;
        let following = FollowingNetwork::begin(&self.network, self.to_client.clone());
        self.following_network = Some(tokio::spawn(answer_first(
            self.to_client.clone(),
            id,
            Reply::Done,
            following.run(),
        )));
        None
    }

    async fn start_sign_in(
        &mut self,
        id: u64,
        login: Login,
    ) -> Option<Result<Reply, CommandError>> {
        self.cancel_sign_in().await;
        let (inputs, typed) = mpsc::channel(MESSAGES_WAITING_FOR_CLIENT);
        let (cancel, mut cancelled) = oneshot::channel();
        let (chats, to_client) = (self.chats.clone(), self.to_client.clone());
        let task = tokio::spawn(async move {
            let begun = tokio::select! {
                begun = chats.begin_sign_in(login) => begun,
                _ = &mut cancelled => Err(refusal(
                    ErrorReason::Conflict,
                    "The sign-in was cancelled",
                )),
            };
            let (signing_in, result) = match begun {
                Ok(signing_in) => (Some(signing_in), Ok(Reply::Done)),
                Err(error) => (None, Err(error)),
            };
            let _ = to_client.send(FromServer::Answer { id, result }).await;
            let Some(signing_in) = signing_in else {
                return;
            };
            let (to_person, mut events) = mpsc::channel(MESSAGES_WAITING_FOR_CLIENT);
            let telling = async {
                while let Some(event) = events.recv().await {
                    if to_client.send(FromServer::SignIn(event)).await.is_err() {
                        return;
                    }
                }
            };
            tokio::select! {
                _ = async { tokio::join!(signing_in.run(typed, to_person), telling) } => {}
                _ = cancelled => {}
            }
        });
        self.signing_in = Some(SignInTask {
            inputs,
            cancel,
            task,
        });
        None
    }

    fn send_sign_in_input(&self, input: Secret) -> Result<Reply, CommandError> {
        let running = self.signing_in.as_ref();
        match running.map(|running| running.inputs.try_send(input)) {
            Some(Ok(())) => Ok(Reply::Done),
            Some(Err(TrySendError::Full(_))) => Err(refusal(
                ErrorReason::Unavailable,
                "The sign-in is still taking in what was typed before. Try again in a moment",
            )),
            Some(Err(TrySendError::Closed(_))) | None => Err(refusal(
                ErrorReason::Conflict,
                "No sign-in is running. Start it again",
            )),
        }
    }

    /// Returns once nothing of it is sent to the client any more.
    async fn cancel_sign_in(&mut self) {
        if let Some(SignInTask { cancel, task, .. }) = self.signing_in.take() {
            drop(cancel);
            let _ = task.await;
        }
    }

    async fn send(&self, message: FromServer) -> bool {
        self.to_client.send(message).await.is_ok()
    }
}

impl<R> Drop for Connection<R> {
    fn drop(&mut self) {
        self.lasting.cancel();
        let chats = self.following.values();
        let others = self.following_list.iter().chain(&self.following_network);
        let sign_in = self.signing_in.iter().map(|sign_in| &sign_in.task);
        for following in chats.chain(others).chain(sign_in) {
            following.abort();
        }
    }
}

/// Tells an app's server each time this machine is in another network.
async fn tell_network(network: Network, mut told: Started, to_server: mpsc::Sender<FromServer>) {
    let mut settings = network.follow_settings();
    loop {
        let identity = network.identity_for_apps().await;
        if identity != told.network {
            told.network = identity;
            let message = FromServer::App(app::Event::Started(told.clone()));
            if to_server.send(message).await.is_err() {
                return;
            }
        }

        if settings.changed().await.is_err() {
            return;
        }
    }
}

/// Sends an app's server the records that it follows. It hears of each record before the
/// answer that covers it.
async fn follow_store(
    mut following: FollowingStore,
    mut asked: mpsc::Receiver<StoreRequest>,
    to_server: mpsc::Sender<FromServer>,
) {
    loop {
        let (events, answer) = tokio::select! {
            biased;
            request = asked.recv() => match request {
                Some(StoreRequest::Follow { id, query }) => {
                    let (records, result) = match following.follow(query).await {
                        Ok(records) => (records, Ok(Reply::Done)),
                        Err(error) => (Vec::new(), Err(error)),
                    };
                    let events = records.into_iter().map(app::Event::Record);
                    (events.collect(), Some(FromServer::Answer { id, result }))
                }
                Some(StoreRequest::Unfollow { id, query }) => {
                    following.unfollow(&query);
                    let result = Ok(Reply::Done);
                    (Vec::new(), Some(FromServer::Answer { id, result }))
                }
                None => return,
            },
            events = following.next() => (events, None),
        };
        for message in events.into_iter().map(FromServer::App).chain(answer) {
            if to_server.send(message).await.is_err() {
                return;
            }
        }
    }
}

/// The rest only a person may do, so that no tool can approve its own call or change what
/// limits the agents.
fn may_app_ask(command: &Command) -> bool {
    match command {
        Command::StartChat(start) => {
            start.place == PlaceChoice::default()
                && start.limits == LimitChoices::default()
                && start.repository.is_none()
        }
        Command::ListChats { .. }
        | Command::SearchChats { .. }
        | Command::FollowChats { .. }
        | Command::ListHarnesses
        | Command::ListMachines
        | Command::ReadSettings
        | Command::FollowNetwork
        | Command::ListAccounts
        | Command::ListRoutes
        | Command::ListModels { .. }
        | Command::App(_)
        | Command::SetTags { .. }
        | Command::SetArchived { .. }
        | Command::SetRoute { .. }
        | Command::DeleteChat { .. }
        | Command::MoveChat { .. }
        | Command::SendPrompt { .. }
        | Command::WithdrawPrompt { .. }
        | Command::StopTurn { .. }
        | Command::StopOwnTurn { .. }
        | Command::SetOption { .. }
        | Command::Follow { .. }
        | Command::ReadEarlier { .. }
        | Command::Unfollow { .. } => true,
        Command::CreateNetwork { .. }
        | Command::LeaveNetwork
        | Command::Invite
        | Command::UpdateMachine { .. }
        | Command::ConfirmMachine { .. }
        | Command::JoinNetwork { .. }
        | Command::ConfirmNetwork
        | Command::ChangeSettings { .. }
        | Command::SetSecret(_)
        | Command::NetworkIdentity
        | Command::StartSignIn(_)
        | Command::SendSignInInput(_)
        | Command::CancelSignIn
        | Command::SignOut(_)
        | Command::CheckAccount { .. }
        | Command::ListRelays
        | Command::CheckCommandLogin { .. }
        | Command::ListHarnessSettings { .. }
        | Command::ListMcpServers
        | Command::Mcp(_)
        | Command::Git(_)
        | Command::Bao(_)
        | Command::Backup(_)
        | Command::ImportChats(_)
        | Command::SetLimits { .. }
        | Command::SetPlace { .. }
        | Command::Notifications(_)
        | Command::CloneAgain { .. }
        | Command::AnswerAgent { .. } => false,
    }
}

/// The chat of a command that only a machine with that chat can carry out.
fn asked_where_it_lives(command: &Command) -> Option<ChatId> {
    match command {
        Command::ReadEarlier { chat, .. }
        | Command::SendPrompt { chat, .. }
        | Command::WithdrawPrompt { chat, .. }
        | Command::StopTurn { chat, .. }
        | Command::StopOwnTurn { chat, .. }
        | Command::CloneAgain { chat }
        | Command::SetOption { chat, .. }
        | Command::SetRoute { chat, .. }
        | Command::SetArchived { chat, .. }
        | Command::SetLimits { chat, .. }
        | Command::SetTags { chat, .. }
        | Command::MoveChat { chat, .. }
        | Command::DeleteChat { chat }
        | Command::AnswerAgent { chat, .. } => Some(*chat),
        _ => None,
    }
}

enum PhoneMay<'a> {
    Ask,
    /// Only if a person at the phone may open the chat.
    AskOf(ChatId),
    Start(&'a StartChat),
    Never,
}

/// The rest is done on another machine, so that a lost phone gives nobody the accounts, the
/// secrets or a way to change the network.
fn may_phone_ask(command: &Command) -> PhoneMay<'_> {
    match command {
        Command::StartChat(start) => PhoneMay::Start(start),
        Command::ListChats { .. }
        | Command::SearchChats { .. }
        | Command::FollowChats { .. }
        | Command::Unfollow { .. }
        | Command::ListHarnesses
        | Command::ListMachines
        | Command::ReadSettings
        | Command::FollowNetwork
        | Command::ListRoutes
        | Command::ListModels { .. }
        | Command::App(
            app::Command::OpenChannel { .. }
            | app::Command::OpenPersonChannel { .. }
            | app::Command::Send { .. }
            | app::Command::CloseChannel { .. },
        )
        | Command::Notifications(
            notifications::Request::InFront { chat: None } | notifications::Request::NotInFront,
        ) => PhoneMay::Ask,
        Command::Follow { chat, .. }
        | Command::ReadEarlier { chat, .. }
        | Command::SendPrompt { chat, .. }
        | Command::WithdrawPrompt { chat, .. }
        | Command::StopTurn { chat, .. }
        | Command::StopOwnTurn { chat, .. }
        | Command::CloneAgain { chat }
        | Command::SetOption { chat, .. }
        | Command::SetRoute { chat, .. }
        | Command::SetArchived { chat, .. }
        | Command::SetPlace { chat, .. }
        | Command::SetLimits { chat, .. }
        | Command::SetTags { chat, .. }
        | Command::MoveChat { chat, .. }
        | Command::App(app::Command::OpenDesktop { chat })
        | Command::DeleteChat { chat }
        | Command::AnswerAgent { chat, .. }
        | Command::Notifications(notifications::Request::InFront { chat: Some(chat) }) => {
            PhoneMay::AskOf(*chat)
        }
        Command::Notifications(notifications::Request::SendTest)
        | Command::App(_)
        | Command::ListAccounts
        | Command::CreateNetwork { .. }
        | Command::LeaveNetwork
        | Command::Invite
        | Command::UpdateMachine { .. }
        | Command::ConfirmMachine { .. }
        | Command::JoinNetwork { .. }
        | Command::ConfirmNetwork
        | Command::ChangeSettings { .. }
        | Command::SetSecret(_)
        | Command::NetworkIdentity
        | Command::StartSignIn(_)
        | Command::SendSignInInput(_)
        | Command::CancelSignIn
        | Command::SignOut(_)
        | Command::CheckAccount { .. }
        | Command::ListRelays
        | Command::CheckCommandLogin { .. }
        | Command::ListHarnessSettings { .. }
        | Command::ListMcpServers
        | Command::Mcp(_)
        | Command::Git(_)
        | Command::Bao(_)
        | Command::Backup(_)
        | Command::ImportChats(_) => PhoneMay::Never,
    }
}

async fn answer_first(
    to_client: mpsc::Sender<FromServer>,
    id: u64,
    reply: Reply,
    then: impl Future<Output = ()>,
) {
    let result = Ok(reply);
    let sent = to_client.send(FromServer::Answer { id, result }).await;
    if sent.is_ok() {
        then.await;
    }
}

/// Nothing more is sent by the task once this returns.
async fn stop(task: Option<JoinHandle<()>>) {
    if let Some(task) = task {
        task.abort();
        let _ = task.await;
    }
}

fn pictures(joining: &Joining) -> Vec<Picture> {
    let pictures = joining.pictures().iter().map(|picture| Picture {
        number: picture.number,
        name: picture.name.to_owned(),
    });
    pictures.collect()
}

fn nobody_waits() -> CommandError {
    refusal(
        ErrorReason::Conflict,
        "The other machine is no longer waiting. Start again with a new code",
    )
}

fn no_desktop_here() -> CommandError {
    refusal(
        ErrorReason::InvalidRequest,
        "A desktop needs a connection of its own. Ask for it in the first request of a new one",
    )
}

fn protocol_error(received: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("it sent {received}"))
}

fn not_understood(error: &serde_json::Error) -> CommandError {
    refusal(
        ErrorReason::InvalidRequest,
        format!("This version of Mycelium Runtime does not understand the request: {error}"),
    )
}

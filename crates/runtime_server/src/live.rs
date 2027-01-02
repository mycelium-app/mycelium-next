//! Shows a client the chats that this machine may not keep, as another machine tells them.
//! Nothing of them is written here.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::poll_fn,
    pin::pin,
    task::Poll,
    time::Duration,
};

use futures_util::{
    StreamExt,
    future::join_all,
    stream::{FuturesOrdered, FuturesUnordered},
};
use runtime_protocol::{
    client::Client,
    command::{ChatSummary, Command, CommandError, ErrorReason, FollowFrom, FromServer, Reply},
    id::{ChatId, MachineId, Mark, Tag},
    log::Status,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::{Instant, sleep, sleep_until},
};

use crate::{
    blocking::blocking,
    chats::Chats,
    follow::Following,
    network::{Elsewhere, LiveNews, Network, out_of_contact, refused_by},
    reader::Reader,
    refusal::refusal,
};

const TRY_AGAIN_AFTER: Duration = Duration::from_secs(5);
const ASK_AGAIN_AFTER: Duration = Duration::from_millis(200);
/// A machine that has not got the chat says so at once. What takes longer was accepted.
const REFUSED_WITHIN: Duration = Duration::from_secs(1);
/// Each connection takes a part of what the other machine has for all of them.
const CLOSES_AFTER: Duration = Duration::from_secs(60);
/// How long a machine can take to hear that it was given a chat.
const SETTLES_WITHIN: Duration = Duration::from_secs(10);
/// How long the folder of a chat can take to its next machine.
const ARRIVES_WITHIN: Duration = Duration::from_secs(30 * 60);

/// One client's chat, wherever it is read.
pub enum Followed {
    Here(Box<Following>),
    Elsewhere(Box<LiveFollowing>),
}

impl Followed {
    /// Returns once the client or the chat is gone.
    pub async fn run(
        mut self,
        chats: Chats,
        reader: Reader,
        chat: ChatId,
        to_client: mpsc::Sender<FromServer>,
    ) {
        loop {
            self = match self {
                Self::Here(following) => {
                    let Some((seen, status)) = following.run().await else {
                        return;
                    };
                    Self::Elsewhere(Box::new(LiveFollowing {
                        reader: reader.clone(),
                        chat,
                        seen,
                        newest: seen,
                        status,
                        source: None,
                        to_client: to_client.clone(),
                    }))
                }
                Self::Elsewhere(following) => {
                    let Some(seen) = following.run(&chats).await else {
                        return;
                    };
                    let from = seen.map_or(FollowFrom::Start, FollowFrom::After);
                    let starts_over = FromServer::Rewound { chat, to: None };
                    if seen.is_none() && to_client.send(starts_over).await.is_err() {
                        return;
                    }

                    let here = chats.follow(reader.clone(), chat, from, to_client.clone());
                    let Ok((reply, followed)) = here.await else {
                        let _ = to_client.send(FromServer::ChatGone { chat }).await;
                        return;
                    };
                    if let Reply::Following {
                        status, progress, ..
                    } = reply
                    {
                        let told = FromServer::StatusChanged {
                            chat,
                            status,
                            waits_for: None,
                            progress,
                        };
                        let _ = to_client.send(told).await;
                    }

                    followed
                }
            };
        }
    }
}

/// Passes on what another machine says of one chat, and looks for the next one when that
/// machine goes.
pub struct LiveFollowing {
    reader: Reader,
    chat: ChatId,
    /// The newest entry that the client has.
    seen: Option<Mark>,
    /// The newest one that it ever had.
    newest: Option<Mark>,
    status: Status,
    source: Option<(MachineId, Elsewhere)>,
    to_client: mpsc::Sender<FromServer>,
}

impl LiveFollowing {
    /// Returns what to answer the client before running this.
    pub async fn begin(
        reader: Reader,
        chat: ChatId,
        from: FollowFrom,
        to_client: mpsc::Sender<FromServer>,
    ) -> Result<(Reply, Self), CommandError> {
        let (source, reply) = follow_elsewhere(reader.network(), chat, from).await?;
        let Reply::Following { status, .. } = reply else {
            return Err(not_an_answer());
        };
        let seen = match from {
            FollowFrom::After(mark) => Some(mark),
            FollowFrom::Start | FollowFrom::Newest(_) => None,
        };
        let following = Self {
            reader,
            chat,
            seen,
            newest: seen,
            status,
            source: Some(source),
            to_client,
        };
        Ok((reply, following))
    }

    /// Returns the newest entry that the client has once the chat is to be read here. `None`
    /// once the client is gone or may not open the chat any more.
    async fn run(mut self, chats: &Chats) -> Option<Option<Mark>> {
        let Some(mut news) = self.reader.network().follow_live() else {
            return Some(self.seen);
        };
        loop {
            match self.reader.may_open_elsewhere(self.chat) {
                None if self.can_go_on_here(chats).await => return Some(self.seen),
                Some(Err(_)) => {
                    self.send(FromServer::ChatGone { chat: self.chat }).await;
                    return None;
                }
                None | Some(Ok(())) => {}
            }

            let sources = self.reader.network().live_sources(self.chat);
            self.source
                .take_if(|(machine, _)| !sources.contains(machine));
            if self.source.is_none() && !self.go_on(&mut news).await {
                return None;
            }

            if !self.pass_on_until(&mut news).await {
                return None;
            }
        }
    }

    /// Whether the log here has all that the client had. That takes a while after this
    /// machine was allowed to have the chat. A chat that was deleted is not waited for.
    async fn can_go_on_here(&self, chats: &Chats) -> bool {
        if self.reader.network().owner_of(self.chat).is_none() {
            return true;
        }

        let (log, chat) = (chats.log(), self.chat);
        let Ok(state) = blocking(move || log.state(chat)).await else {
            return false;
        };
        let order = |mark: Mark| (mark.term, mark.position);
        self.newest.map(order) <= Some(order(state.newest))
    }

    /// Returns once there is news, the source is gone or it is time to look again. `false`
    /// once the client is gone.
    async fn pass_on_until(&mut self, news: &mut LiveNews) -> bool {
        let look_again = sleep(TRY_AGAIN_AFTER);
        let mut look_again = pin!(look_again);
        loop {
            let Some((_, source)) = &mut self.source else {
                return true;
            };
            let message = tokio::select! {
                message = source.messages.recv() => message,
                _ = news.next() => return true,
                () = &mut look_again => return true,
            };
            match &message {
                Some(FromServer::Entries { entries, .. }) => {
                    self.seen = entries.last().map(|entry| entry.mark()).or(self.seen);
                    self.newest = self.seen;
                }
                Some(FromServer::Rewound { .. }) => self.seen = None,
                Some(FromServer::StatusChanged { status, .. }) => self.status = *status,
                Some(FromServer::ChatGone { .. }) | None => {
                    self.source = None;
                    return true;
                }
                Some(_) => continue,
            }

            if let Some(message) = message
                && !self.send(message).await
            {
                return false;
            }
        }
    }

    /// Goes on at the next source. Without one the client hears that what it shows is not
    /// the newest, and this returns when it is time to try again. `false` once the client is
    /// gone.
    async fn go_on(&mut self, news: &mut LiveNews) -> bool {
        let from = self.seen.map_or(FollowFrom::Start, FollowFrom::After);
        let (chat, network) = (self.chat, self.reader.network().clone());
        match follow_elsewhere(&network, chat, from).await {
            Ok((source, reply)) => {
                self.source = Some(source);
                let Reply::Following {
                    status, progress, ..
                } = reply
                else {
                    self.source = None;
                    return true;
                };
                self.status = status;
                let starts_over = FromServer::Rewound { chat, to: None };
                if self.seen.is_none() && !self.send(starts_over).await {
                    return false;
                }

                self.send(FromServer::StatusChanged {
                    chat,
                    status,
                    waits_for: None,
                    progress,
                })
                .await
            }
            Err(error) => {
                let told = FromServer::StatusChanged {
                    chat,
                    status: self.status,
                    waits_for: Some(error.message),
                    progress: None,
                };
                if !self.send(told).await {
                    return false;
                }

                tokio::select! {
                    _ = news.next() => {}
                    () = sleep(TRY_AGAIN_AFTER) => {}
                    () = self.to_client.closed() => return false,
                }
                true
            }
        }
    }

    async fn send(&self, message: FromServer) -> bool {
        self.to_client.send(message).await.is_ok()
    }
}

/// Asks the machines that have the chat, and follows it at the first of them that can.
async fn follow_elsewhere(
    network: &Network,
    chat: ChatId,
    from: FollowFrom,
) -> Result<((MachineId, Elsewhere), Reply), CommandError> {
    let asked = network.live_sources(chat).into_iter().map(async |machine| {
        let follow = Command::Follow { chat, from };
        let (elsewhere, reply) = network.ask_elsewhere(&machine, follow).await?;
        Ok(((machine, elsewhere), reply))
    });
    let group = network.recorded_group(chat).flatten();
    first_of(asked, network.no_live_source(group)).await
}

/// Waits for all at once and returns the first in their order that succeeds. Otherwise it
/// fails as the last one did, or with `none` if there is none.
async fn first_of<T, F>(
    asked: impl Iterator<Item = F>,
    none: CommandError,
) -> Result<T, CommandError>
where
    F: Future<Output = Result<T, CommandError>>,
{
    let mut answers = asked.collect::<FuturesOrdered<_>>();
    let mut why = none;
    while let Some(answer) = answers.next().await {
        match answer {
            Ok(answer) => return Ok(answer),
            Err(error) => why = error,
        }
    }

    Err(why)
}

fn not_an_answer() -> CommandError {
    refusal(
        ErrorReason::Internal,
        "The machine that has this chat gave another answer than was asked for",
    )
}

type Answer = Result<Reply, CommandError>;

struct Asked {
    command: Command,
    at: Instant,
    answer: oneshot::Sender<Answer>,
}

/// What one client asks of chats that live elsewhere. What it asks of one chat goes there
/// in order, and no chat waits for another one.
pub struct AskElsewhere {
    reader: Reader,
    chats: HashMap<ChatId, mpsc::UnboundedSender<Asked>>,
}

impl AskElsewhere {
    pub fn new(reader: Reader) -> Self {
        Self {
            reader,
            chats: HashMap::new(),
        }
    }

    /// Asks in the order of the calls.
    pub fn ask(
        &mut self,
        chat: ChatId,
        command: Command,
    ) -> impl Future<Output = Answer> + Send + use<> {
        let to_chat = self.chats.entry(chat).or_insert_with(|| {
            let (to_chat, asked) = mpsc::unbounded_channel();
            tokio::spawn(ask_in_turn(self.reader.clone(), chat, asked));
            to_chat
        });
        let (answer, answered) = oneshot::channel();
        let at = Instant::now();
        let _ = to_chat.send(Asked {
            command,
            at,
            answer,
        });
        async { answered.await.unwrap_or_else(|_| Err(out_of_contact())) }
    }
}

/// Returns once the client is gone. While the chat is between two machines its first command
/// is asked again, and the others wait behind it. Every command may be sent twice.
async fn ask_in_turn(reader: Reader, chat: ChatId, mut asked: mpsc::UnboundedReceiver<Asked>) {
    let mut open: Option<(MachineId, Elsewhere)> = None;
    let mut waiting: BTreeMap<u64, Asked> = BTreeMap::new();
    let mut sent: JoinSet<(u64, Asked, Answer)> = JoinSet::new();
    let (mut count, mut is_open, mut is_settled) = (0, true, false);
    let mut next_at = Instant::now();
    while is_open || !waiting.is_empty() || !sent.is_empty() {
        tokio::select! {
            more = asked.recv(), if is_open => match more {
                Some(asked) => {
                    waiting.insert(count, asked);
                    count += 1;
                }
                None => is_open = false,
            },
            () = sleep(CLOSES_AFTER), if waiting.is_empty() && sent.is_empty() && open.is_some() => {
                open = None;
                is_settled = false;
            }
            Some(Ok((number, asked, answer))) = sent.join_next() => {
                is_settled = !is_unsettled(&reader, chat, &asked.command, &answer);
                if !is_settled && asked.at.elapsed() < settles_within(&reader, chat) {
                    waiting.insert(number, asked);
                    next_at = Instant::now() + ASK_AGAIN_AFTER;
                    continue;
                }

                let answer = match answer {
                    Ok(_) if !is_settled => Err(refusal(
                        ErrorReason::Unavailable,
                        "The machine that gets this chat has not deleted it yet. Try again",
                    )),
                    answer => answer,
                };
                let _ = asked.answer.send(answer);
                next_at = Instant::now();
            }
            () = sleep_until(next_at), if !waiting.is_empty() => {
                let Some((number, asked)) = waiting.pop_first() else {
                    continue;
                };
                let client = client_of(&reader, chat, &mut open).await;
                if !is_settled {
                    next_at = Instant::now() + REFUSED_WITHIN;
                }

                let client = match client {
                    Ok(client) => client,
                    Err(error) => {
                        sent.spawn(async move { (number, asked, Err(error)) });
                        continue;
                    }
                };
                let asking = client.request(asked.command.clone());
                sent.spawn(async move {
                    let answer = asking.await.map_err(refused_by);
                    drop(client);
                    (number, asked, answer)
                });
            }
        }
    }
}

/// A connection to a machine that has the chat: the one in `open`, or else a new one.
async fn client_of(
    reader: &Reader,
    chat: ChatId,
    open: &mut Option<(MachineId, Elsewhere)>,
) -> Result<Client, CommandError> {
    let network = reader.network();
    let sources = network.live_sources(chat);
    open.take_if(|(machine, open)| {
        while open.messages.try_recv().is_ok() {}
        open.messages.is_closed() || !sources.contains(machine)
    });
    if let Some((_, open)) = open {
        return Ok(open.client.clone());
    }

    let opening = sources.into_iter().map(async |machine| {
        let opened = network.open_elsewhere(&machine).await?;
        Ok((machine, opened))
    });
    let group = network.recorded_group(chat).flatten();
    let opened = first_of(opening, network.no_live_source(group)).await?;
    let client = opened.1.client.clone();
    *open = Some(opened);
    Ok(client)
}

/// Whether the answer is one that a chat gives only while it is between two machines.
fn is_unsettled(reader: &Reader, chat: ChatId, command: &Command, answer: &Answer) -> bool {
    let network = reader.network();
    let is_between = network.is_arriving(chat) || network.owner_of(chat) == network.machine();
    let may_change = match answer {
        Ok(_) => matches!(command, Command::DeleteChat { .. }),
        Err(error) => match error.reason {
            ErrorReason::ChatNotFound => true,
            ErrorReason::Unavailable => is_between,
            _ => false,
        },
    };
    may_change && matches!(reader.may_open_elsewhere(chat), Some(Ok(())))
}

fn settles_within(reader: &Reader, chat: ChatId) -> Duration {
    if reader.network().is_arriving(chat) {
        ARRIVES_WITHIN
    } else {
        SETTLES_WITHIN
    }
}

/// The chats with these tags that live elsewhere, as far as machines answer in time.
pub async fn list_elsewhere(reader: &Reader, tags: &BTreeSet<Tag>) -> Vec<ChatSummary> {
    let network = reader.network();
    let asked = reader.live_lists().into_iter().map(async |machine| {
        let command = Command::ListChats { tags: tags.clone() };
        let answer = network.ask_elsewhere(&machine, command).await;
        (machine, answer)
    });
    let mut found = BTreeMap::new();
    for (machine, answer) in join_all(asked).await {
        let Ok((_, Reply::Chats(chats))) = answer else {
            continue;
        };
        for listed in chats {
            let network = reader.network();
            if network.is_live_on(&machine, &listed, reader) {
                found.insert(listed.chat, listed);
            }
        }
    }

    found.into_values().collect()
}

/// Tells one client of the chats with some tags that live elsewhere. Each is told as a change
/// to the list that the client has of this machine.
pub struct LiveList {
    reader: Reader,
    tags: BTreeSet<Tag>,
    known: BTreeMap<ChatId, ChatSummary>,
    sources: BTreeMap<MachineId, Elsewhere>,
    to_client: mpsc::Sender<FromServer>,
}

impl LiveList {
    pub fn new(reader: Reader, tags: BTreeSet<Tag>, to_client: mpsc::Sender<FromServer>) -> Self {
        Self {
            reader,
            tags,
            known: BTreeMap::new(),
            sources: BTreeMap::new(),
            to_client,
        }
    }

    /// Returns once the client is gone.
    pub async fn run(mut self) {
        let mut settings = self.reader.network().follow_settings();
        loop {
            if let Some(news) = self.reader.network().follow_live() {
                self.tell_while_in_network(news).await;
            } else if settings.changed().await.is_err() {
                return;
            }

            if self.to_client.is_closed() {
                return;
            }
        }
    }

    async fn tell_while_in_network(&mut self, mut news: LiveNews) {
        let network = self.reader.network().clone();
        let tags = self.tags.clone();
        let open = async |machine: MachineId| {
            let listing = Command::FollowChats { tags: tags.clone() };
            let opened = network.ask_elsewhere(&machine, listing).await;
            (machine, opened)
        };
        let mut opening = FuturesUnordered::new();
        let mut being_opened = BTreeSet::new();
        loop {
            if !self.drop_gone().await {
                return;
            }

            let wanted = self.reader.live_lists();
            self.sources.retain(|machine, _| wanted.contains(machine));
            for machine in wanted {
                let is_open = self.sources.contains_key(&machine);
                if !is_open && being_opened.insert(machine.clone()) {
                    opening.push(open(machine));
                }
            }

            let mut lacks_some = false;
            let try_again = sleep(TRY_AGAIN_AFTER);
            let mut try_again = pin!(try_again);
            loop {
                tokio::select! {
                    more = news.next() => match more {
                        true => break,
                        false => return,
                    },
                    Some((machine, opened)) = opening.next() => {
                        being_opened.remove(&machine);
                        let Ok((opened, Reply::Chats(chats))) = opened else {
                            lacks_some = true;
                            continue;
                        };
                        self.sources.insert(machine.clone(), opened);
                        for listed in chats {
                            if !self.tell(&machine, listed).await {
                                return;
                            }
                        }
                    }
                    (machine, message) = next_message(&mut self.sources) => match message {
                        Some(FromServer::ChatChanged(listed)) => {
                            if !self.tell(&machine, listed).await {
                                return;
                            }
                        }
                        Some(_) => {}
                        None => {
                            self.sources.remove(&machine);
                            lacks_some = true;
                        }
                    },
                    () = &mut try_again, if lacks_some => break,
                }
            }
        }
    }

    /// `false` once the client is gone.
    async fn tell(&mut self, machine: &MachineId, listed: ChatSummary) -> bool {
        let network = self.reader.network();
        let before = self.known.get(&listed.chat);
        let is_listed = listed.tags.is_superset(&self.tags);
        let is_news = before != Some(&listed) && (before.is_some() || is_listed);
        if !is_news || !network.is_live_on(machine, &listed, &self.reader) {
            return true;
        }

        if is_listed {
            self.known.insert(listed.chat, listed.clone());
        } else {
            self.known.remove(&listed.chat);
        }

        self.send(FromServer::ChatChanged(listed)).await
    }

    /// Forgets the chats that do not live elsewhere any more. This machine's own list tells
    /// of those that are open here. `false` once the client is gone.
    async fn drop_gone(&mut self) -> bool {
        let chats: Vec<_> = self.known.keys().copied().collect();
        for chat in chats {
            let may_open = self.reader.may_open_elsewhere(chat);
            if matches!(may_open, Some(Ok(()))) {
                continue;
            }

            self.known.remove(&chat);
            let is_deleted = self.reader.network().owner_of(chat).is_none();
            let is_gone = may_open.is_some() || is_deleted;
            if is_gone && !self.send(FromServer::ChatGone { chat }).await {
                return false;
            }
        }

        true
    }

    async fn send(&self, message: FromServer) -> bool {
        self.to_client.send(message).await.is_ok()
    }
}

/// `None` in place of a message once that machine's connection has ended. Never returns
/// without a machine.
async fn next_message(
    sources: &mut BTreeMap<MachineId, Elsewhere>,
) -> (MachineId, Option<FromServer>) {
    poll_fn(|context| {
        for (machine, source) in sources.iter_mut() {
            if let Poll::Ready(message) = source.messages.poll_recv(context) {
                return Poll::Ready((machine.clone(), message));
            }
        }

        Poll::Pending
    })
    .await
}

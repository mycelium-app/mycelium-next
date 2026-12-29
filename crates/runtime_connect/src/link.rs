//! The connection to Runtime, kept up while the server restarts.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    time::Duration,
};

use runtime_protocol::{
    client::{Client, ConnectError, RequestError},
    command::{Command, CommandError, ErrorReason, FollowFrom, FromServer, Reply},
    id::{ChatId, Mark, Position},
};
use tokio::{
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinSet,
    time::{Instant, sleep, timeout_at},
};

const RETRY_EVERY: Duration = Duration::from_millis(250);
/// How long commands wait for a server that went away before they fail.
const GIVE_UP_AFTER: Duration = Duration::from_secs(30);

pub const NOT_RUNNING: &str = "Mycelium Runtime is not running on this computer. \
     Start it with `runtime_server`, then try again.";

/// Something the server said, or the answer to the command sent with `tag`.
pub enum News<T> {
    Answer {
        tag: T,
        result: Result<Reply, CommandError>,
    },
    Server(FromServer),
    /// The server does not follow this chat any more.
    Unfollowed {
        chat: ChatId,
        error: CommandError,
    },
    /// The server has been away for so long that awaited commands fail. Comes
    /// again until the server is back.
    Away,
    /// The running server cannot be used any more.
    Lost(ConnectError),
}

/// Starts the link. It ends when the sender is dropped and every command has its answer.
///
/// Commands reach the server in the order they are sent, again after a lost
/// connection. The entries of a followed chat arrive once each and in order.
/// A chat that was rewound has to be followed again.
///
/// While the server is away, a command fails after a time if `is_awaited` says
/// so of its tag. The others wait until the server is back.
pub async fn start<T: Send + 'static>(
    socket: PathBuf,
    is_awaited: fn(&T) -> bool,
) -> Result<(UnboundedSender<(Command, T)>, UnboundedReceiver<News<T>>), ConnectError> {
    let connection = Client::connect(&socket).await?;
    let (commands, to_send) = mpsc::unbounded_channel();
    let (news, received) = mpsc::unbounded_channel();
    let link = Link {
        socket,
        is_awaited,
        news,
        waiting: BTreeMap::new(),
        last_key: 0,
        followed: HashMap::new(),
    };
    tokio::spawn(link.run(connection, to_send));
    Ok((commands, received))
}

type Connection = (Client, UnboundedReceiver<FromServer>);
type Answers = JoinSet<(Key, Result<Reply, RequestError>)>;

#[derive(Clone, Copy)]
enum Key {
    Command(u64),
    FollowAgain(ChatId),
}

struct Link<T> {
    socket: PathBuf,
    is_awaited: fn(&T) -> bool,
    news: UnboundedSender<News<T>>,
    waiting: BTreeMap<u64, (Command, T)>,
    last_key: u64,
    /// The last entry passed on of each followed chat.
    followed: HashMap<ChatId, Option<Mark>>,
}

impl<T> Link<T> {
    async fn run(
        mut self,
        mut connection: Connection,
        mut to_send: UnboundedReceiver<(Command, T)>,
    ) {
        loop {
            let finished = self.talk(connection, &mut to_send).await;
            if finished {
                return;
            }

            connection = match self.reconnect(&mut to_send).await {
                Ok(Some(connection)) => connection,
                Ok(None) => return,
                Err(error) => {
                    self.fail_waiting(&error.to_string(), |_| true);
                    let _ = self.news.send(News::Lost(error));
                    return;
                }
            };
        }
    }

    /// Returns `true` when there is nothing left to do, and `false` when the
    /// connection was lost.
    async fn talk(
        &mut self,
        (client, mut messages): Connection,
        to_send: &mut UnboundedReceiver<(Command, T)>,
    ) -> bool {
        let mut answers = Answers::new();
        let followed = self.followed.iter();
        for (chat, last) in followed.filter(|(chat, _)| !self.waits_to_follow(**chat)) {
            let from = last.map_or(FollowFrom::Start, FollowFrom::After);
            let command = Command::Follow { chat: *chat, from };
            ask(&mut answers, &client, Key::FollowAgain(*chat), command);
        }

        for (key, (command, _)) in &self.waiting {
            ask(&mut answers, &client, Key::Command(*key), command.clone());
        }

        let mut open = true;
        while open || !self.waiting.is_empty() {
            tokio::select! {
                message = messages.recv() => match message {
                    Some(message) => self.pass_on(message),
                    None => return false,
                },
                Some(answer) = answers.join_next() => {
                    let (key, result) = answer.expect("a request does not panic");
                    match result {
                        Ok(reply) => self.answered(key, Ok(reply)),
                        Err(RequestError::Refused(error)) => self.answered(key, Err(error)),
                        Err(RequestError::Disconnected) => {}
                    }
                }
                command = to_send.recv(), if open => match command {
                    Some((command, tag)) => {
                        let key = self.keep(command.clone(), tag);
                        ask(&mut answers, &client, Key::Command(key), command);
                    }
                    None => open = false,
                },
            }
        }

        true
    }

    async fn reconnect(
        &mut self,
        to_send: &mut UnboundedReceiver<(Command, T)>,
    ) -> Result<Option<Connection>, ConnectError> {
        let give_up_at = Instant::now() + GIVE_UP_AFTER;
        loop {
            match Client::connect(&self.socket).await {
                Ok(connection) => return Ok(Some(connection)),
                Err(error @ ConnectError::DifferentVersion { .. }) => return Err(error),
                Err(ConnectError::NotRunning(_) | ConnectError::Failed(_)) => {}
            }

            let retry_at = Instant::now() + RETRY_EVERY;
            while let Ok(command) = timeout_at(retry_at, to_send.recv()).await {
                let Some((command, tag)) = command else {
                    if self.waiting.is_empty() {
                        return Ok(None);
                    }

                    sleep(RETRY_EVERY).await;
                    break;
                };
                self.keep(command, tag);
            }

            if Instant::now() >= give_up_at {
                self.fail_waiting(NOT_RUNNING, self.is_awaited);
                let _ = self.news.send(News::Away);
            }
        }
    }

    fn keep(&mut self, command: Command, tag: T) -> u64 {
        match &command {
            Command::Follow { chat, from } => {
                let last = match from {
                    FollowFrom::After(mark) => Some(*mark),
                    FollowFrom::Start | FollowFrom::Newest(_) => None,
                };
                self.followed.insert(*chat, last);
            }
            Command::Unfollow { chat } => {
                self.followed.remove(chat);
            }
            _ => {}
        }

        self.last_key += 1;
        self.waiting.insert(self.last_key, (command, tag));
        self.last_key
    }

    fn answered(&mut self, key: Key, result: Result<Reply, CommandError>) {
        match key {
            Key::Command(key) => {
                let Some((command, tag)) = self.waiting.remove(&key) else {
                    return;
                };
                if let (Command::Follow { chat, .. }, Err(_)) = (&command, &result)
                    && !self.waits_to_follow(*chat)
                {
                    self.followed.remove(chat);
                }

                let _ = self.news.send(News::Answer { tag, result });
            }
            Key::FollowAgain(chat) => {
                if let Err(error) = result
                    && !self.waits_to_follow(chat)
                {
                    self.followed.remove(&chat);
                    let _ = self.news.send(News::Unfollowed { chat, error });
                }
            }
        }
    }

    fn waits_to_follow(&self, followed: ChatId) -> bool {
        self.waiting.values().any(
            |(command, _)| matches!(command, Command::Follow { chat, .. } if *chat == followed),
        )
    }

    fn pass_on(&mut self, message: FromServer) {
        let message = match message {
            FromServer::Entries { chat, mut entries } => {
                let Some(last) = self.followed.get_mut(&chat) else {
                    return;
                };
                entries.retain(|entry| {
                    let expected = last.map_or(Position::FIRST, |last| last.position.next());
                    let is_next = entry.position == expected;
                    if is_next {
                        *last = Some(entry.mark());
                    }

                    is_next
                });
                if entries.is_empty() {
                    return;
                }

                FromServer::Entries { chat, entries }
            }
            FromServer::ChatGone { chat } | FromServer::Rewound { chat, .. } => {
                self.followed.remove(&chat);
                message
            }
            other => other,
        };
        let _ = self.news.send(News::Server(message));
    }

    fn fail_waiting(&mut self, message: &str, which: fn(&T) -> bool) {
        let waiting = self.waiting.iter();
        let failed = waiting.filter(|(_, (_, tag))| which(tag));
        for key in failed.map(|(key, _)| *key).collect::<Vec<_>>() {
            let error = CommandError {
                reason: ErrorReason::Unavailable,
                message: message.to_owned(),
            };
            self.answered(Key::Command(key), Err(error));
        }
    }
}

fn ask(answers: &mut Answers, client: &Client, key: Key, command: Command) {
    let answer = client.request(command);
    answers.spawn(async move { (key, answer.await) });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeSet;

    use runtime_protocol::{
        command::{FromClient, VERSION},
        id::PromptId,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_awaited_command_fails_when_the_server_stays_away() {
        let folder = tempfile::TempDir::new().unwrap();
        let socket = folder.path().join("socket");
        let listener = UnixListener::bind(&socket).unwrap();
        let greet = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await.unwrap();
            let hello: FromClient = serde_json::from_str(&line).unwrap();
            assert_eq!(hello, FromClient::Hello { version: VERSION });
            let hello = FromServer::Hello { version: VERSION };
            let line = serde_json::to_string(&hello).unwrap() + "\n";
            stream.write_all(line.as_bytes()).await.unwrap();
        };
        let ((), link) = tokio::join!(greet, start(socket, |tag| *tag == "list"));
        let (commands, mut news) = link.unwrap();
        drop(listener);
        let asked_at = Instant::now();

        let tags = BTreeSet::new();
        let (chat, prompt) = (ChatId::generate(), PromptId::generate());
        commands
            .send((Command::StopTurn { chat, prompt }, "stop"))
            .unwrap();
        commands
            .send((Command::ListChats { tags }, "list"))
            .unwrap();

        let Some(News::Answer { tag, result }) = news.recv().await else {
            panic!("expected an answer");
        };
        assert_eq!(
            (tag, result.unwrap_err().message.as_str()),
            ("list", NOT_RUNNING)
        );
        assert!(asked_at.elapsed() >= GIVE_UP_AFTER);
        assert!(matches!(news.recv().await, Some(News::Away)));
    }
}

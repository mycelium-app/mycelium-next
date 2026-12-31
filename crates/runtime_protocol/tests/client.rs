#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use runtime_protocol::{
    client::{Client, ConnectError, RequestError},
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    id::{ChatId, PromptId},
    log::Status,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

struct Server(BufReader<UnixStream>);

impl Server {
    async fn receive(&mut self) -> FromClient {
        let mut line = String::new();
        self.0.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn receive_request(&mut self) -> u64 {
        match self.receive().await {
            FromClient::Request { id, .. } => id,
            other => panic!("expected a request, got {other:?}"),
        }
    }

    async fn send(&mut self, message: FromServer) {
        let line = serde_json::to_string(&message).unwrap() + "\n";
        self.0.write_all(line.as_bytes()).await.unwrap();
    }
}

async fn accept(listener: &UnixListener, version: u32) -> Server {
    let (stream, _) = listener.accept().await.unwrap();
    let mut server = Server(BufReader::new(stream));
    assert_eq!(
        server.receive().await,
        FromClient::Hello { version: VERSION }
    );
    server.send(FromServer::Hello { version }).await;
    server
}

fn list_chats() -> Command {
    Command::ListChats {
        tags: BTreeSet::new(),
    }
}

#[test]
fn a_search_without_tags_reads_and_writes_as_before_there_were_any() {
    let before = r#"{"search_chats":{"text":"harbour","limit":200}}"#;

    let search: Command = serde_json::from_str(before).unwrap();

    let without_tags = Command::SearchChats {
        text: "harbour".to_owned(),
        tags: BTreeSet::new(),
        limit: 200,
    };
    assert_eq!(search, without_tags);
    assert_eq!(serde_json::to_string(&search).unwrap(), before);
}

#[tokio::test]
async fn an_answer_arrives_after_every_message_before_it() {
    const WAITING: usize = 10_000;
    let (here, there) = tokio::io::duplex(256);
    let serve = async {
        let (reader, mut writer) = tokio::io::split(there);
        let mut lines = BufReader::new(reader).lines();
        let mut send = async |message: FromServer| {
            let line = serde_json::to_string(&message).unwrap() + "\n";
            writer.write_all(line.as_bytes()).await.unwrap();
        };
        lines.next_line().await.unwrap().unwrap();
        send(FromServer::Hello { version: VERSION }).await;
        for _ in 0..WAITING {
            send(FromServer::NetworkChanged).await;
        }

        let request = lines.next_line().await.unwrap().unwrap();
        let FromClient::Request { id, .. } = serde_json::from_str(&request).unwrap() else {
            panic!("expected a request, got {request}");
        };
        let result = Ok(Reply::Done);
        send(FromServer::Answer { id, result }).await;
    };
    let ask = async {
        let (reader, writer) = tokio::io::split(here);
        let (messages, mut received) = tokio::sync::mpsc::unbounded_channel();
        let on_message = move |message| messages.send(message).unwrap();
        let client = Client::over(reader, writer, on_message).await.unwrap();
        assert_eq!(client.request(list_chats()).await.unwrap(), Reply::Done);
        let mut before_the_answer = 0;
        while received.try_recv().is_ok() {
            before_the_answer += 1;
        }

        assert_eq!(before_the_answer, WAITING);
    };

    tokio::join!(serve, ask);
}

#[tokio::test]
async fn a_request_fails_when_only_the_way_to_the_server_is_lost() {
    let (reader, mut to_client) = tokio::io::duplex(256);
    let (writer, from_client) = tokio::io::duplex(256);
    let hello = serde_json::to_string(&FromServer::Hello { version: VERSION }).unwrap() + "\n";
    to_client.write_all(hello.as_bytes()).await.unwrap();
    let client = Client::over(reader, writer, |_| {}).await.unwrap();

    drop(from_client);

    let failed = client.request(list_chats()).await;
    assert!(matches!(failed, Err(RequestError::Disconnected)));
}

#[tokio::test]
async fn answers_reach_the_request_they_belong_to_in_any_order() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let chat = ChatId::generate();
    let serve = async {
        let mut server = accept(&listener, VERSION).await;
        let first = server.receive_request().await;
        let second = server.receive_request().await;
        let refusal = CommandError {
            reason: ErrorReason::ChatNotFound,
            message: "This chat was deleted".to_owned(),
        };
        server
            .send(FromServer::Answer {
                id: second,
                result: Err(refusal),
            })
            .await;
        server
            .send(FromServer::StatusChanged {
                chat,
                status: Status::Idle,
                waits_for: None,
                progress: None,
            })
            .await;
        server
            .send(FromServer::Answer {
                id: first,
                result: Ok(Reply::Done),
            })
            .await;
        server
    };
    let ask = async {
        let (client, mut messages) = Client::connect(&socket).await.unwrap();
        let answers = tokio::join!(
            biased;
            client.request(list_chats()),
            client.request(Command::DeleteChat { chat }),
        );
        (answers, messages.recv().await)
    };

    let (_server, ((first, second), message)) = tokio::join!(serve, ask);

    assert_eq!(first.unwrap(), Reply::Done);
    assert_eq!(second.unwrap_err().to_string(), "This chat was deleted");
    assert!(matches!(message, Some(FromServer::StatusChanged { .. })));
}

#[tokio::test]
async fn commands_arrive_in_the_order_they_were_requested() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let chat = ChatId::generate();
    let (mut server, connected) =
        tokio::join!(accept(&listener, VERSION), Client::connect(&socket));
    let (client, _messages) = connected.unwrap();

    let first = client.request(Command::StopTurn {
        chat,
        prompt: PromptId::generate(),
    });
    let second = client.request(list_chats());
    drop((second, first));

    let received = [server.receive().await, server.receive().await];
    assert!(matches!(
        &received,
        [
            FromClient::Request {
                command: Command::StopTurn { .. },
                ..
            },
            FromClient::Request {
                command: Command::ListChats { .. },
                ..
            },
        ]
    ));
}

#[tokio::test]
async fn a_lost_connection_fails_open_and_later_requests() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let serve = async {
        let mut server = accept(&listener, VERSION).await;
        server.receive_request().await;
    };
    let ask = async {
        let (client, mut messages) = Client::connect(&socket).await.unwrap();
        let open = client.request(list_chats()).await;
        let closed = messages.recv().await.is_none();
        (open, closed, client.request(list_chats()).await)
    };

    let ((), (open, closed, later)) = tokio::join!(serve, ask);

    assert!(matches!(open, Err(RequestError::Disconnected)));
    assert!(closed);
    assert!(matches!(later, Err(RequestError::Disconnected)));
}

#[tokio::test]
async fn a_different_version_is_refused_and_says_which_server_it_was() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();

    let (_server, connected) =
        tokio::join!(accept(&listener, VERSION + 1), Client::connect(&socket));

    let Err(ConnectError::DifferentVersion { server, process }) = connected else {
        panic!("connected to a different version");
    };
    assert_eq!(server, VERSION + 1);
    assert_eq!(process, i32::try_from(std::process::id()).ok());
}

#[tokio::test]
async fn a_server_that_stops_before_its_hello_is_a_failed_connection() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let listener = UnixListener::bind(&socket).unwrap();
    let stop = async {
        let (stream, _) = listener.accept().await.unwrap();
        Server(BufReader::new(stream)).receive().await
    };

    let (_hello, connected) = tokio::join!(stop, Client::connect(&socket));

    assert!(matches!(connected, Err(ConnectError::Failed(_))));
}

#[tokio::test(start_paused = true)]
async fn a_server_that_stays_silent_is_a_failed_connection() {
    let folder = TempDir::new().unwrap();
    let socket = folder.path().join("socket");
    let _listener = UnixListener::bind(&socket).unwrap();

    let connected = Client::connect(&socket).await;

    assert!(matches!(connected, Err(ConnectError::Failed(_))));
}

#[tokio::test]
async fn says_when_the_server_is_not_running() {
    let folder = TempDir::new().unwrap();

    let connected = Client::connect(&folder.path().join("socket")).await;

    assert!(matches!(connected, Err(ConnectError::NotRunning(_))));
}

#[test]
fn a_status_says_what_a_message_waits_for_only_if_it_waits() {
    let chat = ChatId::generate();
    let status = Status::Idle;
    let from_earlier = serde_json::json!({ "status_changed": { "chat": chat, "status": status } });
    let without_a_wait = FromServer::StatusChanged {
        chat,
        status,
        waits_for: None,
        progress: None,
    };

    let read: FromServer = serde_json::from_value(from_earlier.clone()).unwrap();

    assert_eq!(read, without_a_wait);
    assert_eq!(serde_json::to_value(without_a_wait).unwrap(), from_earlier);
}

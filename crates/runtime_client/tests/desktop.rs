#![allow(clippy::unwrap_used)]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    sync::mpsc,
    thread,
};

use runtime_client::{
    Connection,
    app::testing::pretend,
    desktop::{Desktop, Update},
};
use runtime_protocol::{
    app,
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    desktop::{Command as Asked, Event, Frame, Input, Request, State},
    id::{AppId, ChatId},
    settings::Role,
};
use serde::{Serialize, de::DeserializeOwned};
use tempfile::TempDir;

/// The connection of a client that wants a desktop, as the server has it.
struct Client(BufReader<UnixStream>);

impl Client {
    fn say(&mut self, message: &impl Serialize) {
        let line = serde_json::to_string(message).unwrap();
        writeln!(self.0.get_mut(), "{line}").unwrap();
    }

    fn hear<T: DeserializeOwned>(&mut self) -> Option<T> {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        (!line.is_empty()).then(|| serde_json::from_str(&line).unwrap())
    }

    fn answer(&mut self, result: Result<Reply, CommandError>) {
        self.say(&FromServer::Answer { id: 1, result });
    }
}

/// Greets every client, and gives back those that ask for a desktop with the chat.
fn listen(socket: &Path) -> mpsc::Receiver<(Client, ChatId)> {
    let listener = UnixListener::bind(socket).unwrap();
    let (found, clients) = mpsc::channel();
    thread::spawn(move || {
        for client in listener.incoming() {
            let mut client = Client(BufReader::new(client.unwrap()));
            let found = found.clone();
            thread::spawn(move || {
                client.say(&FromServer::Hello { version: VERSION });
                while let Some(message) = client.hear::<FromClient>() {
                    if let FromClient::Request {
                        command: Command::App(app::Command::OpenDesktop { chat }),
                        ..
                    } = message
                    {
                        let _ = found.send((client, chat));
                        return;
                    }
                }
            });
        }
    });
    clients
}

fn opened() -> (TempDir, Connection, Desktop, Client) {
    let folder = tempfile::tempdir().unwrap();
    let socket = folder.path().join("server.sock");
    let clients = listen(&socket);
    let (connection, mut updates) = runtime_client::open(socket, "/nowhere".into()).unwrap();
    while !matches!(
        updates.blocking_recv().unwrap(),
        runtime_client::Update::Connected
    ) {}

    let chat = ChatId::generate();
    let desktop = connection.desktop(chat);
    let (client, asked) = clients.recv().unwrap();
    assert_eq!(asked, chat);
    (folder, connection, desktop, client)
}

#[test]
fn a_desktop_shows_its_state_and_newest_frame_and_takes_input() {
    let (_folder, _connection, mut desktop, mut client) = opened();
    client.answer(Ok(Reply::Done));
    let state = State::Idle;
    let has_control = false;
    for shade in [1, 2] {
        client.say(&Event::Frame {
            width: 2,
            height: 1,
        });
        client.0.get_mut().write_all(&[shade; 8]).unwrap();
    }

    client.say(&Event::State {
        state: state.clone(),
        has_control,
    });

    let update = desktop.updates.blocking_recv().unwrap();
    assert_eq!(update, Update::State { state, has_control });
    let newest = Frame {
        width: 2,
        height: 1,
        pixels: vec![2; 8].into(),
    };
    assert!(*desktop.frames.borrow_and_update() == Some(newest));

    let requests = [
        Request::Command(Asked::TakeOver),
        Request::Input(Input::Key {
            keysym: 0x61,
            down: true,
        }),
    ];
    for request in requests {
        desktop.requests.send(request).unwrap();
        assert_eq!(client.hear(), Some(request));
    }

    drop(desktop);
    assert_eq!(client.hear::<Request>(), None);
}

#[test]
fn a_refused_desktop_says_why_and_ends() {
    let (_folder, _connection, mut desktop, mut client) = opened();
    let refused = CommandError {
        reason: ErrorReason::Unavailable,
        message: "orion is out of reach".to_owned(),
    };
    client.answer(Err(refused.clone()));

    let update = desktop.updates.blocking_recv();
    assert_eq!(update, Some(Update::Refused(refused)));
    assert_eq!(desktop.updates.blocking_recv(), None);
}

#[test]
fn a_lost_connection_ends_the_desktop() {
    let (_folder, _connection, mut desktop, mut client) = opened();
    client.answer(Ok(Reply::Done));
    drop(client);
    assert_eq!(desktop.updates.blocking_recv(), None);
}

#[tokio::test]
async fn a_test_plays_the_desktop_that_a_server_opens() {
    let runtime = pretend();
    let atlas = runtime.add_machine("atlas", Role::ControlPlane);
    let (server, _messages) = runtime.start_server(&AppId::new("workspaces"), &atlas);
    let chat = ChatId::generate();
    assert!(server.desktop(chat).await.is_err());

    let mut desktops = runtime.serve_desktops();
    let desktop = server.desktop(chat).await.unwrap();
    let served = desktops.recv().await.unwrap();
    assert_eq!(served.chat, chat);

    drop(desktop);
    served.updates.closed().await;
}

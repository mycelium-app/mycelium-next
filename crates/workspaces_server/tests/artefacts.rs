#![allow(clippy::unwrap_used)]

mod support;
#[allow(dead_code)]
#[path = "support/world.rs"]
mod world;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use artefacts_client::{Address, Content, Target};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::SinkExt;
use runtime_protocol::{mcp::Secret, settings::Role};
use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, handshake::derive_accept_key, protocol::Role as SocketRole},
};
use uuid::Uuid;
use workspaces_protocol::{
    artefacts::{Reply as Shown, Request as Ask, State},
    message::{Reply, Request, ToWindow},
};
use world::{Window, World};

type Socket = WebSocketStream<TcpStream>;

/// Plays Mycelium Artefacts for whoever has the token `token-1`.
struct Service {
    address: Address,
    answers: Arc<Mutex<HashMap<&'static str, Vec<u8>>>>,
    asked: Arc<Mutex<Vec<String>>>,
    /// The bytes of the last request that had some.
    uploaded: Arc<Mutex<Vec<u8>>>,
    /// The first connection that follows changes.
    socket: oneshot::Receiver<Socket>,
}

impl Service {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let answers: Arc<Mutex<HashMap<_, _>>> = Arc::default();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let uploaded: Arc<Mutex<Vec<u8>>> = Arc::default();
        let (opened, socket) = oneshot::channel();
        let service = Self {
            address: address.parse().unwrap(),
            answers: answers.clone(),
            asked: asked.clone(),
            uploaded: uploaded.clone(),
            socket,
        };
        for list in [
            "/api/artefacts",
            "/api/pages",
            "/api/collections",
            "/api/connections",
            "/api/access-requests",
        ] {
            service.answer_with(list, "[]");
        }

        tokio::spawn(async move {
            let mut opened = Some(opened);
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let head = read_head(&mut stream).await;
                let line = head.lines().next().unwrap().to_owned();
                let path = line.split(' ').nth(1).unwrap().to_owned();
                asked.lock().unwrap().push(line);
                let length = header(&head, "content-length");
                let length = length.map_or(0, |length| length.parse().unwrap());
                if length > 0 {
                    let mut body = vec![0; length];
                    stream.read_exact(&mut body).await.unwrap();
                    *uploaded.lock().unwrap() = body;
                }

                if header(&head, "authorization") != Some("Bearer token-1") {
                    refuse(stream, "401 Unauthorized").await;
                } else if path == "/api/live" {
                    match opened.take() {
                        Some(opened) => {
                            let socket = accept_socket(stream, &head).await;
                            assert!(opened.send(socket).is_ok());
                        }
                        None => refuse(stream, "404 Not Found").await,
                    }
                } else {
                    let answer = answers.lock().unwrap().get(path.as_str()).cloned();
                    match answer {
                        Some(body) => respond(stream, "200 OK", &body).await,
                        None => refuse(stream, "404 Not Found").await,
                    }
                }
            }
        });
        service
    }

    fn answer_with(&self, path: &'static str, body: impl Into<Vec<u8>>) {
        self.answers.lock().unwrap().insert(path, body.into());
    }

    fn connect(&self, token: &str) -> Request {
        Request::Artefacts(Ask::Connect {
            address: self.address.clone(),
            token: Secret::new(token),
        })
    }
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut read = Vec::new();
    while !read.ends_with(b"\r\n\r\n") {
        read.push(stream.read_u8().await.unwrap());
    }

    String::from_utf8(read).unwrap()
}

fn header<'a>(head: &'a str, wanted: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case(wanted).then_some(value)
    })
}

async fn respond(mut stream: TcpStream, status: &str, body: &[u8]) {
    let length = body.len();
    let head =
        format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn refuse(stream: TcpStream, status: &str) {
    respond(stream, status, br#"{"code":"no","message":"No"}"#).await;
}

async fn accept_socket(mut stream: TcpStream, head: &str) -> Socket {
    let key = header(head, "sec-websocket-key").unwrap();
    let accept = derive_accept_key(key.as_bytes());
    let answer = format!(
        "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(answer.as_bytes()).await.unwrap();
    WebSocketStream::from_raw_socket(stream, SocketRole::Server, None).await
}

async fn ask(window: &mut Window, ask: Ask) -> Result<Shown, String> {
    match window.ask(Request::Artefacts(ask)).await? {
        Reply::Artefacts(reply) => Ok(reply),
        other => panic!("something else: {other:?}"),
    }
}

async fn state(window: &mut Window) -> State {
    let reply = ask(window, Ask::Read).await.unwrap();
    let Shown::State(state) = reply else {
        panic!("not a state: {reply:?}");
    };
    state
}

async fn changed(window: &mut Window) {
    while window.next().await != ToWindow::ArtefactsChanged {}
}

#[tokio::test]
async fn a_sign_in_is_kept_only_when_the_service_accepts_it() {
    let world = World::new();
    let service = Service::start().await;
    let mut window = world.window().await;
    assert_eq!(state(&mut window).await, State::NotConnected);
    window.ask(service.connect("wrong")).await.unwrap_err();
    assert_eq!(state(&mut window).await, State::NotConnected);

    let (group, theirs) = (world.group.unwrap(), Uuid::new_v4());
    let matched = json!([
        { "network": "another", "groups": [{ "externalId": group, "groupId": Uuid::new_v4() }] },
        { "network": "harbour", "groups": [
            { "externalId": group, "groupId": theirs },
            { "externalId": "not-matched-yet", "groupId": null },
        ] },
    ]);
    service.answer_with("/api/connections", matched.to_string());
    window.ask(service.connect("token-1")).await.unwrap();

    let State::Connected(connected) = state(&mut window).await else {
        panic!("not connected");
    };
    assert_eq!(connected.address, service.address);
    assert_eq!(connected.groups, [(group, theirs)]);
    let mut later = world.window().await;
    assert!(matches!(state(&mut later).await, State::Connected(_)));
}

#[tokio::test]
async fn another_machine_does_not_use_the_sign_in_of_this_one() {
    let world = World::new();
    let service = Service::start().await;
    let mut window = world.window().await;
    window.ask(service.connect("token-1")).await.unwrap();
    let willow = world.runtime.add_machine("willow", Role::Worker);

    let mut other = world.window_on(&willow, &world.atlas).await;

    assert_eq!(state(&mut other).await, State::NotConnected);
    let list = Ask::Artefacts { from: 0 };
    ask(&mut other, list).await.unwrap_err();
}

#[tokio::test]
async fn text_and_pictures_are_shown() {
    let world = World::new();
    let service = Service::start().await;
    let mut window = world.window().await;
    window.ask(service.connect("token-1")).await.unwrap();
    service.answer_with(
        "/api/pages/6f0f9a4e-93b8-4b1b-8d1a-1f5f5f3f9f10",
        r##"{"body":"# Releasing"}"##,
    );
    service.answer_with(
        "/api/artefacts/6f0f9a4e-93b8-4b1b-8d1a-1f5f5f3f9f10/versions/2/thumbnail",
        b"a picture".as_slice(),
    );
    let id: Uuid = "6f0f9a4e-93b8-4b1b-8d1a-1f5f5f3f9f10".parse().unwrap();

    let page = ask(&mut window, Ask::Show(Content::Page(id))).await;
    let text = Shown::Text {
        text: "# Releasing".to_owned(),
        is_cut: false,
    };
    assert_eq!(page, Ok(text));

    let thumbnail = Content::Thumbnail {
        artefact: id,
        version: 2,
    };
    let thumbnail = ask(&mut window, Ask::Show(thumbnail)).await;
    let picture = Shown::Picture(STANDARD.encode("a picture"));
    assert_eq!(thumbnail, Ok(picture));
}

#[tokio::test]
async fn the_window_hears_of_changes_and_of_being_signed_out() {
    let world = World::new();
    let mut service = Service::start().await;
    let mut window = world.window().await;
    window.ask(service.connect("token-1")).await.unwrap();
    assert!(matches!(state(&mut window).await, State::Connected(_)));
    changed(&mut window).await;
    let mut socket = (&mut service.socket).await.unwrap();

    let told = json!({ "type": "page", "id": "1" }).to_string();
    socket.send(Message::text(told)).await.unwrap();
    changed(&mut window).await;

    let removed = tokio_tungstenite::tungstenite::protocol::CloseFrame {
        code: 4401.into(),
        reason: "".into(),
    };
    socket.close(Some(removed)).await.unwrap();
    changed(&mut window).await;
    let asked = service.asked.lock().unwrap();
    let followed = asked.iter().filter(|line| line.contains("/api/live"));
    assert_eq!(followed.count(), 1);
}

#[tokio::test]
async fn a_file_that_comes_in_parts_becomes_an_artefact() {
    let world = World::new();
    let service = Service::start().await;
    let mut window = world.window().await;
    window.ask(service.connect("token-1")).await.unwrap();
    service.answer_with(
        "/api/artefacts/upload?title=prices.pdf&mediaType=application%2Fpdf",
        r#"{"id":"6f0f9a4e-93b8-4b1b-8d1a-1f5f5f3f9f10"}"#,
    );
    let upload = Uuid::new_v4();
    for part in ["%P", "DF"] {
        let bytes = STANDARD.encode(part);
        let part = Ask::UploadPart { upload, bytes };
        assert_eq!(ask(&mut window, part).await, Ok(Shown::Done));
    }

    let made = Ask::Upload {
        upload,
        name: "prices.pdf".to_owned(),
        collection: None,
    };
    let made = ask(&mut window, made).await;

    let id: Uuid = "6f0f9a4e-93b8-4b1b-8d1a-1f5f5f3f9f10".parse().unwrap();
    assert_eq!(made, Ok(Shown::Made(Target::Artefact(id))));
    assert_eq!(service.uploaded.lock().unwrap().as_slice(), b"%PDF");
}

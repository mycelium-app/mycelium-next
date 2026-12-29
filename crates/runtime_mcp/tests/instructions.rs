#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use common::{NETWORK, Runtime, http_server, http_settings, server_id, signing_key};
use futures::{SinkExt, StreamExt};
use runtime_protocol::{
    id::GroupId,
    mcp::{FromMcp, Instructions, McpServer, NamedGroup, Secret, ServerState, Signing, ToMcp},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, copy, copy_bidirectional},
    net::{TcpListener, TcpStream, UnixStream},
    process::Command,
    sync::mpsc,
    time::{sleep, timeout},
};
use tokio_websockets::{Message, ServerBuilder, WebSocketStream};

/// Plays Artefacts without its MCP server: that address answers 404.
struct Artefacts {
    address: String,
    sockets: mpsc::UnboundedReceiver<WebSocketStream<Replayed>>,
    replacements: mpsc::UnboundedReceiver<Value>,
}

type Replayed = tokio::io::Join<
    tokio::io::Chain<std::io::Cursor<Vec<u8>>, tokio::net::tcp::OwnedReadHalf>,
    tokio::net::tcp::OwnedWriteHalf,
>;

impl Artefacts {
    async fn start(accepts: usize) -> Self {
        Self::start_failing(accepts, 0).await
    }

    /// Opens sockets as long as `accepts` allows, and then answers 401. The
    /// first lists of groups, `fails` of them, are answered with an error.
    async fn start_failing(accepts: usize, mut fails: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/mcp", listener.local_addr().unwrap());
        let (to_sockets, sockets) = mpsc::unbounded_channel();
        let (to_replacements, replacements) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut left = accepts;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let Ok((head, body, stream)) = read_request(stream).await else {
                    continue;
                };
                if head.starts_with("get /api/live/instructions ") && left > 0 {
                    assert!(head.contains("\r\nauthorization: bearer synthetic\r\n"));
                    if let Ok((_, socket)) = ServerBuilder::new().accept(stream).await {
                        left -= 1;
                        let _ = to_sockets.send(socket);
                    }

                    continue;
                }

                let status = if head.starts_with("get /api/live/instructions ") {
                    "401 Unauthorized"
                } else if head.starts_with("put /api/connected-app/groups ") {
                    assert!(head.contains("\r\nauthorization: bearer synthetic\r\n"));
                    let _ = to_replacements.send(serde_json::from_slice(&body).unwrap());
                    if fails > 0 {
                        fails -= 1;
                        "500 Internal Server Error"
                    } else {
                        "204 No Content"
                    }
                } else {
                    "404 Not Found"
                };
                let mut stream = stream;
                let answer = format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        Self {
            address,
            sockets,
            replacements,
        }
    }

    fn server(&self) -> McpServer {
        let mut server = http_server("artefacts", &self.address);
        http_settings(&mut server).token = Some(Secret::new("synthetic"));
        server
    }
}

/// The head in lower case, the body, and the stream as if nothing was read.
/// Fails if Runtime gave the request up, as when it stops following.
async fn read_request(stream: TcpStream) -> io::Result<(String, Vec<u8>, Replayed)> {
    let (input, output) = stream.into_split();
    let mut input = BufReader::new(input);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if input.read_line(&mut head).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }

    let lower = head.to_ascii_lowercase();
    let length = lower
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    input.read_exact(&mut body).await?;
    let mut read = head.into_bytes();
    read.extend(&body);
    read.extend(input.buffer());
    let input = std::io::Cursor::new(read).chain(input.into_inner());
    Ok((lower, body, tokio::io::join(input, output)))
}

/// Puts TLS in front of a plain server, with a certificate made for this test.
struct TlsFront {
    address: String,
    certificate: PathBuf,
}

impl TlsFront {
    async fn start(plain_address: &str, folder: &Path) -> Self {
        let certificate = folder.join("certificate.pem");
        let key = folder.join("key.pem");
        let made = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-nodes", "-days", "2"])
            .args(["-pkeyopt", "ec_paramgen_curve:prime256v1"])
            .args(["-subj", "/CN=atlas"])
            .args(["-addext", "subjectAltName=IP:127.0.0.1"])
            .args(["-addext", "basicConstraints=critical,CA:FALSE"])
            .arg("-out")
            .arg(&certificate)
            .arg("-keyout")
            .arg(&key)
            .output()
            .await
            .expect("this test needs the openssl program");
        assert!(made.status.success(), "{made:?}");

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("https://{}/mcp", listener.local_addr().unwrap());
        let plain = plain_address.strip_prefix("http://").unwrap();
        let plain = plain.strip_suffix("/mcp").unwrap().to_owned();
        let front = Self {
            address,
            certificate: certificate.clone(),
        };
        let folder = folder.to_owned();
        tokio::spawn(async move {
            for number in 0..u32::MAX {
                let (client, _) = listener.accept().await.unwrap();
                let mut openssl = Command::new("openssl");
                let socket = folder.join(format!("{number}.sock"));
                openssl
                    .args(["s_server", "-quiet", "-naccept", "1", "-unix"])
                    .arg(&socket)
                    .arg("-cert")
                    .arg(&certificate)
                    .arg("-key")
                    .arg(&key);
                let plain = TcpStream::connect(&plain).await.unwrap();
                tokio::spawn(decrypt(client, openssl, socket, plain));
            }
        });
        front
    }
}

async fn decrypt(mut client: TcpStream, mut openssl: Command, socket: PathBuf, plain: TcpStream) {
    let mut openssl = openssl
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut encrypted = loop {
        if let Ok(encrypted) = UnixStream::connect(&socket).await {
            break encrypted;
        }

        sleep(Duration::from_millis(5)).await;
    };
    let mut input = openssl.stdin.take().unwrap();
    let mut output = openssl.stdout.take().unwrap();
    let (mut answers, mut requests) = plain.into_split();
    let answering = async move { copy(&mut answers, &mut input).await };
    let asking = async move { copy(&mut output, &mut requests).await };
    let carrying = copy_bidirectional(&mut client, &mut encrypted);
    let _ = tokio::join!(answering, asking, carrying);
}

async fn start(server: McpServer) -> (Runtime, tempfile::TempDir) {
    let folder = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(&folder.path().join("calls.db"), vec![server]).await;
    (runtime, folder)
}

fn group(name: &str) -> NamedGroup {
    NamedGroup {
        id: GroupId::generate(),
        name: name.to_owned(),
    }
}

async fn received(runtime: &mut Runtime) -> (Secret, Instructions) {
    runtime
        .wait_for(|message| match message {
            FromMcp::Instructions {
                server,
                address,
                instructions,
            } if *server == server_id("artefacts") => Some((address.clone(), instructions.clone())),
            _ => None,
        })
        .await
}

async fn disconnected(runtime: &mut Runtime) {
    runtime
        .wait_for(|message| {
            matches!(message, FromMcp::InstructionsDisconnected { .. }).then_some(())
        })
        .await;
    runtime
        .status("artefacts", |state| *state == ServerState::NeedsLogin)
        .await;
}

#[tokio::test]
async fn groups_go_to_artefacts_and_each_complete_set_of_instructions_comes_back() {
    let mut artefacts = Artefacts::start(2).await;
    let (mut runtime, _folder) = start(artefacts.server()).await;
    let work = group("Work");
    let follow = ToMcp::FollowInstructions(Some(vec![work.clone()]));
    runtime.send(follow).await;

    let mut socket = artefacts.sockets.recv().await.unwrap();
    let sent = json!({ "groups": [{ "id": work.id, "name": "Work" }] });
    assert_eq!(artefacts.replacements.recv().await.unwrap(), sent);
    socket.send(Message::ping(b"ping".to_vec())).await.unwrap();
    let pong = socket.next().await.unwrap().unwrap();
    assert!(pong.is_pong() && pong.as_payload()[..] == *b"ping");

    let pages = json!({ "instructions": [
        { "groups": null, "title": "All groups", "text": "Be brief.", "version": 4 },
        { "groups": [work.id, "g-other"], "title": "Work", "text": "Use the tide table." },
    ] });
    socket.send(Message::text(pages.to_string())).await.unwrap();
    let (address, instructions) = received(&mut runtime).await;
    assert_eq!(address.expose(), artefacts.address);
    assert_eq!(instructions.for_all, "Be brief.");
    let for_work = BTreeMap::from([(work.id, "Use the tide table.".to_owned())]);
    assert_eq!(instructions.groups, for_work);

    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    runtime.send(follow).await;
    let none = json!({ "groups": [] });
    assert_eq!(artefacts.replacements.recv().await.unwrap(), none);

    drop(socket);
    let mut socket = artefacts.sockets.recv().await.unwrap();
    assert_eq!(artefacts.replacements.recv().await.unwrap(), none);
    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    assert_eq!(received(&mut runtime).await.1, Instructions::default());
}

#[tokio::test]
async fn groups_and_instructions_travel_over_tls() {
    let mut artefacts = Artefacts::start(1).await;
    let folder = tempfile::tempdir().unwrap();
    let front = TlsFront::start(&artefacts.address, folder.path()).await;
    let mut server = artefacts.server();
    http_settings(&mut server).address = Secret::new(front.address.as_str());
    let audit = folder.path().join("calls.db");
    let trusted = [("SSL_CERT_FILE", front.certificate.as_path())];
    let mut runtime = Runtime::start_with(&audit, vec![server], &trusted).await;
    let work = group("Work");
    let follow = ToMcp::FollowInstructions(Some(vec![work.clone()]));
    runtime.send(follow).await;

    let pages = r#"{"instructions":[{"groups":null,"text":"Be brief."}]}"#;
    let connecting = timeout(Duration::from_secs(30), artefacts.sockets.recv()).await;
    let mut socket = connecting.expect("no socket was opened").unwrap();
    socket.send(Message::text(pages)).await.unwrap();

    assert_eq!(received(&mut runtime).await.1.for_all, "Be brief.");
    let sent = json!({ "groups": [{ "id": work.id, "name": "Work" }] });
    assert_eq!(artefacts.replacements.recv().await.unwrap(), sent);
}

#[tokio::test]
async fn groups_that_were_not_taken_are_sent_again_on_the_same_socket() {
    let mut artefacts = Artefacts::start_failing(1, 1).await;
    let (mut runtime, _folder) = start(artefacts.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = artefacts.sockets.recv().await.unwrap();
    artefacts.replacements.recv().await.unwrap();

    artefacts.replacements.recv().await.unwrap();

    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    received(&mut runtime).await;
}

#[tokio::test]
async fn a_person_who_disconnects_runtime_has_to_sign_in_again() {
    let mut artefacts = Artefacts::start(2).await;
    let (mut runtime, _folder) = start(artefacts.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = artefacts.sockets.recv().await.unwrap();

    let code = 4401u16.try_into().unwrap();
    socket.send(Message::close(Some(code), "")).await.unwrap();

    disconnected(&mut runtime).await;

    let mut replacement = artefacts.server();
    let settings = http_settings(&mut replacement);
    settings.headers = BTreeMap::from([("x-changed".to_owned(), Secret::new("yes"))]);
    runtime.send(ToMcp::Servers(vec![replacement])).await;
    artefacts.sockets.recv().await.unwrap();
}

#[tokio::test]
async fn a_token_that_was_revoked_while_the_socket_was_closed_ends_it_too() {
    let mut artefacts = Artefacts::start(1).await;
    let (mut runtime, _folder) = start(artefacts.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = artefacts.sockets.recv().await.unwrap();
    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    received(&mut runtime).await;

    drop(socket);

    disconnected(&mut runtime).await;
}

#[tokio::test]
async fn a_known_server_that_refuses_the_token_at_the_start_needs_a_new_one() {
    let artefacts = Artefacts::start(0).await;
    let mut server = artefacts.server();
    http_settings(&mut server).signing = Some(Signing {
        network: NETWORK.to_owned(),
        key: signing_key(),
    });
    let (mut runtime, _folder) = start(server).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;

    disconnected(&mut runtime).await;
}

#[tokio::test]
async fn the_socket_closes_when_this_node_no_longer_follows() {
    let mut artefacts = Artefacts::start(2).await;
    let (mut runtime, _folder) = start(artefacts.server()).await;
    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    runtime.send(follow.clone()).await;
    let mut socket = artefacts.sockets.recv().await.unwrap();

    runtime.send(ToMcp::FollowInstructions(None)).await;
    while let Some(Ok(_)) = socket.next().await {}

    runtime.send(follow).await;
    artefacts.sockets.recv().await.unwrap();
}

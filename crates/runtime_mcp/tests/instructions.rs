#![allow(clippy::unwrap_used)]

mod common;

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use common::{
    NETWORK, Runtime, http_server, http_settings, server_id, signing_key, web::WebServer,
};
use futures::{SinkExt, StreamExt};
use runtime_protocol::{
    id::GroupId,
    mcp::{
        FromMcp, Instructions, McpServer, NamedGroup, Secret, ServerState, ServerStatus, Signing,
        ToMcp,
    },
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

const GROUPS: &str = "/given/groups";
const LIVE: &str = "/given/live";

/// An MCP server without tools that declares instructions.
struct InstructionsServer {
    address: String,
    sockets: mpsc::UnboundedReceiver<WebSocketStream<Replayed>>,
    replacements: mpsc::UnboundedReceiver<Value>,
    /// The first line of each request, in lower case.
    requests: Arc<Mutex<Vec<String>>>,
}

struct Behaviour {
    /// How many sockets it opens before it answers 401.
    accepts: usize,
    /// How many of the first lists of groups it answers with an error.
    fails: usize,
    /// It answers each list of groups with 401.
    refuses_groups: bool,
    /// The addresses it declares, if any.
    declares: Option<Value>,
    /// Its MCP address answers 401 too.
    refuses_token: bool,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self {
            accepts: 1,
            fails: 0,
            refuses_groups: false,
            declares: Some(json!({ "groups": GROUPS, "live": LIVE })),
            refuses_token: false,
        }
    }
}

type Replayed = tokio::io::Join<
    tokio::io::Chain<std::io::Cursor<Vec<u8>>, tokio::net::tcp::OwnedReadHalf>,
    tokio::net::tcp::OwnedWriteHalf,
>;

impl InstructionsServer {
    async fn start(accepts: usize) -> Self {
        Self::start_with(Behaviour {
            accepts,
            ..Behaviour::default()
        })
        .await
    }

    async fn start_with(behaviour: Behaviour) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/mcp", listener.local_addr().unwrap());
        let (to_sockets, sockets) = mpsc::unbounded_channel();
        let (to_replacements, replacements) = mpsc::unbounded_channel();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        let extensions = match &behaviour.declares {
            Some(addresses) => json!({ "mycelium/instructions": { "addresses": addresses } }),
            None => json!({}),
        };
        tokio::spawn(async move {
            let Behaviour {
                accepts: mut left,
                mut fails,
                refuses_groups,
                refuses_token,
                ..
            } = behaviour;
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let Ok((head, body, stream)) = read_request(stream).await else {
                    continue;
                };
                let asked = head.lines().next().unwrap_or_default().to_owned();
                seen.lock().unwrap().push(asked);
                if head.starts_with(&format!("get {LIVE} ")) && left > 0 {
                    assert!(head.contains("\r\nauthorization: bearer synthetic\r\n"));
                    if let Ok((_, socket)) = ServerBuilder::new().accept(stream).await {
                        left -= 1;
                        let _ = to_sockets.send(socket);
                    }

                    continue;
                }

                let mut answer = String::new();
                let status = if head.starts_with(&format!("get {LIVE} ")) {
                    "401 Unauthorized"
                } else if head.starts_with(&format!("put {GROUPS} ")) {
                    assert!(head.contains("\r\nauthorization: bearer synthetic\r\n"));
                    let _ = to_replacements.send(serde_json::from_slice(&body).unwrap());
                    if refuses_groups {
                        "401 Unauthorized"
                    } else if fails > 0 {
                        fails -= 1;
                        "500 Internal Server Error"
                    } else {
                        "204 No Content"
                    }
                } else if head.starts_with("post /mcp ") && refuses_token {
                    "401 Unauthorized"
                } else if head.starts_with("post /mcp ") {
                    match answer_mcp(&serde_json::from_slice(&body).unwrap(), &extensions) {
                        Some(result) => {
                            answer = result.to_string();
                            "200 OK"
                        }
                        None => "202 Accepted",
                    }
                } else {
                    "404 Not Found"
                };
                let mut stream = stream;
                let length = answer.len();
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                     Content-Length: {length}\r\nConnection: close\r\n\r\n{answer}"
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        Self {
            address,
            sockets,
            replacements,
            requests,
        }
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn server(&self) -> McpServer {
        self.server_named("notes")
    }

    fn server_named(&self, name: &str) -> McpServer {
        let mut server = http_server(name, &self.address);
        http_settings(&mut server).token = Some(Secret::new("synthetic"));
        server
    }
}

/// `None` for a notification.
fn answer_mcp(message: &Value, extensions: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": { "tools": {}, "extensions": extensions },
            "serverInfo": { "name": "notes", "version": "1" },
        }),
        "tools/list" => json!({ "tools": [] }),
        _ => {
            let error = json!({ "code": -32601, "message": "Method not found" });
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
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
            } if *server == server_id("notes") => Some((address.clone(), instructions.clone())),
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
        .status("notes", |state| *state == ServerState::NeedsLogin)
        .await;
}

#[tokio::test]
async fn groups_go_to_the_server_and_each_complete_set_of_instructions_comes_back() {
    let mut notes = InstructionsServer::start(2).await;
    let (mut runtime, _folder) = start(notes.server()).await;
    let work = group("Work");
    let follow = ToMcp::FollowInstructions(Some(vec![work.clone()]));
    runtime.send(follow).await;

    let mut socket = notes.sockets.recv().await.unwrap();
    let sent = json!({ "groups": [{ "id": work.id, "name": "Work" }] });
    assert_eq!(notes.replacements.recv().await.unwrap(), sent);
    socket.send(Message::ping(b"ping".to_vec())).await.unwrap();
    let pong = socket.next().await.unwrap().unwrap();
    assert!(pong.is_pong() && pong.as_payload()[..] == *b"ping");

    let pages = json!({ "instructions": [
        { "groups": null, "title": "All groups", "text": "Be brief.", "version": 4 },
        { "groups": [work.id, "g-other"], "title": "Work", "text": "Use the tide table." },
    ] });
    socket.send(Message::text(pages.to_string())).await.unwrap();
    let (address, instructions) = received(&mut runtime).await;
    assert_eq!(address.expose(), notes.address);
    assert_eq!(instructions.for_all, "Be brief.");
    let for_work = BTreeMap::from([(work.id, "Use the tide table.".to_owned())]);
    assert_eq!(instructions.groups, for_work);

    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    runtime.send(follow).await;
    let none = json!({ "groups": [] });
    assert_eq!(notes.replacements.recv().await.unwrap(), none);

    drop(socket);
    let mut socket = notes.sockets.recv().await.unwrap();
    assert_eq!(notes.replacements.recv().await.unwrap(), none);
    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    assert_eq!(received(&mut runtime).await.1, Instructions::default());
}

#[tokio::test]
async fn groups_and_instructions_travel_over_tls() {
    let mut notes = InstructionsServer::start(1).await;
    let folder = tempfile::tempdir().unwrap();
    let front = TlsFront::start(&notes.address, folder.path()).await;
    let mut server = notes.server();
    http_settings(&mut server).address = Secret::new(front.address.as_str());
    let audit = folder.path().join("calls.db");
    let trusted = [("SSL_CERT_FILE", front.certificate.as_path())];
    let mut runtime = Runtime::start_with(&audit, vec![server], &trusted).await;
    let work = group("Work");
    let follow = ToMcp::FollowInstructions(Some(vec![work.clone()]));
    runtime.send(follow).await;

    let pages = r#"{"instructions":[{"groups":null,"text":"Be brief."}]}"#;
    let connecting = timeout(Duration::from_secs(30), notes.sockets.recv()).await;
    let mut socket = connecting.expect("no socket was opened").unwrap();
    socket.send(Message::text(pages)).await.unwrap();

    assert_eq!(received(&mut runtime).await.1.for_all, "Be brief.");
    let sent = json!({ "groups": [{ "id": work.id, "name": "Work" }] });
    assert_eq!(notes.replacements.recv().await.unwrap(), sent);
}

#[tokio::test]
async fn groups_that_were_not_taken_are_sent_again_on_the_same_socket() {
    let mut notes = InstructionsServer::start_with(Behaviour {
        fails: 1,
        ..Behaviour::default()
    })
    .await;
    let (mut runtime, _folder) = start(notes.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = notes.sockets.recv().await.unwrap();
    notes.replacements.recv().await.unwrap();

    notes.replacements.recv().await.unwrap();

    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    received(&mut runtime).await;
}

#[tokio::test]
async fn a_person_who_disconnects_runtime_has_to_sign_in_again() {
    let mut notes = InstructionsServer::start(2).await;
    let (mut runtime, _folder) = start(notes.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = notes.sockets.recv().await.unwrap();

    let code = 4401u16.try_into().unwrap();
    socket.send(Message::close(Some(code), "")).await.unwrap();

    disconnected(&mut runtime).await;

    let mut replacement = notes.server();
    let settings = http_settings(&mut replacement);
    settings.headers = BTreeMap::from([("x-changed".to_owned(), Secret::new("yes"))]);
    runtime.send(ToMcp::Servers(vec![replacement])).await;
    notes.sockets.recv().await.unwrap();
}

#[tokio::test]
async fn a_token_that_was_revoked_while_the_socket_was_closed_ends_it_too() {
    let mut notes = InstructionsServer::start(1).await;
    let (mut runtime, _folder) = start(notes.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let mut socket = notes.sockets.recv().await.unwrap();
    let empty = Message::text(r#"{"instructions":[]}"#);
    socket.send(empty).await.unwrap();
    received(&mut runtime).await;

    drop(socket);

    disconnected(&mut runtime).await;
}

#[tokio::test]
async fn a_token_that_was_revoked_before_the_first_instructions_came_ends_it_too() {
    let mut notes = InstructionsServer::start_with(Behaviour {
        refuses_groups: true,
        ..Behaviour::default()
    })
    .await;
    let (mut runtime, _folder) = start(notes.server()).await;
    runtime
        .send(ToMcp::FollowInstructions(Some(Vec::new())))
        .await;
    let _socket = notes.sockets.recv().await.unwrap();

    disconnected(&mut runtime).await;
}

#[tokio::test]
async fn a_known_server_that_refuses_the_token_at_the_start_needs_a_new_one() {
    for refuses_token in [false, true] {
        let notes = InstructionsServer::start_with(Behaviour {
            accepts: 0,
            refuses_token,
            ..Behaviour::default()
        })
        .await;
        let mut server = notes.server();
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
}

/// Follows `server` beside one that declares its addresses, until that one was told of
/// the groups twice.
async fn followed_beside_another(server: McpServer) -> ServerStatus {
    let mut declaring = InstructionsServer::start(1).await;
    let folder = tempfile::tempdir().unwrap();
    let servers = vec![server, declaring.server_named("declaring")];
    let mut runtime = Runtime::start(&folder.path().join("calls.db"), servers).await;
    let status = runtime.ready("notes").await;

    for groups in [vec![group("Work")], Vec::new()] {
        let follow = ToMcp::FollowInstructions(Some(groups));
        runtime.send(follow).await;
        declaring.replacements.recv().await.unwrap();
    }

    status
}

#[tokio::test]
async fn a_server_that_declares_nothing_is_asked_for_nothing() {
    let notes = InstructionsServer::start_with(Behaviour {
        declares: None,
        ..Behaviour::default()
    })
    .await;

    let status = followed_beside_another(notes.server()).await;

    assert!(!status.offers_instructions);
    let requests = notes.requests();
    let is_mcp = |request: &String| request.contains(" /mcp ");
    assert!(requests.iter().all(is_mcp), "{requests:?}");
}

#[tokio::test]
async fn addresses_of_another_server_are_refused() {
    let other = InstructionsServer::start(1).await;
    let elsewhere = other.address.replace("/mcp", LIVE);
    let notes = InstructionsServer::start_with(Behaviour {
        declares: Some(json!({ "groups": GROUPS, "live": elsewhere })),
        ..Behaviour::default()
    })
    .await;

    let status = followed_beside_another(notes.server()).await;

    let [reason] = &status.skipped[..] else {
        panic!("{status:?}");
    };
    assert!(reason.starts_with("instructions: ") && reason.contains("\"live\""));
    assert_eq!(other.requests(), Vec::<String>::new());
    let requests = notes.requests();
    let is_mcp = |request: &String| request.contains(" /mcp ");
    assert!(requests.iter().all(is_mcp), "{requests:?}");
}

#[tokio::test]
async fn a_server_can_say_before_a_sign_in_that_it_offers_instructions() {
    for offers in [false, true] {
        let web = WebServer::start(Vec::new()).await;
        web.state().tokens = Some(Vec::new());
        if offers {
            web.state().offers = vec!["com.example/other", "mycelium/instructions"];
        }

        let (mut runtime, _folder) = start(http_server("notes", &web.mcp_address())).await;

        let needs_login = |state: &ServerState| *state == ServerState::NeedsLogin;
        let status = runtime.status("notes", needs_login).await;
        assert_eq!(status.offers_instructions, offers);
    }
}

#[tokio::test]
async fn the_socket_closes_when_this_node_no_longer_follows() {
    let mut notes = InstructionsServer::start(2).await;
    let (mut runtime, _folder) = start(notes.server()).await;
    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    runtime.send(follow.clone()).await;
    let mut socket = notes.sockets.recv().await.unwrap();

    runtime.send(ToMcp::FollowInstructions(None)).await;
    while let Some(Ok(_)) = socket.next().await {}

    runtime.send(follow).await;
    notes.sockets.recv().await.unwrap();
}

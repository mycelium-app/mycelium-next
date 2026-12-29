#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use artefacts_client::{
    Access, Address, AddressProblem, Client, Content, Kind, LARGEST_PICTURE, Level, Place, Problem,
    Reader, SignIn, Target,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::SinkExt;
use runtime_protocol::mcp::Secret;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message,
        handshake::derive_accept_key,
        protocol::{CloseFrame, Role},
    },
};
use url::Url;
use uuid::Uuid;

/// Plays the service on a free port of this computer.
struct Service {
    listener: TcpListener,
    address: Address,
}

struct Asked {
    stream: TcpStream,
    line: String,
    head: String,
    body: String,
}

impl Service {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let address = format!("http://127.0.0.1:{port}").parse().unwrap();
        Self { listener, address }
    }

    fn client(&self) -> Client {
        Client::new(self.address.clone(), Secret::new("token-1")).unwrap()
    }

    async fn asked(&self) -> Asked {
        let (mut stream, _) = self.listener.accept().await.unwrap();
        let mut read = Vec::new();
        let end = loop {
            assert_ne!(stream.read_buf(&mut read).await.unwrap(), 0);
            let end = read.windows(4).position(|part| part == b"\r\n\r\n");
            if let Some(end) = end {
                break end + 4;
            }
        };
        let head = String::from_utf8(read[..end].to_vec()).unwrap();
        let length = header(&head, "content-length").map_or(0, |length| length.parse().unwrap());
        while read.len() < end + length {
            assert_ne!(stream.read_buf(&mut read).await.unwrap(), 0);
        }

        Asked {
            stream,
            line: head.lines().next().unwrap().to_owned(),
            head,
            body: String::from_utf8(read[end..].to_vec()).unwrap(),
        }
    }
}

fn header<'a>(head: &'a str, wanted: &str) -> Option<&'a str> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(": ")?;
        name.eq_ignore_ascii_case(wanted).then_some(value)
    })
}

impl Asked {
    async fn answer(mut self, status: &str, body: &str) {
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        self.stream.write_all(answer.as_bytes()).await.unwrap();
        self.stream.shutdown().await.unwrap();
    }

    async fn accept_socket(mut self) -> WebSocketStream<TcpStream> {
        let key = header(&self.head, "sec-websocket-key").unwrap();
        let accept = derive_accept_key(key.as_bytes());
        let answer = format!(
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        self.stream.write_all(answer.as_bytes()).await.unwrap();
        WebSocketStream::from_raw_socket(self.stream, Role::Server, None).await
    }
}

fn returned(page: &Url, answer: &[(&str, &str)]) -> Url {
    let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
    let mut returned = Url::parse(&asked["redirect_uri"]).unwrap();
    returned.query_pairs_mut().extend_pairs(answer);
    returned
}

/// What a browser does when the service sends it back.
async fn visit(address: Url) {
    let host = format!("127.0.0.1:{}", address.port().unwrap());
    let mut stream = TcpStream::connect(host).await.unwrap();
    let path = &address[url::Position::BeforePath..];
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
}

async fn sign_in(service: &Service) -> (Url, JoinHandle<Result<Secret, Problem>>) {
    let sign_in = SignIn::start(service.address.clone(), "atlas")
        .await
        .unwrap();
    let page = Url::parse(sign_in.page()).unwrap();
    (page, tokio::spawn(sign_in.finish()))
}

#[test]
fn an_address_is_read_as_a_person_types_it() {
    let address: Address = " artefacts.example.com/pages ".parse().unwrap();
    assert_eq!(address.origin(), "https://artefacts.example.com");
    assert_eq!(address.to_string(), "artefacts.example.com");
    let id = Uuid::new_v4();
    assert_eq!(
        address.page_of(Target::Page(id)),
        format!("https://artefacts.example.com/pages/{id}")
    );
}

#[test]
fn an_address_without_encryption_is_only_for_this_computer() {
    let parse = |text: &str| text.parse::<Address>();
    assert_eq!(
        parse("http://artefacts.example.com"),
        Err(AddressProblem::NotEncrypted)
    );
    assert!(parse("http://localhost:3000").is_ok());
    for odd in [
        "",
        "ftp://artefacts.example.com",
        "https://sam@artefacts.example.com",
    ] {
        assert_eq!(parse(odd), Err(AddressProblem::NotAnAddress), "{odd}");
    }
}

#[tokio::test]
async fn a_person_who_allows_it_is_signed_in() {
    let service = Service::new().await;
    let (page, finished) = sign_in(&service).await;
    let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
    assert_eq!(asked["client_id"], "workspaces");
    assert_eq!(asked["device"], "atlas");
    assert_eq!(asked["code_challenge_method"], "S256");

    let origin = service.address.origin();
    let answer = [
        ("code", "code-1"),
        ("state", asked["state"].as_str()),
        ("iss", origin.as_str()),
    ];
    visit(returned(&page, &answer)).await;
    let request = service.asked().await;
    assert_eq!(request.line, "POST /oauth/token HTTP/1.1");
    let form = Url::parse(&format!("http://localhost/?{}", request.body)).unwrap();
    let form: HashMap<_, _> = form.query_pairs().into_owned().collect();
    assert_eq!(form["code"], "code-1");
    assert_eq!(form["redirect_uri"], asked["redirect_uri"]);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
    assert_eq!(challenge, asked["code_challenge"]);
    let granted = json!({ "access_token": "token-1", "token_type": "Bearer" });
    request.answer("200 OK", &granted.to_string()).await;

    assert_eq!(finished.await.unwrap(), Ok(Secret::new("token-1")));
}

#[tokio::test]
async fn an_answer_to_another_sign_in_is_refused() {
    let service = Service::new().await;
    let origin = service.address.origin();
    let (page, finished) = sign_in(&service).await;
    let answer = [
        ("code", "code-1"),
        ("state", "another"),
        ("iss", origin.as_str()),
    ];
    visit(returned(&page, &answer)).await;
    assert_eq!(finished.await.unwrap(), Err(Problem::OtherSignIn));

    let (page, finished) = sign_in(&service).await;
    let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
    let answer = [
        ("code", "code-1"),
        ("state", asked["state"].as_str()),
        ("iss", "https://other.example.com"),
    ];
    visit(returned(&page, &answer)).await;
    assert_eq!(finished.await.unwrap(), Err(Problem::OtherSignIn));
}

#[tokio::test]
async fn a_person_who_cancels_is_not_signed_in() {
    let service = Service::new().await;
    let origin = service.address.origin();
    let (page, finished) = sign_in(&service).await;
    let asked: HashMap<_, _> = page.query_pairs().into_owned().collect();
    let answer = [
        ("error", "access_denied"),
        ("state", asked["state"].as_str()),
        ("iss", origin.as_str()),
    ];
    visit(returned(&page, &answer)).await;
    assert_eq!(finished.await.unwrap(), Err(Problem::NotAllowed));
}

fn artefact(id: Uuid, kind: &str, media_type: &str) -> Value {
    json!({
        "id": id,
        "kind": kind,
        "title": "Webhook retry screens",
        "latestVersion": 3,
        "mediaType": media_type,
        "size": 20,
        "collectionId": null,
        "groupIds": [],
        "isPublic": false,
        "isStarred": false,
        "hasThumbnail": true,
        "chatId": "chat-1",
        "createdByKind": "agent",
        "createdByName": "Claude",
        "editedByKind": "agent",
        "editedByName": "Claude",
        "createdAt": "2026-12-28T11:05:00.000Z",
        "updatedAt": "2026-12-28T11:05:00.000Z",
    })
}

#[tokio::test]
async fn artefacts_are_read_with_the_token_also_of_a_new_kind() {
    let service = Service::new().await;
    let id = Uuid::new_v4();
    let listed = json!([
        artefact(id, "markdown", "text/markdown"),
        artefact(id, "hologram", "application/octet-stream"),
    ]);
    let client = service.client();
    let read = tokio::spawn(async move { client.artefacts().await });
    let request = service.asked().await;
    assert_eq!(request.line, "GET /api/artefacts HTTP/1.1");
    let token = header(&request.head, "authorization");
    assert_eq!(token, Some("Bearer token-1"));
    request.answer("200 OK", &listed.to_string()).await;

    let mut artefacts = read.await.unwrap().unwrap();
    let (artefact, version) = (id, 3);
    let kinds: Vec<_> = artefacts.iter().map(|artefact| artefact.kind).collect();
    assert_eq!(kinds, [Kind::Markdown, Kind::File]);
    assert_eq!(
        artefacts[0].content(),
        Some(Content::Text { artefact, version })
    );
    let thumbnail = Some(Content::Thumbnail { artefact, version });
    assert_eq!(artefacts[1].content(), thumbnail);
    artefacts[1].media_type = "image/png".to_owned();
    let picture = Some(Content::Picture { artefact, version });
    assert_eq!(artefacts[1].content(), picture);
    artefacts[1].size = LARGEST_PICTURE + 1;
    assert_eq!(artefacts[1].content(), thumbnail);
}

#[tokio::test]
async fn what_the_service_refuses_is_said_to_the_person() {
    let service = Service::new().await;
    let target = Target::Page(Uuid::new_v4());
    let answers = [
        (
            "404 Not Found",
            r#"{"code":"not_found","message":"The page was not found."}"#,
            Problem::Refused {
                code: "not_found".to_owned(),
                message: "The page was not found.".to_owned(),
            },
        ),
        (
            "401 Unauthorized",
            r#"{"code":"connection_refused","message":"Removed"}"#,
            Problem::SignedOut,
        ),
        (
            "302 Found\r\nLocation: http://127.0.0.1:1/",
            "",
            Problem::NotArtefacts {
                address: service.address.to_string(),
            },
        ),
    ];
    for (status, body, problem) in answers {
        let client = service.client();
        let sent = tokio::spawn(async move { client.comment(target, "Looks good").await });
        let request = service.asked().await;
        assert_eq!(request.body, r#"{"body":"Looks good"}"#);
        request.answer(status, body).await;
        assert_eq!(sent.await.unwrap(), Err(problem));
    }
}

#[tokio::test]
async fn what_a_person_changes_reaches_the_service() {
    let service = Service::new().await;
    let id = Uuid::new_v4();
    let (page, artefact) = (Target::Page(id), Target::Artefact(id));
    let collection_id = Uuid::new_v4();
    let place = Place {
        collection_id,
        parent_id: None,
    };
    let made = json!({ "id": id }).to_string();

    let client = service.client();
    let sent = tokio::spawn(async move { client.new_page(place).await });
    let request = service.asked().await;
    assert_eq!(request.line, "POST /api/pages HTTP/1.1");
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(
        body,
        json!({ "collectionId": collection_id, "parentId": null })
    );
    request.answer("201 Created", &made).await;
    assert_eq!(sent.await.unwrap(), Ok(page));

    let client = service.client();
    let sent = tokio::spawn(async move {
        client
            .new_artefact(Kind::DesignSystem, "Untitled", None)
            .await
    });
    let request = service.asked().await;
    assert_eq!(request.line, "POST /api/artefacts HTTP/1.1");
    let body: Value = serde_json::from_str(&request.body).unwrap();
    let new = json!({ "kind": "design_system", "title": "Untitled", "collectionId": null });
    assert_eq!(body, new);
    request.answer("201 Created", &made).await;
    assert_eq!(sent.await.unwrap(), Ok(artefact));

    let client = service.client();
    let sent = tokio::spawn(async move { client.move_page(id, place).await });
    let request = service.asked().await;
    assert_eq!(request.line, format!("PATCH /api/pages/{id} HTTP/1.1"));
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body, json!({ "place": place }));
    request.answer("200 OK", "{}").await;
    assert_eq!(sent.await.unwrap(), Ok(()));

    let client = service.client();
    let sent = tokio::spawn(async move { client.restore(artefact, 2).await });
    let request = service.asked().await;
    let line = format!("POST /api/artefacts/{id}/versions/2/restore HTTP/1.1");
    assert_eq!(request.line, line);
    request.answer("201 Created", "{}").await;
    assert_eq!(sent.await.unwrap(), Ok(()));

    let client = service.client();
    let sent = tokio::spawn(async move { client.delete(page).await });
    let request = service.asked().await;
    assert_eq!(request.line, format!("DELETE /api/pages/{id} HTTP/1.1"));
    request.answer("204 No Content", "").await;
    assert_eq!(sent.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn a_file_is_uploaded_with_its_name_and_kind() {
    let service = Service::new().await;
    let id = Uuid::new_v4();
    let client = service.client();
    let sent = tokio::spawn(async move {
        let bytes = b"%PDF".to_vec();
        client.upload("Prices & more.pdf", None, bytes).await
    });
    let request = service.asked().await;
    let path = request.line.split(' ').nth(1).unwrap();
    let asked = Url::parse(&format!("http://localhost{path}")).unwrap();
    assert_eq!(asked.path(), "/api/artefacts/upload");
    let query: HashMap<_, _> = asked.query_pairs().into_owned().collect();
    assert_eq!(query["title"], "Prices & more.pdf");
    assert_eq!(query["mediaType"], "application/pdf");
    assert_eq!(query.len(), 2);
    let kind = header(&request.head, "content-type");
    assert_eq!(kind, Some("application/octet-stream"));
    assert_eq!(request.body, "%PDF");
    let made = json!({ "id": id }).to_string();
    request.answer("201 Created", &made).await;
    assert_eq!(sent.await.unwrap(), Ok(Target::Artefact(id)));
}

#[tokio::test]
async fn an_older_version_shows_as_it_was() {
    let service = Service::new().await;
    let id = Uuid::new_v4();
    let versions = json!([{
        "version": 1,
        "mediaType": "image/png",
        "size": 9,
        "note": "The first one",
        "authorKind": "agent",
        "authorName": "Claude",
        "createdAt": "2026-12-28T11:05:00.000Z",
    }]);
    let client = service.client();
    let read = tokio::spawn(async move { client.versions(Target::Artefact(id)).await });
    let request = service.asked().await;
    let line = format!("GET /api/artefacts/{id}/versions HTTP/1.1");
    assert_eq!(request.line, line);
    request.answer("200 OK", &versions.to_string()).await;

    let versions = read.await.unwrap().unwrap();
    let newest = artefact(id, "file", "text/plain");
    let newest: artefacts_client::Artefact = serde_json::from_value(newest).unwrap();
    let picture = Content::Picture {
        artefact: id,
        version: 1,
    };
    assert_eq!(newest.at(&versions[0]).content(), Some(picture));
}

#[tokio::test]
async fn only_who_still_has_access_is_listed() {
    let service = Service::new().await;
    let (id, group) = (Uuid::new_v4(), Uuid::new_v4());
    let client = service.client();
    let read = tokio::spawn(async move { client.sharing(Target::Page(id)).await });
    for _ in 0..3 {
        let request = service.asked().await;
        let answer = if request.line.contains("/api/access/") {
            json!({ "followsCollection": false, "collectionId": null, "readers": [
                { "reader": { "kind": "group", "id": group }, "name": "Work", "level": "edit" },
                { "reader": { "kind": "chat", "id": "chat-1" }, "name": "Prices", "level": "none" },
            ] })
        } else if request.line.contains("/api/addresses/") {
            json!({
                "name": "releasing", "url": "https://releasing.example.com", "isPublic": false,
                "isSaved": false, "inside": [], "privateArtefacts": [],
            })
        } else {
            json!([{ "id": group, "name": "Work", "icon": null, "colour": null, "position": 1 }])
        };
        request.answer("200 OK", &answer.to_string()).await;
    }

    let sharing = read.await.unwrap().unwrap();
    let reader = Reader::Group(group);
    let work = Access {
        reader: reader.clone(),
        name: "Work".to_owned(),
        level: Level::Edit,
    };
    assert_eq!(sharing.access, [work]);
    assert_eq!(sharing.groups.len(), 1);

    let client = service.client();
    let sent = tokio::spawn(async move { client.share(Target::Page(id), &reader, None).await });
    let request = service.asked().await;
    let line = format!("PUT /api/access/page/{id}/group/{group} HTTP/1.1");
    assert_eq!(request.line, line);
    assert_eq!(request.body, r#"{"level":"none"}"#);
    request.answer("200 OK", "{}").await;
    assert_eq!(sent.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn changes_are_heard_until_the_connection_is_removed() {
    let service = Service::new().await;
    let client = service.client();
    let opening = tokio::spawn(async move { client.follow().await });
    let request = service.asked().await;
    assert_eq!(request.line, "GET /api/live HTTP/1.1");
    let token = header(&request.head, "authorization");
    assert_eq!(token, Some("Bearer token-1"));
    let mut socket = request.accept_socket().await;
    let mut changes = opening.await.unwrap().unwrap();

    for told in [
        r#"{"type":"something_new"}"#,
        r#"{"type":"artefact","id":"1"}"#,
    ] {
        socket.send(Message::text(told)).await.unwrap();
    }

    assert_eq!(changes.next().await, Ok(()));
    let removed = CloseFrame {
        code: 4401.into(),
        reason: "".into(),
    };
    socket.close(Some(removed)).await.unwrap();
    assert_eq!(changes.next().await, Err(Problem::SignedOut));
}

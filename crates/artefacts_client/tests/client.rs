#![allow(clippy::unwrap_used)]

use std::collections::HashMap;

use artefacts_client::{
    Access, Address, Client, Content, Kind, LARGEST_PICTURE, Level, Line, NotAnAddress, Place,
    Problem, Reader, Target,
};
use runtime_client::{Connection, Request as ToRuntime};
use runtime_protocol::{
    app::{self, ChannelId},
    command::Command,
    person::{FailedReason, FromWindow, LONGEST_PART, Part, RequestId, ToWindow},
};
use serde_json::{Value, json};
use tokio::{sync::mpsc::UnboundedReceiver, task::yield_now};
use url::form_urlencoded;
use uuid::Uuid;

/// Plays Mycelium Runtime at the other end of one person channel.
struct Played {
    requests: UnboundedReceiver<ToRuntime>,
    line: Line,
}

#[derive(Debug)]
struct Asked {
    id: RequestId,
    method: String,
    path: String,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Asked {
    fn line(&self) -> String {
        format!("{} {}", self.method, self.path)
    }

    fn json(&self) -> Value {
        assert_eq!(self.content_type.as_deref(), Some("application/json"));
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl Played {
    fn new() -> Self {
        let (connection, requests) = Connection::new();
        let line = Line::new(connection, ChannelId(1));
        Self { requests, line }
    }

    fn client(&self) -> Client {
        Client::new(self.line.clone())
    }

    async fn sent(&mut self) -> FromWindow {
        let sent = self.requests.recv().await.unwrap();
        let ToRuntime::Command {
            command: Command::App(app::Command::Send { channel, message }),
            ..
        } = sent
        else {
            panic!("something else than a message on the channel");
        };
        assert_eq!(channel, ChannelId(1));
        message.read().unwrap()
    }

    /// Lets what was started run as far as it can.
    async fn nothing_more_is_sent(&mut self) -> bool {
        yield_now().await;
        self.requests.try_recv().is_err()
    }

    /// A request whose body fits in the parts that go out at once.
    async fn asked(&mut self) -> Asked {
        let sent = self.sent().await;
        let FromWindow::Request {
            id,
            method,
            path,
            content_type,
            length,
        } = sent
        else {
            panic!("not a request: {sent:?}");
        };
        let mut body = Vec::new();
        while (body.len() as u64) < length {
            body.extend(self.part().await);
        }

        Asked {
            id,
            method,
            path,
            content_type,
            body,
        }
    }

    async fn part(&mut self) -> Vec<u8> {
        let sent = self.sent().await;
        let FromWindow::Body { bytes, .. } = sent else {
            panic!("not a part: {sent:?}");
        };
        bytes.0
    }

    fn begin(&self, id: RequestId, status: u16) {
        self.line.hear(ToWindow::Answer {
            id,
            status,
            content_type: None,
            length: None,
        });
    }

    fn give(&self, id: RequestId, bytes: impl Into<Vec<u8>>) {
        let bytes = Part(bytes.into());
        self.line.hear(ToWindow::Body { id, bytes });
    }

    fn finish(&self, id: RequestId) {
        self.line.hear(ToWindow::Finished { id });
    }

    fn answer(&self, id: RequestId, status: u16, body: impl Into<Vec<u8>>) {
        self.begin(id, status);
        self.give(id, body);
        self.finish(id);
    }
}

#[test]
fn an_address_leads_to_pages_and_files() {
    let address: Address = "https://artefacts.example.com/pages".parse().unwrap();
    assert_eq!(address.origin(), "https://artefacts.example.com");
    let id = Uuid::new_v4();
    assert_eq!(
        address.page_of(Target::Page(id)),
        format!("https://artefacts.example.com/pages/{id}")
    );
    assert_eq!(
        address.file_of(id, 2),
        format!("https://artefacts.example.com/api/artefacts/{id}/versions/2/file")
    );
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

#[test]
fn only_the_address_of_a_website_is_opened() {
    let parse = |text: &str| text.parse::<Address>();
    assert!(parse("http://orion.example.com:3000").is_ok());
    for odd in [
        "",
        "artefacts.example.com",
        "file:///etc/hosts",
        "https://sam@artefacts.example.com",
    ] {
        assert_eq!(parse(odd), Err(NotAnAddress), "{odd}");
    }
}

#[tokio::test]
async fn artefacts_are_read_also_of_a_new_kind() {
    let mut runtime = Played::new();
    let id = Uuid::new_v4();
    let listed = json!([
        artefact(id, "markdown", "text/markdown"),
        artefact(id, "hologram", "application/octet-stream"),
    ]);
    let client = runtime.client();
    let read = tokio::spawn(async move { client.artefacts().await });
    let request = runtime.asked().await;
    assert_eq!(request.line(), "GET /artefacts");
    assert_eq!(request.content_type, None);
    runtime.answer(request.id, 200, listed.to_string());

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
    let mut runtime = Played::new();
    let target = Target::Page(Uuid::new_v4());
    let answers = [
        (
            404,
            r#"{"code":"not_found","message":"The page was not found."}"#,
            Problem::Refused {
                code: "not_found".to_owned(),
                message: "The page was not found.".to_owned(),
            },
        ),
        (302, "", Problem::NotArtefacts),
    ];
    for (status, body, problem) in answers {
        let client = runtime.client();
        let sent = tokio::spawn(async move { client.comment(target, "Looks good").await });
        let request = runtime.asked().await;
        assert_eq!(request.json(), json!({ "body": "Looks good" }));
        runtime.answer(request.id, status, body);
        assert_eq!(sent.await.unwrap(), Err(problem));
    }
}

#[tokio::test]
async fn what_a_person_changes_reaches_the_service() {
    let mut runtime = Played::new();
    let id = Uuid::new_v4();
    let (page, artefact) = (Target::Page(id), Target::Artefact(id));
    let collection_id = Uuid::new_v4();
    let place = Place {
        collection_id,
        parent_id: None,
    };
    let made = json!({ "id": id }).to_string();

    let client = runtime.client();
    let sent = tokio::spawn(async move { client.new_page(place).await });
    let request = runtime.asked().await;
    assert_eq!(request.line(), "POST /pages");
    assert_eq!(
        request.json(),
        json!({ "collectionId": collection_id, "parentId": null })
    );
    runtime.answer(request.id, 201, made.clone());
    assert_eq!(sent.await.unwrap(), Ok(page));

    let client = runtime.client();
    let sent = tokio::spawn(async move {
        client
            .new_artefact(Kind::DesignSystem, "Untitled", None)
            .await
    });
    let request = runtime.asked().await;
    assert_eq!(request.line(), "POST /artefacts");
    let new = json!({ "kind": "design_system", "title": "Untitled", "collectionId": null });
    assert_eq!(request.json(), new);
    runtime.answer(request.id, 201, made);
    assert_eq!(sent.await.unwrap(), Ok(artefact));

    let client = runtime.client();
    let sent = tokio::spawn(async move { client.move_page(id, place).await });
    let request = runtime.asked().await;
    assert_eq!(request.line(), format!("PATCH /pages/{id}"));
    assert_eq!(request.json(), json!({ "place": place }));
    runtime.answer(request.id, 200, "{}");
    assert_eq!(sent.await.unwrap(), Ok(()));

    let client = runtime.client();
    let sent = tokio::spawn(async move { client.restore(artefact, 2).await });
    let request = runtime.asked().await;
    let line = format!("POST /artefacts/{id}/versions/2/restore");
    assert_eq!(request.line(), line);
    runtime.answer(request.id, 201, "{}");
    assert_eq!(sent.await.unwrap(), Ok(()));

    let client = runtime.client();
    let sent = tokio::spawn(async move { client.delete(page).await });
    let request = runtime.asked().await;
    assert_eq!(request.line(), format!("DELETE /pages/{id}"));
    runtime.answer(request.id, 204, "");
    assert_eq!(sent.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn a_file_is_uploaded_in_parts_with_its_name_and_kind() {
    let mut runtime = Played::new();
    let id = Uuid::new_v4();
    let file: Vec<u8> = (0..=u8::MAX).cycle().take(LONGEST_PART * 3 + 5).collect();
    let client = runtime.client();
    let bytes = file.clone();
    let sent = tokio::spawn(async move { client.upload("Prices & more.pdf", None, bytes).await });

    let request = runtime.sent().await;
    let FromWindow::Request {
        id: upload,
        method,
        path,
        content_type,
        length,
    } = request
    else {
        panic!("not a request: {request:?}");
    };
    assert_eq!(method, "POST");
    let (path, query) = path.split_once('?').unwrap();
    assert_eq!(path, "/artefacts/upload");
    let query: HashMap<_, _> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(query["title"], "Prices & more.pdf");
    assert_eq!(query["mediaType"], "application/pdf");
    assert_eq!(query.len(), 2);
    assert_eq!(content_type.as_deref(), Some("application/octet-stream"));
    assert_eq!(length, file.len() as u64);

    let mut parts = vec![runtime.part().await, runtime.part().await];
    for _ in 0..2 {
        assert!(runtime.nothing_more_is_sent().await);
        runtime.line.hear(ToWindow::Received { id: upload });
        parts.push(runtime.part().await);
    }

    let sizes: Vec<_> = parts.iter().map(Vec::len).collect();
    assert_eq!(sizes, [LONGEST_PART, LONGEST_PART, LONGEST_PART, 5]);
    assert_eq!(parts.concat(), file);
    runtime.answer(upload, 201, json!({ "id": id }).to_string());
    assert_eq!(sent.await.unwrap(), Ok(Target::Artefact(id)));
}

#[tokio::test]
async fn no_more_parts_go_out_once_the_service_has_answered() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let file = vec![7; LONGEST_PART * 4];
    let sent = tokio::spawn(async move { client.upload("atlas.bin", None, file).await });
    let request = runtime.sent().await;
    let FromWindow::Request { id, .. } = request else {
        panic!("not a request: {request:?}");
    };
    runtime.part().await;
    runtime.part().await;

    runtime.begin(id, 413);
    runtime.line.hear(ToWindow::Received { id });
    assert!(runtime.nothing_more_is_sent().await);
    runtime.give(
        id,
        r#"{"code":"too_large","message":"The file is too large."}"#,
    );
    runtime.finish(id);

    let refused = Problem::Refused {
        code: "too_large".to_owned(),
        message: "The file is too large.".to_owned(),
    };
    assert_eq!(sent.await.unwrap(), Err(refused));
}

#[tokio::test]
async fn a_ninth_request_waits_until_one_ends_and_the_ids_rise() {
    let mut runtime = Played::new();
    let reads: Vec<_> = (0..9)
        .map(|_| {
            let client = runtime.client();
            tokio::spawn(async move { client.pages().await })
        })
        .collect();
    let mut ids = Vec::new();
    for _ in 0..8 {
        ids.push(runtime.asked().await.id);
    }

    assert!(runtime.nothing_more_is_sent().await);
    runtime.answer(ids[0], 200, "[]");
    ids.push(runtime.asked().await.id);
    assert!(ids.is_sorted_by(|before, after| before < after), "{ids:?}");

    for id in &ids[1..] {
        runtime.answer(*id, 200, "[]");
    }

    for read in reads {
        assert_eq!(read.await.unwrap(), Ok(Vec::new()));
    }
}

#[tokio::test]
async fn a_request_that_nobody_waits_for_is_cancelled() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let read = tokio::spawn(async move { client.pages().await });
    let id = runtime.asked().await.id;

    read.abort();

    assert_eq!(runtime.sent().await, FromWindow::Cancel { id });
    runtime.answer(id, 200, "[]");
    assert!(runtime.nothing_more_is_sent().await);
}

#[tokio::test]
async fn the_parts_of_an_answer_are_confirmed() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let content = Content::Thumbnail {
        artefact: Uuid::new_v4(),
        version: 1,
    };
    let read = tokio::spawn(async move { client.content(&content).await });
    let id = runtime.asked().await.id;
    runtime.begin(id, 200);

    for part in ["a ", "picture"] {
        runtime.give(id, part);
        assert_eq!(runtime.sent().await, FromWindow::Received { id });
    }

    runtime.finish(id);
    assert_eq!(read.await.unwrap(), Ok(b"a picture".to_vec()));
}

#[tokio::test]
async fn an_answer_that_is_too_large_is_cancelled() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let read = tokio::spawn(async move { client.pages().await });
    let id = runtime.asked().await.id;

    runtime.line.hear(ToWindow::Answer {
        id,
        status: 200,
        content_type: None,
        length: Some(21 * 1024 * 1024),
    });

    assert_eq!(read.await.unwrap(), Err(Problem::TooLarge));
    assert_eq!(runtime.sent().await, FromWindow::Cancel { id });
}

#[tokio::test]
async fn closing_ends_what_runs_and_what_comes_later() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let read = tokio::spawn(async move { client.pages().await });
    runtime.asked().await;

    runtime.line.close();

    assert_eq!(read.await.unwrap(), Err(Problem::Closed));
    assert_eq!(runtime.client().pages().await, Err(Problem::Closed));
    assert!(runtime.client().follow().is_err());
    assert!(runtime.nothing_more_is_sent().await);
}

#[tokio::test]
async fn changes_are_heard_and_following_starts_again_after_a_failure() {
    let mut runtime = Played::new();
    let mut changes = runtime.client().follow().unwrap();
    let sent = runtime.sent().await;
    let FromWindow::Follow { id } = sent else {
        panic!("not following: {sent:?}");
    };
    runtime.line.hear(ToWindow::Following { id });
    assert_eq!(changes.next().await, Ok(()));

    for told in [
        r#"{"type":"something_new"}"#,
        r#"{"type":"artefact","id":"1"}"#,
    ] {
        let text = told.to_owned();
        runtime.line.hear(ToWindow::Changed { id, text });
    }

    assert_eq!(changes.next().await, Ok(()));
    assert_eq!(runtime.sent().await, FromWindow::Received { id });
    assert_eq!(runtime.sent().await, FromWindow::Received { id });

    runtime.line.hear(ToWindow::Failed {
        id,
        reason: FailedReason::Unreachable,
        message: "The server cannot be reached".to_owned(),
    });
    let failed = Problem::Failed {
        message: "The server cannot be reached".to_owned(),
    };
    assert_eq!(changes.next().await, Err(failed));
    drop(changes);

    let mut changes = runtime.client().follow().unwrap();
    let sent = runtime.sent().await;
    let FromWindow::Follow { id: again } = sent else {
        panic!("not following: {sent:?}");
    };
    assert!(again > id);
    runtime.answer(again, 403, r#"{"code":"forbidden","message":"Not yours"}"#);
    let refused = Problem::Refused {
        code: "forbidden".to_owned(),
        message: "Not yours".to_owned(),
    };
    assert_eq!(changes.next().await, Err(refused));
}

#[tokio::test]
async fn an_older_version_shows_as_it_was() {
    let mut runtime = Played::new();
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
    let client = runtime.client();
    let read = tokio::spawn(async move { client.versions(Target::Artefact(id)).await });
    let request = runtime.asked().await;
    assert_eq!(request.line(), format!("GET /artefacts/{id}/versions"));
    runtime.answer(request.id, 200, versions.to_string());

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
    let mut runtime = Played::new();
    let (id, group) = (Uuid::new_v4(), Uuid::new_v4());
    let client = runtime.client();
    let read = tokio::spawn(async move { client.sharing(Target::Page(id)).await });
    for _ in 0..3 {
        let request = runtime.asked().await;
        let answer = if request.path.starts_with("/access/") {
            json!({ "followsCollection": false, "collectionId": null, "readers": [
                { "reader": { "kind": "group", "id": group }, "name": "Work", "level": "edit" },
                { "reader": { "kind": "chat", "id": "chat-1" }, "name": "Prices", "level": "none" },
            ] })
        } else if request.path.starts_with("/addresses/") {
            json!({
                "name": "releasing", "url": "https://releasing.example.com", "isPublic": false,
                "isSaved": false, "inside": [], "privateArtefacts": [],
            })
        } else {
            json!([{ "id": group, "name": "Work", "icon": null, "colour": null, "position": 1 }])
        };
        runtime.answer(request.id, 200, answer.to_string());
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

    let client = runtime.client();
    let sent = tokio::spawn(async move { client.share(Target::Page(id), &reader, None).await });
    let request = runtime.asked().await;
    assert_eq!(
        request.line(),
        format!("PUT /access/page/{id}/group/{group}")
    );
    assert_eq!(request.json(), json!({ "level": "none" }));
    runtime.answer(request.id, 200, "{}");
    assert_eq!(sent.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn an_answer_that_arrived_whole_counts_although_the_line_closed() {
    let mut runtime = Played::new();
    let client = runtime.client();
    let read = tokio::spawn(async move { client.pages().await });
    let id = runtime.asked().await.id;

    runtime.answer(id, 200, "[]");
    runtime.line.close();

    assert_eq!(read.await.unwrap(), Ok(Vec::new()));
}

#[tokio::test]
async fn a_change_that_was_sent_before_the_line_closed_may_have_been_made() {
    let mut runtime = Played::new();
    let target = Target::Page(Uuid::new_v4());
    let client = runtime.client();
    let sent = tokio::spawn(async move { client.comment(target, "Looks good").await });
    runtime.asked().await;

    runtime.line.close();

    let problem = sent.await.unwrap().unwrap_err();
    assert!(matches!(problem, Problem::Unsure { .. }), "{problem:?}");
}

#[tokio::test]
async fn a_change_fails_for_sure_only_if_runtime_did_not_send_it() {
    let mut runtime = Played::new();
    let target = Target::Page(Uuid::new_v4());
    let message = "It did not work".to_owned();
    let answers = [
        (
            FailedReason::Unreachable,
            Problem::Unsure {
                message: message.clone(),
            },
        ),
        (
            FailedReason::Refused,
            Problem::Failed {
                message: message.clone(),
            },
        ),
    ];
    for (reason, problem) in answers {
        let client = runtime.client();
        let sent = tokio::spawn(async move { client.delete(target).await });
        let id = runtime.asked().await.id;
        let message = message.clone();
        runtime.line.hear(ToWindow::Failed {
            id,
            reason,
            message,
        });
        assert_eq!(sent.await.unwrap(), Err(problem));
    }
}

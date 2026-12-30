#![allow(clippy::unwrap_used)]

mod common;

use axum::http::StatusCode;
use common::{
    http_settings, server_id,
    sign_in::{FOR_NETWORK, Setup, entry_elsewhere, person_server},
    web::{ApiRequest, BIG, LiveSocket},
};
use futures::SinkExt;
use runtime_protocol::{
    app::ChannelId,
    mcp::{FromMcp, PersonState, Secret, ServerState, ServerStatus, ToMcp},
    person::{FailedReason, FromWindow, LONGEST_PART, Part, RequestId, ToWindow},
    raw::RawJson,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_websockets::Message;

const CHANNEL: ChannelId = ChannelId(1);
const OTHER: ChannelId = ChannelId(2);

async fn signed_in() -> (Setup, mpsc::UnboundedReceiver<ApiRequest>) {
    let mut setup = Setup::new().await;
    let (requests, seen) = mpsc::unbounded_channel();
    setup.web.state().api_requests = Some(requests);
    setup.signed_in().await;
    (setup, seen)
}

async fn open(setup: &mut Setup, channel: ChannelId) {
    let server = server_id("docs");
    setup
        .runtime
        .send(ToMcp::PersonOpened { channel, server })
        .await;
}

async fn send(setup: &mut Setup, channel: ChannelId, message: FromWindow) {
    let message = RawJson::of(&message).unwrap();
    setup
        .runtime
        .send(ToMcp::FromPerson { channel, message })
        .await;
}

fn request(id: u64, method: &str, path: &str, length: u64) -> FromWindow {
    FromWindow::Request {
        id: RequestId(id),
        method: method.to_owned(),
        path: path.to_owned(),
        content_type: None,
        length,
    }
}

fn get(id: u64, path: &str) -> FromWindow {
    request(id, "GET", path, 0)
}

fn part(id: u64, bytes: &[u8]) -> FromWindow {
    FromWindow::Body {
        id: RequestId(id),
        bytes: Part(bytes.to_vec()),
    }
}

fn received(id: u64) -> FromWindow {
    FromWindow::Received { id: RequestId(id) }
}

fn follow(id: u64) -> FromWindow {
    FromWindow::Follow { id: RequestId(id) }
}

fn cancel(id: u64) -> FromWindow {
    FromWindow::Cancel { id: RequestId(id) }
}

fn id_of(message: &ToWindow) -> RequestId {
    match message {
        ToWindow::Answer { id, .. }
        | ToWindow::Body { id, .. }
        | ToWindow::Received { id }
        | ToWindow::Following { id }
        | ToWindow::Changed { id, .. }
        | ToWindow::Finished { id }
        | ToWindow::Failed { id, .. } => *id,
    }
}

/// The next message about `id` on the channel.
async fn heard(setup: &mut Setup, channel: ChannelId, id: u64) -> ToWindow {
    setup
        .runtime
        .wait_for(|message| match message {
            FromMcp::ToPerson {
                channel: on,
                message,
            } if *on == channel => {
                let message: ToWindow = message.read().unwrap();
                (id_of(&message) == RequestId(id)).then_some(message)
            }
            _ => None,
        })
        .await
}

/// Why the channel was closed.
async fn closed(setup: &mut Setup, channel: ChannelId) -> String {
    setup
        .runtime
        .wait_for(|message| match message {
            FromMcp::ClosePerson {
                channel: of,
                reason,
            } if *of == channel => Some(reason.clone()),
            _ => None,
        })
        .await
}

/// The status and body of an answer, confirming each part.
async fn answer(setup: &mut Setup, channel: ChannelId, id: u64) -> (u16, Vec<u8>) {
    let mut status = 0;
    let mut body = Vec::new();
    loop {
        match heard(setup, channel, id).await {
            ToWindow::Answer { status: given, .. } => status = given,
            ToWindow::Body { bytes, .. } => {
                body.extend_from_slice(&bytes.0);
                send(setup, channel, received(id)).await;
            }
            ToWindow::Received { .. } => {}
            ToWindow::Finished { .. } => return (status, body),
            other => panic!("{other:?}"),
        }
    }
}

async fn fetch(setup: &mut Setup, channel: ChannelId, id: u64, path: &str) -> (u16, Vec<u8>) {
    send(setup, channel, get(id, path)).await;
    answer(setup, channel, id).await
}

async fn failed(setup: &mut Setup, channel: ChannelId, id: u64) -> FailedReason {
    loop {
        match heard(setup, channel, id).await {
            ToWindow::Failed { reason, .. } => return reason,
            ToWindow::Finished { .. } => panic!("it finished"),
            _ => {}
        }
    }
}

fn header<'a>(request: &'a ApiRequest, name: &str) -> Option<&'a str> {
    let value = request.headers.get(name)?;
    value.to_str().ok()
}

#[tokio::test]
async fn a_request_reaches_the_server_with_the_persons_token_and_the_answer_the_window() {
    let (mut setup, mut seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;

    send(&mut setup, CHANNEL, get(1, "/notes?name=a%2Fb")).await;
    let expected = ToWindow::Answer {
        id: RequestId(1),
        status: 200,
        content_type: Some("text/plain".to_owned()),
        length: Some(2),
    };
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, expected);
    assert_eq!(answer(&mut setup, CHANNEL, 1).await.1, b"ok");

    let got = seen.recv().await.unwrap();
    assert_eq!(got.method, "GET");
    assert_eq!(got.path, "/api/notes?name=a%2Fb");
    assert_eq!(header(&got, "authorization"), Some("Bearer access-1"));
    assert_eq!(header(&got, "accept-encoding"), Some("identity"));
    assert_eq!(header(&got, "content-length"), None);
}

#[tokio::test]
async fn a_body_is_sent_part_by_part_with_its_type_and_length() {
    let (mut setup, mut seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;
    let upload = FromWindow::Request {
        id: RequestId(1),
        method: "POST".to_owned(),
        path: "/notes".to_owned(),
        content_type: Some("text/markdown".to_owned()),
        length: 10,
    };

    send(&mut setup, CHANNEL, upload).await;
    send(&mut setup, CHANNEL, part(1, b"abc")).await;
    send(&mut setup, CHANNEL, part(1, b"defg")).await;
    let taken = ToWindow::Received { id: RequestId(1) };
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, taken);
    send(&mut setup, CHANNEL, part(1, b"hij")).await;
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, taken);
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, taken);
    assert_eq!(answer(&mut setup, CHANNEL, 1).await.0, 200);

    let got = seen.recv().await.unwrap();
    assert_eq!(header(&got, "content-type"), Some("text/markdown"));
    assert_eq!(header(&got, "content-length"), Some("10"));
    assert_eq!(got.body.await.unwrap(), (b"abcdefghij".to_vec(), true));

    send(&mut setup, CHANNEL, request(2, "POST", "/notes", 0)).await;
    answer(&mut setup, CHANNEL, 2).await;
    let got = seen.recv().await.unwrap();
    assert_eq!(header(&got, "content-length"), Some("0"));
}

#[tokio::test]
async fn each_token_and_the_entered_headers_go_only_where_they_belong() {
    let mut setup = Setup::with(|_, server| {
        let headers = &mut http_settings(server).headers;
        headers.insert("x-api-key".to_owned(), Secret::new("entered-header"));
    })
    .await;
    let (requests, mut seen) = mpsc::unbounded_channel();
    setup.web.state().api_requests = Some(requests);
    setup.signed_in().await;
    setup.runtime.call_until_it_works("docs__read").await;
    open(&mut setup, CHANNEL).await;

    fetch(&mut setup, CHANNEL, 1, "/notes").await;
    send(&mut setup, CHANNEL, get(2, "/zipped")).await;
    failed(&mut setup, CHANNEL, 2).await;

    let got = seen.recv().await.unwrap();
    assert_eq!(header(&got, "x-api-key"), None);
    assert!(!format!("{:?}", got.headers).contains("network-"));
    let sent = setup.web.state().sent_to_mcp.clone();
    assert!(
        sent.iter().all(|sent| !sent.contains("access-")),
        "{sent:?}"
    );
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_request_that_breaks_a_rule_is_refused_and_nothing_is_sent() {
    let (mut setup, mut seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;

    send(&mut setup, CHANNEL, request(1, "TRACE", "/notes", 0)).await;
    send(&mut setup, CHANNEL, get(2, "/a/../b")).await;
    assert_eq!(failed(&mut setup, CHANNEL, 1).await, FailedReason::Refused);
    assert_eq!(failed(&mut setup, CHANNEL, 2).await, FailedReason::Refused);
    fetch(&mut setup, CHANNEL, 3, "/notes").await;

    assert_eq!(seen.recv().await.unwrap().path, "/api/notes");
}

#[tokio::test]
async fn a_redirect_is_not_followed_and_a_compressed_answer_is_not_accepted() {
    let (mut setup, mut seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;

    assert_eq!(fetch(&mut setup, CHANNEL, 1, "/moved").await.0, 302);
    send(&mut setup, CHANNEL, get(2, "/zipped")).await;

    assert_eq!(
        failed(&mut setup, CHANNEL, 2).await,
        FailedReason::BadAnswer
    );
    assert_eq!(seen.recv().await.unwrap().path, "/api/moved");
    assert_eq!(seen.recv().await.unwrap().path, "/api/zipped");
}

#[tokio::test]
async fn a_window_that_breaks_the_rules_of_a_channel_loses_it() {
    let (mut setup, _seen) = signed_in().await;
    let too_many_parts: Vec<FromWindow> =
        std::iter::once(request(1, "POST", "/stall", 128 * LONGEST_PART as u64))
            .chain((0..128).map(|_| part(1, &[0; LONGEST_PART])))
            .collect();
    let broken = [
        too_many_parts,
        vec![request(1, "POST", "/stall", 2), part(1, b"abc")],
        vec![request(1, "POST", "/stall", 2), part(1, b"")],
        vec![get(1, "/hold"), part(1, b"a")],
        vec![get(2, "/notes"), get(2, "/notes")],
        vec![part(1, b"a")],
    ];

    for (number, messages) in broken.into_iter().enumerate() {
        let channel = ChannelId(10 + number as u64);
        open(&mut setup, channel).await;
        for message in messages {
            send(&mut setup, channel, message).await;
        }

        closed(&mut setup, channel).await;
    }
}

#[tokio::test]
async fn only_eight_requests_run_at_once() {
    let (mut setup, _seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;
    for id in 1..=8 {
        send(&mut setup, CHANNEL, get(id, "/hold")).await;
    }

    send(&mut setup, CHANNEL, get(9, "/notes")).await;
    assert_eq!(failed(&mut setup, CHANNEL, 9).await, FailedReason::Refused);
    send(&mut setup, CHANNEL, cancel(1)).await;
    assert_eq!(
        failed(&mut setup, CHANNEL, 1).await,
        FailedReason::Cancelled
    );

    assert_eq!(fetch(&mut setup, CHANNEL, 10, "/notes").await.0, 200);
}

/// How many parts of the answer about `id` the program has written.
fn parts_written(setup: &Setup, id: u64) -> usize {
    let messages = setup.runtime.written.iter();
    let messages = messages.map(|line| serde_json::from_str(line).unwrap());
    messages
        .filter(|message| match message {
            FromMcp::ToPerson { message, .. } => matches!(
                message.read(),
                Ok(ToWindow::Body { id: of, .. }) if of == RequestId(id)
            ),
            _ => false,
        })
        .count()
}

#[tokio::test]
async fn an_answer_waits_for_the_window_and_holds_up_nothing_else() {
    let (mut setup, _seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;
    send(&mut setup, CHANNEL, get(1, "/big")).await;
    let mut body = Vec::new();
    while body.is_empty() || parts_written(&setup, 1) < 2 {
        if let ToWindow::Body { bytes, .. } = heard(&mut setup, CHANNEL, 1).await {
            body.push(bytes.0);
        }
    }

    fetch(&mut setup, CHANNEL, 2, "/notes").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");
    assert_eq!(parts_written(&setup, 1), 2);

    while body.len() < 2 {
        if let ToWindow::Body { bytes, .. } = heard(&mut setup, CHANNEL, 1).await {
            body.push(bytes.0);
        }
    }

    send(&mut setup, CHANNEL, received(1)).await;
    send(&mut setup, CHANNEL, received(1)).await;
    let rest = answer(&mut setup, CHANNEL, 1).await.1;

    let first: usize = body.iter().map(Vec::len).sum();
    assert_eq!(first + rest.len(), BIG);
}

#[tokio::test]
async fn an_early_answer_reaches_the_window_and_later_parts_are_left_alone() {
    let (mut setup, _seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;
    send(&mut setup, CHANNEL, request(1, "PUT", "/early", 100)).await;
    send(&mut setup, CHANNEL, part(1, b"abc")).await;

    loop {
        if let ToWindow::Answer { status, .. } = heard(&mut setup, CHANNEL, 1).await {
            assert_eq!(status, 413);
            break;
        }
    }

    for _ in 0..3 {
        send(&mut setup, CHANNEL, part(1, b"def")).await;
    }

    assert_eq!(answer(&mut setup, CHANNEL, 1).await.1, b"too large");
    assert_eq!(fetch(&mut setup, CHANNEL, 2, "/notes").await.0, 200);
}

#[tokio::test]
async fn a_cancelled_upload_never_looks_complete_to_the_server() {
    let (mut setup, mut seen) = signed_in().await;
    open(&mut setup, CHANNEL).await;
    send(&mut setup, CHANNEL, request(1, "POST", "/notes", 10)).await;
    send(&mut setup, CHANNEL, part(1, b"abc")).await;
    let got = seen.recv().await.unwrap();

    send(&mut setup, CHANNEL, cancel(1)).await;

    assert_eq!(
        failed(&mut setup, CHANNEL, 1).await,
        FailedReason::Cancelled
    );
    assert!(!got.body.await.unwrap().1);
}

fn has_person_state(state: PersonState) -> impl Fn(&ServerStatus) -> bool {
    move |status| {
        status
            .person
            .as_ref()
            .is_some_and(|person| person.state == state)
    }
}

#[tokio::test]
async fn a_401_ends_only_the_persons_token() {
    let (mut setup, _seen) = signed_in().await;
    setup.runtime.call_until_it_works("docs__read").await;
    open(&mut setup, CHANNEL).await;
    open(&mut setup, OTHER).await;
    fetch(&mut setup, OTHER, 1, "/notes").await;
    setup.web.state().refuses_person = true;

    send(&mut setup, CHANNEL, get(1, "/notes")).await;

    assert!(closed(&mut setup, CHANNEL).await.contains("Sign in again"));
    assert!(closed(&mut setup, OTHER).await.contains("Sign in again"));
    setup
        .runtime
        .status_where("docs", has_person_state(PersonState::Expired))
        .await;
    setup.runtime.saved_with("\"person_token\":null").await;
    assert_eq!(setup.runtime.call("docs__read").await.0, "read ran");
    let saved = setup.saved();
    assert_eq!(saved["person_token"], Value::Null);
    let response = &saved["credentials"]["token_response"];
    assert_eq!(response["access_token"], "network-1");
    let again = ChannelId(3);
    open(&mut setup, again).await;
    assert!(closed(&mut setup, again).await.contains("Sign in again"));
    setup.assert_only_the_ledger_was_told_tokens();
}

#[derive(Debug, Clone, Copy)]
enum Change {
    ServerRemoved,
    AddressChanged,
    SignInEnded,
    SignInReplaced,
    ExtensionGone,
    TokenGoneElsewhere,
}

async fn make(change: Change, setup: &mut Setup) {
    match change {
        Change::ServerRemoved => setup.runtime.send(ToMcp::Servers(Vec::new())).await,
        Change::AddressChanged => {
            let address = format!("{}?v=2", setup.web.mcp_address());
            let server = setup.runtime.ledger.publishes.as_mut().unwrap();
            http_settings(server).address = Secret::new(address);
            setup.runtime.publish().await;
        }
        Change::SignInEnded => {
            setup.end_sign_in().await.unwrap();
        }
        Change::SignInReplaced => {
            setup.sign_in(FOR_NETWORK).await.unwrap();
        }
        Change::ExtensionGone => {
            setup.web.state().extensions = json!({});
            lose_the_mcp_connection(setup).await;
            setup.web.state().proxy_answers = None;
        }
        Change::TokenGoneElsewhere => {
            let mut login = setup.saved();
            login["person_token"] = Value::Null;
            setup.runtime.ledger.login = Some(Secret::new(login.to_string()));
            setup.runtime.publish().await;
        }
    }
}

async fn lose_the_mcp_connection(setup: &mut Setup) {
    setup.web.state().proxy_answers = Some(StatusCode::SERVICE_UNAVAILABLE);
    setup.runtime.call("docs__read").await;
    setup
        .runtime
        .status("docs", |state| matches!(state, ServerState::Unreachable(_)))
        .await;
}

#[tokio::test]
async fn a_channel_closes_when_what_it_uses_is_gone_or_changed() {
    for change in [
        Change::ServerRemoved,
        Change::AddressChanged,
        Change::SignInEnded,
        Change::SignInReplaced,
        Change::ExtensionGone,
        Change::TokenGoneElsewhere,
    ] {
        let (mut setup, _seen) = signed_in().await;
        setup.runtime.call_until_it_works("docs__read").await;
        open(&mut setup, CHANNEL).await;
        fetch(&mut setup, CHANNEL, 1, "/notes").await;

        make(change, &mut setup).await;

        let reason = closed(&mut setup, CHANNEL).await;
        assert!(!reason.contains("access-"), "{change:?}: {reason}");
    }
}

#[tokio::test]
async fn a_channel_stays_open_through_changes_that_do_not_concern_it() {
    let (mut setup, _seen) = signed_in().await;
    setup.runtime.call_until_it_works("docs__read").await;
    open(&mut setup, CHANNEL).await;
    fetch(&mut setup, CHANNEL, 1, "/notes").await;

    let other = person_server().await;
    let entry = entry_elsewhere(&setup.saved(), &other);
    setup.runtime.ledger.earlier_logins = vec![entry];
    setup.runtime.publish().await;
    setup.runtime.forgets().await;
    assert_eq!(fetch(&mut setup, CHANNEL, 2, "/notes").await.0, 200);

    lose_the_mcp_connection(&mut setup).await;
    assert_eq!(fetch(&mut setup, CHANNEL, 3, "/notes").await.0, 200);
}

#[tokio::test]
async fn a_channel_and_the_sign_in_outlast_an_outage_of_the_whole_host() {
    for status in [StatusCode::BAD_GATEWAY, StatusCode::NOT_FOUND] {
        let (mut setup, _seen) = signed_in().await;
        setup.runtime.call_until_it_works("docs__read").await;
        open(&mut setup, CHANNEL).await;
        fetch(&mut setup, CHANNEL, 1, "/notes").await;
        let saved = setup.runtime.ledger.login.clone();
        let from = setup.runtime.written.len();
        let (told, mut paths) = mpsc::unbounded_channel();
        setup.web.state().outage = Some((status, told));
        setup.runtime.call("docs__read").await;
        for _ in 0..3 {
            while paths.recv().await.unwrap() != "/.well-known/oauth-protected-resource/mcp" {}
        }

        let answered = fetch(&mut setup, CHANNEL, 2, "/notes").await.0;
        setup.web.state().outage = None;
        setup.runtime.call_until_it_works("docs__read").await;

        assert_eq!(answered, status.as_u16());
        assert_eq!(fetch(&mut setup, CHANNEL, 3, "/notes").await.0, 200);
        let told = setup.runtime.told_since(from, "docs");
        let is_signed_in = has_person_state(PersonState::SignedIn);
        assert!(told.iter().all(is_signed_in), "{status}: {told:#?}");
        assert!(told.iter().all(|told| told.signed_in_for == FOR_NETWORK));
        assert_eq!(setup.runtime.ledger.login, saved);
    }
}

#[tokio::test]
async fn a_window_is_told_why_it_cannot_have_a_channel() {
    let mut nobody = Setup::new().await;
    nobody
        .runtime
        .status_where("docs", |status| {
            status.state == ServerState::NeedsLogin && status.person.is_some()
        })
        .await;
    open(&mut nobody, CHANNEL).await;
    assert!(closed(&mut nobody, CHANNEL).await.contains("Nobody"));
    let server = server_id("unknown");
    let channel = OTHER;
    nobody
        .runtime
        .send(ToMcp::PersonOpened { channel, server })
        .await;
    assert!(closed(&mut nobody, OTHER).await.contains("not set up"));

    let mut entered = Setup::with_an_entered_token().await;
    entered
        .runtime
        .status_where("docs", |status| status.person.is_some())
        .await;
    open(&mut entered, CHANNEL).await;
    assert!(closed(&mut entered, CHANNEL).await.contains("entered"));
}

/// A channel that follows the live changes, and the server's end of the socket.
async fn following() -> (Setup, mpsc::UnboundedReceiver<LiveSocket>, LiveSocket) {
    let (mut setup, _seen) = signed_in().await;
    let (sockets, mut opened) = mpsc::unbounded_channel();
    setup.web.state().api_sockets = Some(sockets);
    open(&mut setup, CHANNEL).await;
    send(&mut setup, CHANNEL, follow(1)).await;
    let expected = ToWindow::Following { id: RequestId(1) };
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, expected);
    let socket = opened.recv().await.unwrap();
    (setup, opened, socket)
}

fn changed(text: &str) -> ToWindow {
    ToWindow::Changed {
        id: RequestId(1),
        text: text.to_owned(),
    }
}

#[tokio::test]
async fn each_text_of_the_socket_reaches_the_window_and_nothing_else() {
    let (mut setup, _opened, (sent, mut socket)) = following().await;
    assert_eq!(sent, "Bearer access-1");

    socket.send(Message::binary(vec![1, 2])).await.unwrap();
    let longest = "a".repeat(64 * 1024);
    socket.send(Message::text("one".to_owned())).await.unwrap();
    socket.send(Message::text(longest.clone())).await.unwrap();

    assert_eq!(heard(&mut setup, CHANNEL, 1).await, changed("one"));
    assert_eq!(heard(&mut setup, CHANNEL, 1).await, changed(&longest));
    send(&mut setup, CHANNEL, follow(2)).await;
    assert_eq!(failed(&mut setup, CHANNEL, 2).await, FailedReason::Refused);
    let too_long = "a".repeat(64 * 1024 + 1);
    socket.send(Message::text(too_long)).await.unwrap();
    assert_eq!(
        failed(&mut setup, CHANNEL, 1).await,
        FailedReason::BadAnswer
    );
}

#[tokio::test]
async fn a_window_that_confirms_no_change_loses_only_the_follow() {
    let (mut setup, _opened, (_, mut socket)) = following().await;

    for _ in 0..20 {
        let text = "a".repeat(64 * 1024);
        let _ = socket.send(Message::text(text)).await;
    }

    assert_eq!(failed(&mut setup, CHANNEL, 1).await, FailedReason::TooSlow);
    assert_eq!(fetch(&mut setup, CHANNEL, 2, "/notes").await.0, 200);
}

#[tokio::test]
async fn confirmed_changes_go_on_without_a_limit() {
    let (mut setup, _opened, (_, mut socket)) = following().await;
    let text = "a".repeat(64 * 1024);

    for _ in 0..40 {
        socket.send(Message::text(text.clone())).await.unwrap();
        assert_eq!(heard(&mut setup, CHANNEL, 1).await, changed(&text));
        send(&mut setup, CHANNEL, received(1)).await;
    }
}

#[tokio::test]
async fn the_server_ends_the_persons_token_by_closing_the_socket_with_4401() {
    let (mut setup, _opened, (_, mut socket)) = following().await;

    let code = 4401u16.try_into().unwrap();
    socket.send(Message::close(Some(code), "")).await.unwrap();

    assert!(closed(&mut setup, CHANNEL).await.contains("Sign in again"));
    setup
        .runtime
        .status_where("docs", has_person_state(PersonState::Expired))
        .await;
}

#[tokio::test]
async fn a_socket_the_person_may_not_open_is_answered_as_a_request() {
    let (mut setup, _seen) = signed_in().await;
    setup.web.state().socket_answers = Some(StatusCode::FORBIDDEN);
    open(&mut setup, CHANNEL).await;

    send(&mut setup, CHANNEL, follow(1)).await;

    assert_eq!(answer(&mut setup, CHANNEL, 1).await, (403, Vec::new()));
}

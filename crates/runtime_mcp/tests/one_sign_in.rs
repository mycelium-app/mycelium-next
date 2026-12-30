#![allow(clippy::unwrap_used)]

mod common;

use std::{sync::Arc, time::Duration};

use common::{
    NETWORK, http_settings, server_id,
    sign_in::{
        FOR_NETWORK, FOR_NO_GROUP, REMOVED_AT, Setup, entry_elsewhere, person_server, revoked,
        server_at, start, start_request, start_with, value,
    },
    web::{LiveSocket, WebServer},
};
use futures::SinkExt;
use runtime_protocol::mcp::{
    EarlierLogin, FromMcp, McpServer, PersonAccess, PersonState, Question, RemainingSignIn, Reply,
    Request, Secret, ServerState, ServerStatus, ToMcp,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};
use tokio_websockets::Message;

fn person(status: &ServerStatus) -> &PersonAccess {
    status.person.as_ref().unwrap()
}

/// A saved login without the members that older versions did not write.
fn as_older_versions_wrote_it(login: &Value) -> Secret {
    let mut login = login.clone();
    let members = login.as_object_mut().unwrap();
    for added in [
        "sign_in_for",
        "person_token",
        "revocation_endpoint",
        "allow_private_addresses",
        "person",
    ] {
        assert!(members.remove(added).is_some(), "{added}");
    }

    Secret::new(login.to_string())
}

#[tokio::test]
async fn only_a_sign_in_for_all_groups_names_the_network() {
    let mut setup = Setup::new().await;

    let for_all = setup.start_sign_in(FOR_NETWORK).await;
    let for_one = setup.start_sign_in(FOR_NO_GROUP).await;

    assert_eq!(value(&for_all, "network"), NETWORK);
    assert_eq!(value(&for_all, "public_key"), "synthetic-public-key");
    assert_eq!(value(&for_all, "client_id"), "runtime");
    assert_eq!(value(&for_one, "network"), "");
    assert_eq!(value(&for_one, "public_key"), "");
    assert_eq!(value(&for_one, "client_id"), "registered");
}

#[tokio::test]
async fn chats_get_the_networks_token_and_it_is_saved_where_older_versions_read_theirs() {
    let (sockets, mut opened) = mpsc::unbounded_channel::<LiveSocket>();
    let (groups_told, mut told) = mpsc::unbounded_channel();
    let mut setup = Setup::with(|web, _| {
        web.state().sockets = Some(sockets.clone());
        web.state().groups_told = Some(groups_told.clone());
    })
    .await;
    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    setup.runtime.send(follow).await;

    setup.signed_in().await;

    let (sent, _socket) = opened.recv().await.unwrap();
    assert_eq!(sent, "Bearer network-1");
    assert_eq!(told.recv().await.unwrap(), "Bearer network-1");
    setup.runtime.call_until_it_works("docs__read").await;
    let sent = setup.web.state().sent_to_mcp.clone();
    let mut with_token = sent.iter().filter(|sent| !sent.is_empty()).peekable();
    assert!(with_token.peek().is_some());
    assert!(
        with_token.all(|sent| sent == "Bearer network-1"),
        "{sent:?}"
    );
    let saved = setup.saved();
    let response = &saved["credentials"]["token_response"];
    assert_eq!(response["access_token"], "network-1");
    assert_eq!(saved["person_token"], "access-1");
    assert_eq!(saved["sign_in_for"], "network");
    let text = saved.to_string();
    assert!(
        !text.contains("refresh-1") && !text.contains("expires_in"),
        "{text}"
    );
    setup.assert_only_the_ledger_was_told_tokens();

    let old = as_older_versions_wrote_it(&saved);
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = Some(old);
    let mut runtime = start(&setup.folder, &setup.server).await;
    let status = runtime.ready("docs").await;
    assert_eq!(status.signed_in_for, None);
    assert_eq!(runtime.call("docs__read").await.0, "read ran");
}

#[tokio::test]
async fn without_both_tokens_nothing_is_saved_and_what_was_issued_is_ended() {
    let mut setup = Setup::with(|web, _| web.state().gives_network_token = false).await;

    let error = setup.sign_in(FOR_NETWORK).await.unwrap_err();

    assert!(error.contains("both of its tokens"), "{error}");
    assert_eq!(setup.runtime.ledger.login, None);
    assert_eq!(setup.revoked(), ["refresh-1"]);
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_token_response_that_cannot_be_read_is_not_repeated() {
    let mut setup = Setup::with(|web, _| {
        web.state().token_answer = Some(json!({
            "access_token": "access-secret",
            "token_type": "Bearer",
            "expires_in": "network-secret",
        }));
    })
    .await;

    let error = setup.sign_in(FOR_NETWORK).await.unwrap_err();

    assert!(!error.contains("secret"), "{error}");
    assert_eq!(setup.runtime.ledger.login, None);
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn the_same_person_signing_in_again_keeps_the_matched_groups() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;

    let again = setup.sign_in(FOR_NETWORK).await;

    assert_eq!(again, Ok(Reply::SignedIn { kept_matches: true }));
    assert!(!setup.runtime.ledger.saves.contains(&true));
    assert_eq!(setup.revoked(), Vec::<String>::new());
}

#[tokio::test]
async fn another_persons_sign_in_replaces_the_one_in_use_only_when_allowed() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.web.state().ends_older_tokens = false;

    let attempt = setup.asked_to_replace().await;
    assert_eq!(setup.saved()["person_token"], "access-1");
    let replaced = setup.replace(&attempt, true).await;

    assert_eq!(
        replaced,
        Ok(Reply::SignedIn {
            kept_matches: false
        })
    );
    assert_eq!(setup.saved()["person_token"], "access-2");
    assert!(setup.runtime.ledger.saves.contains(&true));
    let (_, remains) = setup.runtime.forgets().await;
    assert_eq!(remains, None);
    assert_eq!(setup.revoked(), ["access-1"]);
    assert_eq!(setup.runtime.ledger.earlier_logins, []);
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_sign_in_that_may_not_replace_is_ended() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.web.state().ends_older_tokens = false;
    let attempt = setup.asked_to_replace().await;

    let unknown = setup.replace("another", false).await;
    let kept = setup.replace(&attempt, false).await;
    let over = setup.replace(&attempt, true).await;

    assert!(unknown.unwrap_err().contains("Sign in again"));
    assert_eq!(kept, Ok(Reply::Done));
    assert!(over.unwrap_err().contains("Sign in again"));
    assert_eq!(setup.revoked(), ["access-2"]);
    assert_eq!(setup.saved()["person_token"], "access-1");
}

#[tokio::test]
async fn a_new_sign_in_ends_the_one_that_is_still_waiting_for_an_answer() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.web.state().ends_older_tokens = false;
    let attempt = setup.asked_to_replace().await;

    setup.start_sign_in(FOR_NETWORK).await;

    assert_eq!(setup.revoked(), ["access-2"]);
    assert!(setup.replace(&attempt, true).await.is_err());
}

#[tokio::test]
async fn a_new_sign_in_ends_one_that_was_just_being_finished() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.runtime.call_until_it_works("docs__read").await;
    setup.web.state().ends_older_tokens = false;
    let finish = setup.finish_request(FOR_NETWORK).await;
    setup.runtime.hold_lock().await;
    let finished = setup.runtime.begin_request(finish).await;
    setup.runtime.lock_is_asked_for().await;
    let started = setup
        .runtime
        .begin_request(start_request(FOR_NETWORK))
        .await;
    setup.runtime.give_up_lock().await;

    let finished = setup.runtime.reply(finished).await;
    let started = setup.runtime.reply(started).await;

    let Ok(Reply::AsksToReplace { attempt }) = finished else {
        panic!("{finished:?}");
    };
    assert!(matches!(started, Ok(Reply::SignInStarted { .. })));
    assert_eq!(setup.revoked(), ["access-2"]);
    assert!(setup.replace(&attempt, true).await.is_err());
}

#[tokio::test]
async fn a_sign_in_for_a_group_is_replaced_without_a_question_and_ended() {
    let mut setup = Setup::with(|web, _| web.state().gives_network_token = false).await;
    assert_eq!(setup.sign_in(FOR_NO_GROUP).await, Ok(Reply::Done));
    setup.runtime.ready("docs").await;
    setup.web.state().gives_network_token = true;

    setup.signed_in().await;

    assert!(setup.runtime.ledger.saves.contains(&true));
    let (_, remains) = setup.runtime.forgets().await;
    assert_eq!(remains, None);
    assert_eq!(setup.revoked(), ["refresh-1"]);
}

#[tokio::test]
async fn a_token_entered_by_hand_is_tried_before_it_is_replaced() {
    for is_same_person in [true, false] {
        let mut setup = Setup::with_an_entered_token().await;
        setup.web.state().ends_older_tokens = is_same_person;

        let signed_in = setup.sign_in(FOR_NETWORK).await;

        match signed_in {
            Ok(Reply::SignedIn { kept_matches: true }) => assert!(is_same_person),
            Ok(Reply::AsksToReplace { .. }) => assert!(!is_same_person),
            other => panic!("{other:?}"),
        }

        assert_eq!(setup.runtime.ledger.saves.contains(&true), is_same_person);
    }
}

#[tokio::test]
async fn a_server_that_does_not_answer_is_tried_twice_before_the_person_is_asked() {
    for dropped in [1, 2] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        setup.runtime.call_until_it_works("docs__read").await;
        setup.web.state().drops_handshakes = dropped;
        let from = setup.web.state().sent_to_mcp.len();

        let signed_in = setup.sign_in(FOR_NETWORK).await;

        let sent = setup.web.state().sent_to_mcp.clone();
        let trials = sent[from..].iter();
        let trials = trials.filter(|sent| *sent == "Bearer network-1");
        assert_eq!(trials.count(), 2);
        if dropped == 2 {
            assert!(
                matches!(signed_in, Ok(Reply::AsksToReplace { .. })),
                "{signed_in:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_sign_in_that_had_ended_is_replaced_without_trying_it() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.web.state().ends_older_tokens = false;
    setup.web.state().tokens = Some(Vec::new());
    setup.runtime.call("docs__read").await;
    setup.chats_need_a_new_sign_in().await;

    let again = setup.sign_in(FOR_NETWORK).await;

    assert_eq!(
        again,
        Ok(Reply::SignedIn {
            kept_matches: false
        })
    );
    assert!(!setup.runtime.ledger.saves.contains(&true));
}

#[tokio::test]
async fn after_a_revoked_network_token_a_new_sign_in_follows_instructions_again() {
    let (sockets, mut opened) = mpsc::unbounded_channel::<LiveSocket>();
    let (groups_told, mut told) = mpsc::unbounded_channel();
    let mut setup = Setup::with(|web, _| {
        web.state().sockets = Some(sockets.clone());
        web.state().groups_told = Some(groups_told.clone());
    })
    .await;
    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    setup.runtime.send(follow).await;
    setup.signed_in().await;
    let (_, mut socket) = opened.recv().await.unwrap();
    told.recv().await.unwrap();

    setup.web.state().tokens = Some(Vec::new());
    let code = 4401u16.try_into().unwrap();
    socket.send(Message::close(Some(code), "")).await.unwrap();
    setup.chats_need_a_new_sign_in().await;
    let again = setup.sign_in(FOR_NETWORK).await;

    assert_eq!(
        again,
        Ok(Reply::SignedIn {
            kept_matches: false
        })
    );
    let (sent, _socket) = opened.recv().await.unwrap();
    assert_eq!(sent, "Bearer network-2");
    setup.runtime.call_until_it_works("docs__read").await;
}

/// The settings after a person entered another address and a token for it, with
/// the sign-in at the old address kept to be ended.
async fn moved_away() -> (Setup, WebServer, McpServer) {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    let new = person_server().await;
    new.state().tokens = Some(vec!["entered".to_owned()]);
    let mut server = server_at(&new);
    let settings = http_settings(&mut server);
    settings.token = Some(Secret::new("entered"));
    settings.earlier_logins = vec![EarlierLogin {
        address: Secret::new(setup.web.mcp_address()),
        login,
    }];
    (setup, new, server)
}

#[tokio::test]
async fn an_earlier_sign_in_is_ended_once_the_new_address_works() {
    let (setup, new, server) = moved_away().await;
    new.state().proxy_answers = Some(axum::http::StatusCode::SERVICE_UNAVAILABLE);

    let mut runtime = start(&setup.folder, &server).await;
    runtime
        .status("docs", |state| matches!(state, ServerState::Unreachable(_)))
        .await;
    assert_eq!(revoked(&setup.web), Vec::<String>::new());
    new.state().proxy_answers = None;
    let (_, remains) = runtime.forgets().await;

    assert_eq!(remains, None);
    assert_eq!(revoked(&setup.web), ["access-1"]);
    assert_eq!(revoked(&new), Vec::<String>::new());
    assert_eq!(runtime.ledger.earlier_logins, []);
}

#[tokio::test]
async fn an_earlier_sign_in_that_cannot_be_ended_is_reported_and_forgotten() {
    let (setup, _new, server) = moved_away().await;
    setup.web.state().revokes_with = axum::http::StatusCode::SERVICE_UNAVAILABLE;

    let mut runtime = start(&setup.folder, &server).await;
    let (_, remains) = runtime.forgets().await;

    let expected = RemainingSignIn {
        origin: setup.web.address.clone(),
        removed_at: Some(REMOVED_AT.to_owned()),
    };
    assert_eq!(remains, Some(expected));
    assert_eq!(runtime.ledger.earlier_logins, []);
}

/// How often the program asked to forget a sign-in.
fn times_forgotten(written: &[String]) -> usize {
    times_asked(written, |question| {
        matches!(question, Question::ForgetLogin { .. })
    })
}

fn times_asked(written: &[String], is_meant: impl Fn(&Question) -> bool) -> usize {
    let messages = written.iter();
    let messages = messages.map(|line| serde_json::from_str::<FromMcp>(line).unwrap());
    messages
        .filter(|message| matches!(message, FromMcp::Ask { question, .. } if is_meant(question)))
        .count()
}

#[tokio::test]
async fn an_earlier_sign_in_with_the_token_in_use_is_left_alone() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    let mut earlier = setup.saved();
    earlier["person"] = Value::Null;
    let other = person_server().await;
    let elsewhere = entry_elsewhere(&setup.saved(), &other);
    setup.runtime.stop().await;
    let settings = http_settings(&mut setup.server);
    settings.login = Some(login.clone());
    settings.earlier_logins = vec![
        EarlierLogin {
            address: Secret::new(setup.web.mcp_address()),
            login: Secret::new(earlier.to_string()),
        },
        elsewhere.clone(),
    ];

    let mut runtime = start(&setup.folder, &setup.server).await;
    let (forgotten, _) = runtime.forgets().await;

    assert_eq!(forgotten, elsewhere.login);
    assert_eq!(times_forgotten(&runtime.written), 1);
    assert_eq!(revoked(&setup.web), Vec::<String>::new());
    assert_eq!(runtime.ledger.login, Some(login));
    runtime.call_until_it_works("docs__read").await;
}

#[tokio::test]
async fn ending_a_sign_in_that_no_longer_works_still_tells_the_server() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let mut login = setup.saved();
    login["credentials"]["issuer"] = "https://auth.example.com".into();
    setup.runtime.stop().await;
    let settings = http_settings(&mut setup.server);
    settings.login = Some(Secret::new(login.to_string()));
    setup.runtime = start(&setup.folder, &setup.server).await;
    setup
        .runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;

    let ended = setup.end_sign_in().await;

    assert_eq!(ended, Ok(Reply::SignInEnded { remains: None }));
    assert_eq!(setup.revoked(), ["access-1"]);
    assert_eq!(setup.runtime.ledger.login, None);
}

#[tokio::test]
async fn ending_a_sign_in_ends_an_entry_equal_to_it_only_once() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    setup.runtime.ledger.earlier_logins = vec![EarlierLogin {
        address: Secret::new(setup.web.mcp_address()),
        login,
    }];

    let ended = setup.end_sign_in().await;

    assert_eq!(ended, Ok(Reply::SignInEnded { remains: None }));
    assert_eq!(setup.revoked(), ["access-1"]);
    assert_eq!(times_forgotten(&setup.runtime.written), 1);
    assert_eq!(setup.runtime.ledger.login, None);
    assert_eq!(setup.runtime.ledger.earlier_logins, []);
}

#[tokio::test]
async fn ending_a_sign_in_tells_the_server_and_forgets_it() {
    let mut setup = Setup::new().await;
    setup
        .runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;
    setup.signed_in().await;

    let ended = setup.end_sign_in().await;

    assert_eq!(ended, Ok(Reply::SignInEnded { remains: None }));
    assert_eq!(setup.revoked(), ["access-1"]);
    assert_eq!(setup.runtime.ledger.login, None);
    let status = setup
        .runtime
        .status_where("docs", |status| {
            status.state == ServerState::NeedsLogin && status.signed_in_for.is_none()
        })
        .await;
    assert_eq!(person(&status).state, PersonState::NotSignedIn);
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_sign_in_the_server_cannot_be_told_to_end_is_forgotten_and_reported() {
    for is_closed in [false, true] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        if is_closed {
            setup.web.close().await;
        } else {
            setup.web.state().revokes_with = axum::http::StatusCode::FORBIDDEN;
        }

        let ended = setup.end_sign_in().await;

        let remains = RemainingSignIn {
            origin: setup.web.address.clone(),
            removed_at: Some(REMOVED_AT.to_owned()),
        };
        assert_eq!(
            ended,
            Ok(Reply::SignInEnded {
                remains: Some(remains)
            })
        );
        assert_eq!(setup.runtime.ledger.login, None);
    }
}

#[tokio::test]
async fn the_status_says_how_a_person_can_use_the_server() {
    let mut setup = Setup::new().await;

    let before = setup
        .runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;
    let origin = setup.web.address.clone();
    let expected = PersonAccess {
        api: "com.example.notes".to_owned(),
        origin: origin.clone(),
        state: PersonState::NotSignedIn,
        match_groups: None,
        deletes_matches: true,
        removed_at: Some(REMOVED_AT.to_owned()),
    };
    assert_eq!(before.signed_in_for, None);
    assert_eq!(before.person, Some(expected.clone()));

    setup.signed_in().await;
    let signed_in = PersonAccess {
        state: PersonState::SignedIn,
        match_groups: Some(format!("{origin}/settings/groups")),
        ..expected
    };
    let saved = setup.runtime.ledger.login.clone();
    setup.web.close().await;
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = saved;
    let mut runtime = start(&setup.folder, &setup.server).await;

    let after = runtime
        .status_where("docs", |status| {
            matches!(status.state, ServerState::Unreachable(_))
        })
        .await;

    assert_eq!(after.signed_in_for, FOR_NETWORK);
    assert_eq!(after.person, Some(signed_in));
}

/// Whether a person can see that they are signed in and where to match groups.
fn shows_the_sign_in(status: &ServerStatus) -> bool {
    status.state == ServerState::Ready
        && status.signed_in_for == FOR_NETWORK
        && status.person.as_ref().is_some_and(|person| {
            person.state == PersonState::SignedIn && person.match_groups.is_some()
        })
}

#[tokio::test]
async fn a_window_can_read_the_status_of_a_sign_in_before_its_reply() {
    for has_entered_token in [false, true] {
        let mut setup = if has_entered_token {
            Setup::with_an_entered_token().await
        } else {
            Setup::new().await
        };
        let from = setup.runtime.written.len();

        let signed_in = setup.sign_in(FOR_NETWORK).await;

        assert!(matches!(signed_in, Ok(Reply::SignedIn { .. })));
        let told = setup.runtime.told_since(from, "docs");
        assert!(told.last().is_some_and(shows_the_sign_in), "{told:#?}");
    }
}

#[tokio::test]
async fn the_list_without_the_entered_token_may_come_before_or_after_the_save_is_answered() {
    for is_list_first in [true, false] {
        let mut setup = Setup::with_an_entered_token().await;
        setup.runtime.ledger.publishes_first = is_list_first;
        let from = setup.runtime.written.len();

        let signed_in = setup.sign_in(FOR_NETWORK).await;

        assert_eq!(signed_in, Ok(Reply::SignedIn { kept_matches: true }));
        let told = setup.runtime.told_since(from, "docs");
        assert!(told.last().is_some_and(shows_the_sign_in), "{told:#?}");
        assert!(!setup.revoked().contains(&"access-1".to_owned()));
        assert_eq!(setup.saved()["person_token"], "access-1");
    }
}

#[tokio::test]
async fn a_sign_in_that_the_ledger_does_not_take_is_ended() {
    let mut setup = Setup::new().await;
    setup.runtime.ledger.refuses_saving = true;

    let signed_in = setup.sign_in(FOR_NETWORK).await;

    assert!(signed_in.is_err(), "{signed_in:?}");
    assert_eq!(setup.revoked(), ["access-1"]);
    assert_eq!(setup.runtime.ledger.login, None);
}

#[tokio::test]
async fn windows_are_told_when_a_person_is_signed_out() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.runtime.unread.clear();
    let from = setup.runtime.written.len();

    setup.end_sign_in().await.unwrap();

    setup
        .runtime
        .status_where("docs", |status| {
            status.state == ServerState::NeedsLogin && status.signed_in_for.is_none()
        })
        .await;
    let told = setup.runtime.told_since(from, "docs");
    assert!(
        told.iter().any(|status| status
            .person
            .as_ref()
            .is_some_and(|person| person.state == PersonState::NotSignedIn)),
        "{told:#?}"
    );
}

#[tokio::test]
async fn an_entered_token_is_shown_instead_of_any_sign_in() {
    for has_saved_login in [false, true] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        let login = setup.runtime.ledger.login.clone().unwrap();
        setup.runtime.stop().await;
        setup.web.state().tokens = Some(vec!["entered".to_owned()]);
        let settings = http_settings(&mut setup.server);
        settings.token = Some(Secret::new("entered"));
        settings.login = has_saved_login.then(|| login.clone());
        settings.earlier_logins = vec![EarlierLogin {
            address: Secret::new(setup.web.mcp_address()),
            login,
        }];

        let mut runtime = start(&setup.folder, &setup.server).await;
        let status = runtime
            .status_where("docs", |status| {
                status.state == ServerState::Ready && status.person.is_some()
            })
            .await;

        assert_eq!(status.signed_in_for, None);
        assert_eq!(person(&status).state, PersonState::NotSignedIn);
    }
}

#[tokio::test]
async fn the_status_stays_that_of_the_old_sign_in_while_a_person_is_asked() {
    let shown = |status: &ServerStatus| (status.signed_in_for, status.person.clone());
    for is_replaced in [false, true] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        setup.web.state().ends_older_tokens = false;
        let before = setup.runtime.told_since(0, "docs");
        let before = shown(before.last().unwrap());
        setup.web.state().person.as_mut().unwrap()["removed_at"] = "Elsewhere".into();
        let from = setup.runtime.written.len();

        let attempt = setup.asked_to_replace().await;

        let told = setup.runtime.told_since(from, "docs");
        assert!(told.iter().all(|status| shown(status) == before));
        let from = setup.runtime.written.len();
        setup.replace(&attempt, is_replaced).await.unwrap();
        let told = setup.runtime.told_since(from, "docs");
        if is_replaced {
            let last = told.last().unwrap();
            assert!(shows_the_sign_in(last), "{told:#?}");
            assert_eq!(person(last).removed_at.as_deref(), Some("Elsewhere"));
        } else {
            assert!(told.iter().all(|status| shown(status) == before));
        }
    }
}

#[tokio::test]
async fn an_earlier_sign_in_that_is_about_to_come_back_is_not_ended() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    let other = person_server().await;
    let elsewhere = entry_elsewhere(&setup.saved(), &other);
    setup.runtime.stop().await;
    setup.web.state().tokens = None;
    let settings = http_settings(&mut setup.server);
    settings.login = None;
    settings.earlier_logins = vec![
        EarlierLogin {
            address: Secret::new(setup.web.mcp_address()),
            login: login.clone(),
        },
        elsewhere.clone(),
    ];

    let mut runtime = start(&setup.folder, &setup.server).await;
    let (forgotten, _) = runtime.forgets().await;

    assert_eq!(forgotten, elsewhere.login);
    assert_eq!(revoked(&other), ["access-1"]);
    assert_eq!(revoked(&setup.web), Vec::<String>::new());

    runtime.ledger.login = Some(login.clone());
    runtime
        .ledger
        .earlier_logins
        .retain(|earlier| earlier.login != login);
    runtime.publish().await;
    runtime
        .status_where("docs", |status| {
            status.state == ServerState::Ready && status.signed_in_for == FOR_NETWORK
        })
        .await;
    runtime.call_until_it_works("docs__read").await;

    let sent = setup.web.state().sent_to_mcp.clone();
    assert!(sent.contains(&"Bearer network-1".to_owned()), "{sent:?}");
    assert_eq!(revoked(&setup.web), Vec::<String>::new());
    assert_eq!(times_forgotten(&runtime.written), 1);
    assert_eq!(runtime.ledger.login, Some(login));
}

#[tokio::test]
async fn a_sign_in_replaces_an_entered_token() {
    for sign_in_for in [FOR_NETWORK, FOR_NO_GROUP] {
        let mut setup = Setup::with_an_entered_token().await;
        let is_for_network = sign_in_for == FOR_NETWORK;
        setup.web.state().gives_network_token = is_for_network;

        setup.sign_in(sign_in_for).await.unwrap();

        setup.runtime.call_until_it_works("docs__read").await;
        let server = setup.runtime.ledger.publishes.as_mut().unwrap();
        assert_eq!(http_settings(server).token, None);
        let expected = if is_for_network {
            "Bearer network-1"
        } else {
            "Bearer access-1"
        };
        let sent = setup.web.state().sent_to_mcp.clone();
        assert_eq!(sent.last().map(String::as_str), Some(expected));
    }
}

#[tokio::test]
async fn a_sign_in_that_was_saved_although_the_answer_says_otherwise_is_kept() {
    let mut setup = Setup::new().await;
    setup.runtime.ledger.loses_save_answers = true;

    let signed_in = setup.sign_in(FOR_NETWORK).await;

    assert_eq!(
        signed_in,
        Ok(Reply::SignedIn {
            kept_matches: false
        })
    );
    assert_eq!(setup.revoked(), Vec::<String>::new());
    setup.runtime.call_until_it_works("docs__read").await;
}

#[tokio::test]
async fn a_sign_in_that_may_have_been_saved_is_not_ended() {
    let mut setup = Setup::new().await;
    setup.runtime.ledger.refuses_saving = true;
    setup.runtime.ledger.stops_locking = true;

    let error = setup.sign_in(FOR_NETWORK).await.unwrap_err();

    assert!(error.contains("settings"), "{error}");
    assert!(
        !error.contains("access-") && !error.contains("network-"),
        "{error}"
    );
    assert_eq!(setup.revoked(), Vec::<String>::new());
}

#[tokio::test]
async fn a_list_with_other_earlier_sign_ins_keeps_the_connections() {
    let (sockets, mut opened) = mpsc::unbounded_channel::<LiveSocket>();
    let mut setup = Setup::with(|web, _| web.state().sockets = Some(sockets.clone())).await;
    let follow = ToMcp::FollowInstructions(Some(Vec::new()));
    setup.runtime.send(follow).await;
    setup.signed_in().await;
    let _socket = opened.recv().await.unwrap();
    setup.runtime.call_until_it_works("docs__read").await;
    let connections = setup.web.state().handshakes;
    let other = person_server().await;
    let entry = entry_elsewhere(&setup.saved(), &other);

    setup.runtime.ledger.earlier_logins = vec![entry];
    setup.runtime.publish().await;
    setup.runtime.forgets().await;
    assert!(!setup.runtime.call("docs__read").await.1);

    assert_eq!(setup.web.state().handshakes, connections);
    assert!(opened.try_recv().is_err());
}

#[tokio::test]
async fn a_login_of_an_older_version_is_ended_where_the_server_says_now() {
    for has_revocation in [true, false] {
        let mut setup = Setup::with(|web, _| web.state().gives_network_token = false).await;
        assert_eq!(setup.sign_in(FOR_NO_GROUP).await, Ok(Reply::Done));
        setup.runtime.ready("docs").await;
        let older = as_older_versions_wrote_it(&setup.saved());
        setup.runtime.stop().await;
        http_settings(&mut setup.server).login = Some(older);
        setup.runtime = start(&setup.folder, &setup.server).await;
        setup.runtime.ready("docs").await;
        setup.web.state().has_revocation = has_revocation;

        let ended = setup.end_sign_in().await;

        let Ok(Reply::SignInEnded { remains }) = ended else {
            panic!("{ended:?}");
        };
        if has_revocation {
            assert_eq!(remains, None);
            assert_eq!(setup.revoked(), ["refresh-1"]);
            let revocation = setup.web.state().revocations[0].clone();
            let hint = ("token_type_hint".to_owned(), "refresh_token".to_owned());
            assert!(revocation.contains(&hint), "{revocation:?}");
        } else {
            assert_eq!(remains.unwrap().origin, setup.web.address);
        }
    }
}

#[tokio::test]
async fn a_sign_in_that_was_never_used_and_cannot_be_ended_is_recorded() {
    for case in ["refused", "cancelled", "not saved"] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        setup.web.state().revokes_with = axum::http::StatusCode::SERVICE_UNAVAILABLE;

        if case == "not saved" {
            setup.runtime.ledger.refuses_saving = true;
            assert!(setup.sign_in(FOR_NETWORK).await.is_err());
        } else {
            setup.web.state().ends_older_tokens = false;
            let attempt = setup.asked_to_replace().await;
            let answer = if case == "cancelled" {
                let server = server_id("docs");
                setup.request(Request::CancelSignIn { server }).await
            } else {
                setup.replace(&attempt, false).await
            };
            assert_eq!(answer, Ok(Reply::Done));
        }

        let (_, remains) = setup.runtime.forgets().await;
        let expected = RemainingSignIn {
            origin: setup.web.address.clone(),
            removed_at: Some(REMOVED_AT.to_owned()),
        };
        assert_eq!(remains, Some(expected), "{case}");
        assert_eq!(setup.saved()["person_token"], "access-1", "{case}");
    }
}

#[tokio::test]
async fn a_login_that_came_with_the_lock_is_asked_about_and_then_used() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let mut others = setup.saved();
    others["credentials"]["token_response"]["access_token"] = "network-9".into();
    let others = Secret::new(others.to_string());
    setup.web.state().ends_older_tokens = false;
    setup.web.state().tokens = Some(vec!["network-9".to_owned()]);
    setup.runtime.call("docs__read").await;
    setup.chats_need_a_new_sign_in().await;
    setup.runtime.ledger.login = Some(others.clone());

    let attempt = setup.asked_to_replace().await;

    assert_eq!(setup.runtime.ledger.login, Some(others));
    assert_eq!(setup.replace(&attempt, false).await, Ok(Reply::Done));
    setup.runtime.publish().await;
    setup.runtime.call_until_it_works("docs__read").await;
    let sent = setup.web.state().sent_to_mcp.clone();
    assert!(sent.contains(&"Bearer network-9".to_owned()), "{sent:?}");
}

#[tokio::test]
async fn the_old_connection_is_no_proof_for_a_login_that_came_with_the_lock() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    let mut refused = setup.saved();
    refused["credentials"]["token_response"]["access_token"] = "network-99".into();
    let other = person_server().await;
    let entry = entry_elsewhere(&setup.saved(), &other);
    setup.runtime.stop().await;
    let settings = http_settings(&mut setup.server);
    settings.login = Some(login);
    settings.earlier_logins = vec![entry];

    let mut runtime = start(&setup.folder, &setup.server).await;
    runtime.ledger.login = Some(Secret::new(refused.to_string()));
    runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;

    assert_eq!(revoked(&other), Vec::<String>::new());
    assert_eq!(times_forgotten(&runtime.written), 0);
}

#[tokio::test]
async fn an_error_that_repeats_a_token_does_not_show_it() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.runtime.call_until_it_works("docs__read").await;
    setup.web.state().echoes_token = true;

    let (text, is_error) = setup.runtime.call("docs__read").await;

    assert!(is_error && text.contains("[hidden]"), "{text}");
    assert!(!text.contains("network-"), "{text}");
    let login = setup.runtime.ledger.login.clone();
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = login;
    setup.runtime = start(&setup.folder, &setup.server).await;
    setup
        .runtime
        .status("docs", |state| {
            !matches!(state, ServerState::Connecting | ServerState::Ready)
        })
        .await;
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_person_reads_where_to_remove_a_sign_in_that_could_not_be_recorded() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    setup.web.state().ends_older_tokens = false;
    setup.web.state().revokes_with = axum::http::StatusCode::SERVICE_UNAVAILABLE;
    setup.runtime.ledger.refuses_forgetting = true;
    let attempt = setup.asked_to_replace().await;

    let error = setup.replace(&attempt, false).await.unwrap_err();

    assert!(error.contains(&setup.web.address), "{error}");
    assert!(error.contains(REMOVED_AT), "{error}");
    assert_eq!(setup.saved()["person_token"], "access-1");
    setup.assert_only_the_ledger_was_told_tokens();
}

#[tokio::test]
async fn a_connection_made_with_the_old_login_is_no_proof_for_the_new_one() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone().unwrap();
    let mut refused = setup.saved();
    refused["credentials"]["token_response"]["access_token"] = "network-99".into();
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = Some(login.clone());
    let (held, released) = {
        let mut state = setup.web.state();
        state.holds_handshakes = true;
        let held = Arc::clone(&state.handshake_held);
        (held, Arc::clone(&state.handshake_released))
    };

    let mut runtime = start(&setup.folder, &setup.server).await;
    held.notified().await;
    runtime.ledger.login = Some(Secret::new(refused.to_string()));
    runtime.ledger.earlier_logins = vec![EarlierLogin {
        address: Secret::new(setup.web.mcp_address()),
        login,
    }];
    runtime.publish().await;
    let server = server_id("docs");
    let list_was_read = runtime.request(Request::CancelSignIn { server }).await;
    assert_eq!(list_was_read, Ok(Reply::Done));
    setup.web.state().holds_handshakes = false;
    released.notify_one();
    runtime
        .status("docs", |state| *state == ServerState::NeedsLogin)
        .await;

    assert_eq!(revoked(&setup.web), Vec::<String>::new());
    assert_eq!(times_forgotten(&runtime.written), 0);
}

#[tokio::test]
async fn a_sign_in_that_no_401_ended_is_replaced_only_when_allowed() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let mut login = setup.saved();
    login["credentials"]["issuer"] = "https://auth.example.com".into();
    let login = Secret::new(login.to_string());
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = Some(login.clone());
    setup.runtime = start(&setup.folder, &setup.server).await;
    setup.chats_need_a_new_sign_in().await;
    setup.web.state().ends_older_tokens = false;

    setup.asked_to_replace().await;

    assert_eq!(setup.runtime.ledger.login, Some(login));
}

#[tokio::test]
async fn a_sign_in_that_nobody_answers_for_is_ended() {
    let mut setup = Setup::new().await;
    setup.signed_in().await;
    let login = setup.runtime.ledger.login.clone();
    setup.runtime.stop().await;
    http_settings(&mut setup.server).login = login.clone();
    let arguments = ["--answer-within-ms", "200"];
    setup.runtime = start_with(&setup.folder, &setup.server, &arguments).await;
    setup.runtime.call_until_it_works("docs__read").await;
    setup.web.state().ends_older_tokens = false;
    setup.web.state().revokes_with = axum::http::StatusCode::SERVICE_UNAVAILABLE;

    let attempt = setup.asked_to_replace().await;
    let (_, remains) = setup.runtime.forgets().await;

    assert!(remains.is_some());
    assert_eq!(setup.revoked(), ["access-2"]);
    assert!(setup.replace(&attempt, true).await.is_err());
    assert_eq!(setup.runtime.ledger.login, login);
}

#[tokio::test]
async fn an_earlier_sign_in_is_tried_again_until_the_ledger_forgets_it() {
    for is_lock_refused in [false, true] {
        let mut setup = Setup::new().await;
        setup.signed_in().await;
        let login = setup.runtime.ledger.login.clone();
        let other = person_server().await;
        let entry = entry_elsewhere(&setup.saved(), &other);
        setup.runtime.stop().await;
        let settings = http_settings(&mut setup.server);
        settings.login = login;
        settings.earlier_logins = vec![entry];
        let arguments = ["--retry-earlier-after-ms", "200"];
        let mut runtime = start_with(&setup.folder, &setup.server, &arguments).await;
        let elsewhere = Secret::new("https://two.example.com/mcp");
        runtime.ledger.new_address = is_lock_refused.then_some(elsewhere);
        runtime.ledger.refuses_forgetting = !is_lock_refused;

        let is_refused = |question: &Question| match question {
            Question::LockLogin { .. } => is_lock_refused,
            Question::ForgetLogin { .. } => !is_lock_refused,
            _ => false,
        };
        let asking = async {
            while times_asked(&runtime.written, is_refused) < 5 {
                runtime.all_calls().await;
            }
        };
        timeout(Duration::from_secs(30), asking).await.unwrap();

        runtime.ledger.new_address = None;
        runtime.ledger.refuses_forgetting = false;
        runtime.forgets().await;

        assert_eq!(runtime.ledger.earlier_logins, []);
        assert!(revoked(&other).contains(&"access-1".to_owned()));
    }
}

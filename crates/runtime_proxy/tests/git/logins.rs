use std::net::TcpListener;

use runtime_protocol::{git::Forge, mcp::Secret};
use runtime_proxy::messages::{
    Command, Reply,
    git::{Direction, Login, TryLogin},
};

use crate::support::{ADDRESS, Internet, Machine, TOKEN, basic};

const READS: &str = "glpat-made-up-reader";

async fn tried(machine: &Machine, token: &str, repository: &str, direction: Direction) -> Reply {
    let login = Login {
        forge: Forge::GitLab,
        address: ADDRESS.to_owned(),
        token: Secret::new(token),
    };
    let asked = TryLogin {
        login,
        repository: repository.to_owned(),
        direction,
    };

    machine.command(Command::TryLogin(asked)).await
}

fn harbour(service: &str) -> String {
    format!("git.example.com/studio/harbour.git/info/refs?service={service}")
}

#[tokio::test]
async fn a_login_is_tried_with_the_first_request_of_git_and_nothing_is_sent_after_it() {
    let internet = Internet::start().await;
    let atlas = Machine::control_plane(&internet).await;
    internet.grant(READS, "studio/harbour", false);
    let (fetch, push) = (Direction::Fetch, Direction::Push);

    for (token, repository, direction, expected) in [
        (TOKEN, "studio/harbour", fetch, Reply::LoginAccepted),
        (TOKEN, "studio/harbour", push, Reply::LoginAccepted),
        (READS, "studio/harbour", fetch, Reply::LoginAccepted),
        (READS, "studio/harbour", push, Reply::LoginRefused),
        (READS, "sam/harvest", fetch, Reply::LoginRefused),
        (TOKEN, "studio/gone", fetch, Reply::LoginRefused),
    ] {
        let said = tried(&atlas, token, repository, direction).await;
        assert_eq!(said, expected, "{repository} {direction:?}");
    }

    let calls = internet.calls.lock().unwrap();
    let addresses: Vec<_> = calls.iter().map(|call| call.address.as_str()).collect();
    assert_eq!(
        addresses,
        [
            "/studio/harbour.git/info/refs?service=git-upload-pack",
            "/studio/harbour.git/info/refs?service=git-receive-pack",
            "/studio/harbour.git/info/refs?service=git-upload-pack",
            "/studio/harbour.git/info/refs?service=git-receive-pack",
            "/sam/harvest.git/info/refs?service=git-upload-pack",
            "/studio/gone.git/info/refs?service=git-upload-pack",
        ]
    );
}

#[tokio::test]
async fn a_refusal_is_told_apart_from_a_server_that_fails_and_neither_repeats_the_login() {
    for (status, is_refusal) in [
        (200, true),
        (401, true),
        (403, true),
        (404, true),
        (429, false),
        (503, false),
    ] {
        let internet = Internet::start().await;
        let atlas = Machine::control_plane(&internet).await;
        let echo = format!("{TOKEN} {}", basic());
        internet.say(&harbour("git-upload-pack"), status, &[], &echo);

        let said = tried(&atlas, TOKEN, "studio/harbour", Direction::Fetch).await;

        assert_eq!(said == Reply::LoginRefused, is_refusal, "{status}");
        if !is_refusal {
            let Reply::Failed { reason } = said else {
                panic!("{status}: {said:?}");
            };
            assert!(reason.contains(&status.to_string()), "{reason}");
            assert!(!reason.contains(TOKEN) && !reason.contains(&basic()));
        }
    }
}

#[tokio::test]
async fn a_login_does_not_follow_a_redirect() {
    let renamed = "/studio/quay.git/info/refs?service=git-upload-pack";
    for (to, expected) in [
        (renamed, Reply::LoginAccepted),
        ("/users/sign_in", Reply::LoginRefused),
        (
            "http://git.example.com/studio/quay.git/info/refs",
            Reply::LoginRefused,
        ),
        (
            "https://github.com/studio/harbour.git/info/refs",
            Reply::LoginRefused,
        ),
    ] {
        let internet = Internet::start().await;
        let atlas = Machine::control_plane(&internet).await;
        internet.say(&harbour("git-upload-pack"), 302, &[("location", to)], "");

        let said = tried(&atlas, TOKEN, "studio/harbour", Direction::Fetch).await;

        assert_eq!(said, expected, "{to}");
        assert_eq!(internet.calls.lock().unwrap().len(), 1, "{to}");
    }
}

#[tokio::test]
async fn a_repository_cannot_lead_a_login_to_another_server() {
    let internet = Internet::start().await;
    let atlas = Machine::control_plane(&internet).await;

    for repository in [
        "/github.com/studio/harbour",
        "@github.com/studio/harbour",
        "../../github.com/studio/harbour",
        "https://github.com/studio/harbour",
        "studio/harbour?to=github.com#",
    ] {
        tried(&atlas, TOKEN, repository, Direction::Fetch).await;
    }

    let calls = internet.calls.lock().unwrap();
    assert!(!calls.is_empty());
    assert!(calls.iter().all(|call| call.host == "git.example.com"));
}

#[tokio::test]
async fn a_server_that_does_not_answer_has_not_refused_a_login() {
    let mut internet = Internet::start().await;
    let gone = TcpListener::bind("127.0.0.1:0").unwrap();
    internet.port = gone.local_addr().unwrap().port();
    drop(gone);
    let atlas = Machine::control_plane(&internet).await;

    let said = tried(&atlas, TOKEN, "studio/harbour", Direction::Push).await;

    let Reply::Failed { reason } = said else {
        panic!("{said:?}");
    };
    assert!(reason.contains("does not answer"), "{reason}");
}

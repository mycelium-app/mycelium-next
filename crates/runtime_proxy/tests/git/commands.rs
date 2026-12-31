use std::{fs, io::Write, path::Path};

use flate2::{Compression, write::GzEncoder};
use runtime_protocol::git::GitRef;
use runtime_proxy::messages::{
    Caller,
    git::{Answer, Change, ChangeKind, Ended, Push, Request},
};
use tempfile::TempDir;
use tokio::process::{Child, Command};

use crate::support::{ADDRESS, Internet, Machine, PASS, SSH, TOKEN, basic, run, with_login};

const HARBOUR: &str = "https://git.example.com/studio/harbour.git";

fn change(reference: GitRef, kind: ChangeKind) -> Change {
    Change { reference, kind }
}

fn branch(name: &str) -> GitRef {
    GitRef::Branch(name.to_owned())
}

async fn commit(folder: &Path, name: &str) {
    fs::write(folder.join(name), name).unwrap();
    run(folder, &["add", name]).await;
    run(folder, &["commit", "-qm", name]).await;
}

/// A repository whose `origin` is `address`, with one commit on `main`.
async fn started(address: &str) -> TempDir {
    let folder = tempfile::tempdir().unwrap();
    run(folder.path(), &["init", "-q", "-b", "main"]).await;
    run(folder.path(), &["remote", "add", "origin", address]).await;
    commit(folder.path(), "one").await;

    folder
}

fn pushes(machine: &Machine) -> Vec<Push> {
    let asked = machine.asked().into_iter();
    let pushes = asked.filter_map(|question| match question.request {
        Request::Push(push) => Some(push),
        _ => None,
    });

    pushes.collect()
}

fn contains(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

fn has_login(bytes: &[u8]) -> bool {
    contains(bytes, TOKEN) || contains(bytes, basic().trim_start_matches("Basic "))
}

fn files(folder: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            bytes.extend(files(&path));
        } else {
            bytes.extend(fs::read(path).unwrap());
        }
    }

    bytes
}

#[tokio::test]
async fn an_agent_uses_the_login_of_another_machine_and_never_sees_it() {
    let internet = Internet::start().await;
    let atlas = Machine::control_plane(&internet).await;
    let orion = Machine::worker(&internet, &atlas).await;
    let folder = started(HARBOUR).await;
    let pushed = orion.run(folder.path(), &["push", "origin", "main"]).await;
    let ssh = format!("{SSH}studio/harbour.git");
    let cloned = orion.run(folder.path(), &["clone", &ssh, "again"]).await;
    assert_eq!(fs::read(folder.path().join("again/one")).unwrap(), b"one");

    assert_eq!(internet.refs("studio/harbour").await, ["refs/heads/main"]);
    assert!(
        internet
            .first_bytes
            .lock()
            .unwrap()
            .iter()
            .all(|byte| *byte == 22)
    );
    let calls = internet.calls.lock().unwrap().clone();
    assert!(calls.iter().all(|call| call.login == Some(basic())));
    for output in [pushed, cloned] {
        assert!(!has_login(&[output.stdout, output.stderr].concat()));
    }

    assert!(!has_login(&files(folder.path())));
    assert!(!has_login(&orion.received.lock().unwrap()));
    assert!(orion.asked().iter().all(|question| {
        question.caller == Caller::Pass(PASS.to_owned())
            && question.repository == format!("{ADDRESS}/studio/harbour")
    }));
    let on_atlas = atlas.asked();
    let on_orion = orion.asked();
    assert_eq!(on_atlas.len(), on_orion.len());
    for (there, here) in on_atlas.iter().zip(&on_orion) {
        assert_eq!(there.request, here.request);
        assert_eq!(there.session, here.session);
        assert_eq!(there.allowed, here.allowed);
    }

    for machine in [atlas, orion] {
        assert!(!has_login(&machine.output().await));
    }
}

#[tokio::test]
async fn one_command_is_one_session_that_is_asked_about_once() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let folder = started(HARBOUR).await;
    orion
        .run(folder.path(), &["push", "-q", "origin", "main"])
        .await;
    orion
        .run(folder.path(), &["clone", "-q", HARBOUR, "again"])
        .await;
    commit(folder.path(), "two").await;
    orion
        .run(folder.path(), &["push", "-q", "origin", "main"])
        .await;
    let before = orion.asked().len();
    orion
        .run(&folder.path().join("again"), &["fetch", "-q"])
        .await;

    let asked = orion.asked();
    let (earlier, fetch) = asked.split_at(before);
    assert_eq!(fetch[0].request, Request::ListForFetch);
    assert!(!fetch[0].allowed);
    assert!(fetch[1..].iter().all(|question| question.allowed));
    assert!(
        fetch
            .iter()
            .all(|question| question.session == fetch[0].session)
    );
    assert_eq!(
        fetch.last().unwrap().request,
        Request::Fetch { is_clone: false }
    );
    assert!(
        earlier
            .iter()
            .all(|question| question.session != fetch[0].session)
    );
    assert!(
        earlier
            .iter()
            .any(|question| question.request == Request::Fetch { is_clone: true })
    );
    assert!(
        earlier
            .iter()
            .filter(|question| matches!(question.request, Request::Push(_)))
            .all(|question| !question.allowed)
    );
}

#[tokio::test]
async fn a_large_push_is_streamed() {
    const SIZE: usize = 60_000_000;
    let internet = Internet::start().await;
    let atlas = Machine::control_plane(&internet).await;
    let orion = Machine::worker(&internet, &atlas).await;
    let folder = started(HARBOUR).await;
    let bytes: Vec<u8> = std::iter::repeat_with(|| fastrand::u8(..))
        .take(SIZE)
        .collect();
    fs::write(folder.path().join("large"), bytes).unwrap();
    run(folder.path(), &["add", "large"]).await;
    run(
        folder.path(),
        &["-c", "core.compression=0", "commit", "-qm", "large"],
    )
    .await;
    orion
        .run(folder.path(), &["push", "-q", "origin", "main"])
        .await;

    assert_eq!(internet.refs("studio/harbour").await, ["refs/heads/main"]);
    assert_eq!(pushes(&orion).len(), 1);
    for machine in [&atlas, &orion] {
        let status = format!("/proc/{}/status", machine.process.id().unwrap());
        let status = fs::read_to_string(status).unwrap();
        let most = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));
        let most = most.unwrap().trim().trim_end_matches(" kB");
        assert!(most.parse::<usize>().unwrap() * 1024 < SIZE, "{most} kB");
    }
}

#[tokio::test]
async fn a_push_names_every_branch_tag_and_deletion() {
    let internet = Internet::start().await;
    let mut orion = Machine::control_plane(&internet).await;
    let folder = started(HARBOUR).await;
    run(folder.path(), &["tag", "v1"]).await;
    orion
        .run(
            folder.path(),
            &["push", "-q", "origin", "main", "main:next", "v1"],
        )
        .await;
    commit(folder.path(), "two").await;
    orion
        .run(
            folder.path(),
            &[
                "push", "-q", "-o", "ci.skip", "origin", "main", ":next", ":v1",
            ],
        )
        .await;

    let mut pushes = pushes(&orion);
    for push in &mut pushes {
        push.changes
            .sort_by(|one, other| one.reference.cmp(&other.reference));
    }

    let tag = || GitRef::Tag("v1".to_owned());
    assert_eq!(
        pushes,
        [
            Push {
                changes: vec![
                    change(branch("main"), ChangeKind::Create),
                    change(branch("next"), ChangeKind::Create),
                    change(tag(), ChangeKind::Create),
                ],
                options: Vec::new(),
            },
            Push {
                changes: vec![
                    change(branch("main"), ChangeKind::Update),
                    change(branch("next"), ChangeKind::Delete),
                    change(tag(), ChangeKind::Delete),
                ],
                options: vec!["ci.skip".to_owned()],
            },
        ]
    );
    assert_eq!(internet.refs("studio/harbour").await, ["refs/heads/main"]);
    for _ in 0..orion.asked().len() {
        assert_eq!(orion.ended.recv().await, Some(Ended::Succeeded));
    }
}

#[tokio::test]
async fn a_refused_push_shows_the_reason_for_each_branch_and_changes_nothing() {
    let internet = Internet::start().await;
    let refusing = |question: &runtime_proxy::messages::git::Question| match question.request {
        Request::Push(_) => Answer::Refuse {
            reason: "Sam did not allow this".to_owned(),
        },
        _ => with_login(),
    };
    let atlas = Machine::deciding(&internet, refusing).await;
    let orion = Machine::worker(&internet, &atlas).await;
    let folder = started(HARBOUR).await;
    for machine in [&atlas, &orion] {
        let shown = machine
            .fail(folder.path(), &["push", "origin", "main", "main:next"])
            .await;
        for branch in ["main -> main", "main -> next"] {
            let line = shown.lines().find(|line| line.contains(branch)).unwrap();
            assert!(line.contains("(Sam did not allow this)"), "{shown}");
        }
    }

    assert!(internet.refs("studio/harbour").await.is_empty());
}

#[tokio::test]
async fn a_push_that_the_git_server_rejects_is_told() {
    let internet = Internet::start().await;
    let mut orion = Machine::control_plane(&internet).await;
    let folder = started(HARBOUR).await;
    orion
        .run(folder.path(), &["push", "-q", "origin", "main"])
        .await;
    while orion.asked().len() > orion.ended.len() {
        tokio::task::yield_now().await;
    }

    while orion.ended.try_recv().is_ok() {}

    run(folder.path(), &["commit", "-q", "--amend", "-m", "another"]).await;
    let shown = orion
        .fail(
            folder.path(),
            &["push", "--force", "origin", "main", "main:next"],
        )
        .await;
    assert!(shown.contains("non-fast-forward"), "{shown}");
    assert_eq!(orion.ended.recv().await, Some(Ended::Succeeded));
    assert_eq!(
        orion.ended.recv().await,
        Some(Ended::Rejected(vec![branch("main")]))
    );
}

#[tokio::test]
async fn a_refused_login_is_told_and_leaves_the_persons_own_logins_alone() {
    let internet = Internet::start().await;
    let mut orion = Machine::deciding(&internet, |_| Answer::Call {
        login: Some(runtime_protocol::mcp::Secret::new("glpat-expired-made-up")),
        without_login: Some("There is no login".to_owned()),
    })
    .await;
    let folder = started(HARBOUR).await;
    let helper = "credential.helper=!touch \"$HOME/was-asked\"; true";
    let shown = orion
        .fail(folder.path(), &["-c", helper, "fetch", "origin"])
        .await;
    assert!(shown.contains("enter a new token"), "{shown}");
    assert!(!shown.contains("glpat-expired-made-up"));
    assert!(!folder.path().join("was-asked").exists());
    assert_eq!(orion.ended.recv().await, Some(Ended::LoginRefused));
}

fn without_login(reason: Option<&str>) -> Answer {
    Answer::Call {
        login: None,
        without_login: reason.map(str::to_owned),
    }
}

#[tokio::test]
async fn git_prints_what_is_missing_and_a_private_repository_looks_like_none_at_all() {
    let internet = Internet::start().await;
    let closed = "git.example.com/studio/closed.git/info/refs?service=git-upload-pack";
    internet.say(closed, 403, &[], "studio/closed is private");
    let missing = "git.example.com has no access token";
    let mut orion = Machine::deciding(&internet, move |_| without_login(Some(missing))).await;
    let mut answers = Vec::new();
    for (name, status) in [("harbour", 401), ("closed", 403), ("open-sea", 404)] {
        let address = format!("{ADDRESS}/studio/{name}.git/info/refs?service=git-upload-pack");
        let reply = orion.client().get(address).send().await.unwrap();
        let mut headers = reply.headers().clone();
        headers.remove("date");
        answers.push((reply.status(), headers, reply.text().await.unwrap()));
        assert_eq!(orion.ended.recv().await, Some(Ended::Refused { status }));
    }

    assert!(answers.iter().all(|answer| *answer == answers[0]));
    assert_eq!(answers[0].0, 403);

    let folder = started(HARBOUR).await;
    let shown = orion.fail(folder.path(), &["fetch", "origin"]).await;
    assert!(shown.contains(missing), "{shown}");
}

#[tokio::test]
async fn without_a_login_a_private_repository_looks_like_none_at_all() {
    let internet = Internet::start().await;
    let orion = Machine::deciding(&internet, |_| without_login(None)).await;
    let mut answers = Vec::new();
    for name in ["harbour", "nothing"] {
        let address = format!("{ADDRESS}/studio/{name}.git/info/refs?service=git-upload-pack");
        let reply = orion.client().get(address).send().await.unwrap();
        let mut headers = reply.headers().clone();
        headers.remove("date");
        answers.push((reply.status(), headers, reply.text().await.unwrap()));
    }

    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, 404);

    let folder = started(HARBOUR).await;
    let helper = "credential.helper=!touch \"$HOME/was-asked\"; true";
    orion
        .fail(folder.path(), &["-c", helper, "fetch", "origin"])
        .await;
    assert!(!folder.path().join("was-asked").exists());
    let open = format!("{ADDRESS}/studio/open.git");
    orion
        .run(folder.path(), &["clone", "-q", &open, "open"])
        .await;
    let calls = internet.calls.lock().unwrap();
    assert!(calls.iter().all(|call| call.login.is_none()));
}

#[tokio::test]
async fn a_login_of_the_agent_is_not_passed_on() {
    let internet = Internet::start().await;
    let orion = Machine::deciding(&internet, |_| without_login(None)).await;
    let reply = orion
        .client()
        .get(format!("{HARBOUR}/info/refs?service=git-upload-pack"))
        .header("authorization", basic())
        .header("cookie", "session=1")
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 404);
}

fn packed(text: &str) -> Vec<u8> {
    let mut packed = GzEncoder::new(Vec::new(), Compression::default());
    packed.write_all(text.as_bytes()).unwrap();

    packed.finish().unwrap()
}

#[tokio::test]
async fn a_packed_request_has_one_piece_and_nothing_after_it() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let list = packed("0014command=ls-refs\n0000");
    let fetch = packed(&format!("0032want {}\n00000009done\n", "1".repeat(40)));
    let send = async |encodings: &[&str], body: Vec<u8>| {
        let mut request = orion
            .client()
            .post(format!("{HARBOUR}/git-upload-pack"))
            .header("content-type", "application/x-git-upload-pack-request")
            .body(body);
        for encoding in encodings {
            request = request.header("content-encoding", *encoding);
        }

        request.send().await.unwrap().status()
    };

    let hidden = [list.clone(), fetch.clone()].concat();
    assert_eq!(send(&["gzip"], hidden).await, 400);
    assert_eq!(send(&["gzip"], [&list[..], b"0000"].concat()).await, 400);
    assert_eq!(send(&["gzip"], [&list[..], &[0]].concat()).await, 400);
    assert_eq!(send(&["gzip", "gzip"], list.clone()).await, 400);
    assert_eq!(orion.asked(), []);
    assert!(internet.calls.lock().unwrap().is_empty());

    send(&["gzip"], list).await;
    send(&["gzip"], fetch).await;
    let asked: Vec<_> = orion
        .asked()
        .into_iter()
        .map(|asked| asked.request)
        .collect();
    assert_eq!(
        asked,
        [Request::ListForFetch, Request::Fetch { is_clone: true }]
    );
}

/// Git with the programs that it started, which hold its connections.
async fn stop(git: &mut Child) {
    let group = format!("-{}", git.id().unwrap());
    let mut kill = Command::new("kill");
    let killed = kill.args(["-KILL", "--", &group]).status().await.unwrap();
    assert!(killed.success());
    git.wait().await.unwrap();
}

#[tokio::test]
async fn a_question_is_taken_back_when_git_stops() {
    let internet = Internet::start().await;
    let (orion, mut waiting) = Machine::waiting(&internet).await;
    let folder = started(HARBOUR).await;
    let mut fetch = orion
        .git(folder.path())
        .args(["fetch", "origin"])
        .process_group(0)
        .spawn()
        .unwrap();
    let question = waiting.recv().await.unwrap();
    assert_eq!(question.question.request, Request::ListForFetch);
    stop(&mut fetch).await;
    assert!(question.given_up.await.is_err());

    let bytes: Vec<u8> = std::iter::repeat_with(|| fastrand::u8(..))
        .take(8_000_000)
        .collect();
    fs::write(folder.path().join("large"), bytes).unwrap();
    run(folder.path(), &["add", "large"]).await;
    run(folder.path(), &["commit", "-qm", "large"]).await;
    let mut push = orion
        .git(folder.path())
        .args(["push", "origin", "main"])
        .process_group(0)
        .spawn()
        .unwrap();
    loop {
        let question = waiting.recv().await.unwrap();
        if question.question.request == Request::ListForPush {
            question.answer.send(with_login()).unwrap();
            continue;
        }

        stop(&mut push).await;
        assert!(question.given_up.await.is_err());
        break;
    }
}

#[tokio::test]
async fn git_follows_a_repository_that_moved_but_not_to_another_server() {
    let internet = Internet::start().await;
    let orion = Machine::control_plane(&internet).await;
    let folder = started("https://git.example.com/studio/old.git").await;
    let list = "info/refs?service=git-receive-pack";
    let moved = format!("{HARBOUR}/{list}");
    internet.say(
        &format!("git.example.com/studio/old.git/{list}"),
        301,
        &[("location", &moved)],
        "",
    );
    orion
        .run(folder.path(), &["push", "-q", "origin", "main"])
        .await;
    assert_eq!(internet.refs("studio/harbour").await, ["refs/heads/main"]);
    let asked: Vec<String> = orion
        .asked()
        .into_iter()
        .map(|question| question.repository)
        .collect();
    assert_eq!(asked[0], format!("{ADDRESS}/studio/old"));
    assert_eq!(asked[1], format!("{ADDRESS}/studio/harbour"));

    for (name, to) in [
        ("other", "https://git.example.org/studio/harbour.git"),
        ("plain", "http://git.example.com/studio/harbour.git"),
        (
            "login",
            "https://git:made-up@git.example.com/studio/harbour.git",
        ),
    ] {
        let from = format!("git.example.com/studio/{name}.git/info/refs?service=git-upload-pack");
        internet.say(&from, 302, &[("location", to)], "");
        let address = format!("{ADDRESS}/studio/{name}.git");
        let shown = orion.fail(folder.path(), &["ls-remote", &address]).await;
        assert!(shown.contains("sends Git to another server"), "{shown}");
    }
}

#[tokio::test]
async fn without_the_proxy_git_fails() {
    let internet = Internet::start().await;
    let mut orion = Machine::control_plane(&internet).await;
    let folder = started(HARBOUR).await;
    orion.process.kill().await.unwrap();
    let shown = orion.fail(folder.path(), &["fetch", "origin"]).await;
    assert!(shown.contains("127.0.0.1"), "{shown}");
    assert!(internet.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_lost_control_plane_node_and_a_silent_server_are_errors_that_git_shows() {
    let internet = Internet::start().await;
    let mut atlas = Machine::control_plane(&internet).await;
    let orion = Machine::worker(&internet, &atlas).await;
    let folder = started(HARBOUR).await;
    atlas.process.kill().await.unwrap();
    orion.fail(folder.path(), &["fetch", "origin"]).await;

    let refusing = Machine::deciding(&internet, |_| Answer::Refuse {
        reason: "This group may not fetch from here".to_owned(),
    })
    .await;
    let shown = refusing.fail(folder.path(), &["fetch", "origin"]).await;
    assert!(
        shown.contains("remote: This group may not fetch from here"),
        "{shown}"
    );
}

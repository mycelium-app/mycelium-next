//! `memory_server connect`, with a stand-in for Runtime at its socket.

#![allow(clippy::unwrap_used)]

use std::{path::Path, process::Stdio, time::Duration};

use memory_protocol::{
    contract::{CONTRACT, FromApp, ToApp},
    message::{ToWindow, Update},
};
use memory_server::connect::{CHANNEL_CLOSED, NOT_RUNNING, NOT_THE_CONTRACT, OTHER_VERSION};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    client::{RUNTIME_FOLDER_VARIABLE, socket_in},
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    mcp::Secret,
    raw::RawJson,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, unix::OwnedWriteHalf},
    process::{self, Child},
    sync::mpsc::{self, UnboundedReceiver},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(20);
const TOKEN: &str = "an-invented-token";

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    /// Answers the first message with `Waiting` and each later one with `Complete`.
    Answers,
    /// Refuses each message as one of more than 1 MiB.
    FindsTooLarge,
    ClosesEachChannel,
    /// Takes the first channel for one of a window.
    TakesTheFirstForAWindow,
    HasNoServer,
    IsNewer,
}

async fn write(writer: &mut OwnedWriteHalf, message: &FromServer) {
    let line = serde_json::to_string(message).unwrap() + "\n";
    let _ = writer.write_all(line.as_bytes()).await;
}

/// A folder with the socket of a Runtime, and each channel that was opened there.
fn runtime(behaviour: Behaviour) -> (TempDir, UnboundedReceiver<ChannelId>) {
    let folder = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(socket_in(folder.path())).unwrap();
    let (opened, channels) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut last_channel = 0;
        let mut messages = 0;
        while let Ok(Some(line)) = lines.next_line().await {
            let (id, command) = match serde_json::from_str(&line).unwrap() {
                FromClient::Hello { .. } => {
                    let newer = u32::from(behaviour == Behaviour::IsNewer);
                    let version = VERSION + newer;
                    write(&mut writer, &FromServer::Hello { version }).await;
                    continue;
                }
                FromClient::Request { id, command } => (id, command),
            };
            let mut event = None;
            let result = match command {
                Command::App(app::Command::OpenChannel { .. })
                    if behaviour == Behaviour::HasNoServer =>
                {
                    Err(CommandError {
                        reason: ErrorReason::Unavailable,
                        message: "memories does not run there".to_owned(),
                    })
                }
                Command::App(app::Command::OpenChannel { .. }) => {
                    last_channel += 1;
                    let channel = ChannelId(last_channel);
                    let _ = opened.send(channel);
                    Ok(Reply::App(app::Reply::ChannelOpened { channel }))
                }
                Command::App(app::Command::Send { .. })
                    if behaviour == Behaviour::FindsTooLarge =>
                {
                    Err(CommandError {
                        reason: ErrorReason::TooLarge,
                        message: "A message can have at most 1 MiB".to_owned(),
                    })
                }
                Command::App(app::Command::Send { channel, .. }) => {
                    messages += 1;
                    let answer = match messages {
                        1 => ToApp::Waiting,
                        _ => ToApp::Complete,
                    };
                    let is_window =
                        behaviour == Behaviour::TakesTheFirstForAWindow && channel == ChannelId(1);
                    let message = match is_window {
                        true => RawJson::of(&ToWindow::Update(Update::default())),
                        false => RawJson::of(&ToApp::Waiting),
                    };
                    let message = match behaviour {
                        Behaviour::TakesTheFirstForAWindow => message.unwrap(),
                        _ => RawJson::of(&answer).unwrap(),
                    };
                    event = Some(match behaviour {
                        Behaviour::ClosesEachChannel => Event::ChannelClosed {
                            channel,
                            reason: None,
                        },
                        _ => Event::Message { channel, message },
                    });
                    Ok(Reply::Done)
                }
                _ => Ok(Reply::Done),
            };
            write(&mut writer, &FromServer::Answer { id, result }).await;
            if let Some(event) = event {
                write(&mut writer, &FromServer::App(event)).await;
            }
        }
    });
    (folder, channels)
}

fn start(folder: &Path, argument: &str) -> Child {
    let mut command = process::Command::new(env!("CARGO_BIN_EXE_memory_server"));
    command
        .arg(argument)
        .env(RUNTIME_FOLDER_VARIABLE, folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command.spawn().unwrap()
}

fn first_line() -> String {
    let connect = FromApp::Connect {
        contract: CONTRACT,
        app: "Mycelium".to_owned(),
        address: "mycelium.example.com".to_owned(),
        token: Secret::new(TOKEN),
        ask: true,
    };
    serde_json::to_string(&connect).unwrap() + "\n"
}

/// The exit code and standard error of a program whose input stays open.
async fn ended(mut child: Child, lines: &[&str]) -> (Option<i32>, String) {
    let mut input = child.stdin.take().unwrap();
    for line in lines {
        let _ = input.write_all(line.as_bytes()).await;
    }

    let status = timeout(PATIENCE, child.wait()).await.unwrap().unwrap();
    let mut errors = String::new();
    let mut stderr = child.stderr.take().unwrap();
    stderr.read_to_string(&mut errors).await.unwrap();
    drop(input);
    (status.code(), errors)
}

fn assert_failed(ended: &(Option<i32>, String), code: u8) {
    let (exit, errors) = ended;
    assert_eq!(*exit, Some(i32::from(code)), "{errors}");
    assert_eq!(errors.lines().count(), 1, "{errors}");
    assert!(!errors.contains(TOKEN), "{errors}");
}

#[tokio::test]
async fn lines_pass_both_ways_until_standard_input_closes() {
    let (folder, _channels) = runtime(Behaviour::Answers);
    let mut child = start(folder.path(), "connect");
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();

    for (line, expected) in [
        (first_line(), r#""waiting""#),
        ("\"applied\"\n".to_owned(), r#""complete""#),
    ] {
        input.write_all(line.as_bytes()).await.unwrap();
        let answer = timeout(PATIENCE, output.next_line()).await;
        assert_eq!(answer.unwrap().unwrap().as_deref(), Some(expected));
    }

    drop(input);
    let status = timeout(PATIENCE, child.wait()).await.unwrap().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[tokio::test]
async fn a_line_that_is_not_of_the_contract_ends_it() {
    let nowhere = tempfile::tempdir().unwrap();
    let first = start(nowhere.path(), "connect");
    let first = ended(first, &["\"applied\"\n"]).await;
    let (folder, _channels) = runtime(Behaviour::Answers);
    let later = start(folder.path(), "connect");
    let line = format!("{{\"token\":\"{TOKEN}\"}}\n");
    let later = ended(later, &[&first_line(), &line]).await;

    assert_failed(&first, NOT_THE_CONTRACT);
    assert_failed(&later, NOT_THE_CONTRACT);
}

#[tokio::test]
async fn a_line_that_runtime_finds_too_large_ends_it() {
    let (folder, _channels) = runtime(Behaviour::FindsTooLarge);
    let child = start(folder.path(), "connect");

    let ended = ended(child, &[&first_line()]).await;

    assert_failed(&ended, NOT_THE_CONTRACT);
}

#[tokio::test]
async fn without_runtime_or_its_server_it_says_that_nothing_runs() {
    let nowhere = tempfile::tempdir().unwrap();
    let without_runtime = start(nowhere.path(), "connect");
    let without_runtime = ended(without_runtime, &[&first_line()]).await;
    let (folder, _channels) = runtime(Behaviour::HasNoServer);
    let without_server = start(folder.path(), "connect");
    let without_server = ended(without_server, &[&first_line()]).await;

    assert_failed(&without_runtime, NOT_RUNNING);
    assert_failed(&without_server, NOT_RUNNING);
}

#[tokio::test]
async fn a_runtime_of_another_version_is_said() {
    let (folder, _channels) = runtime(Behaviour::IsNewer);
    let child = start(folder.path(), "connect");

    let ended = ended(child, &[&first_line()]).await;

    assert_failed(&ended, OTHER_VERSION);
}

#[tokio::test]
async fn a_channel_that_closes_before_an_answer_is_opened_three_more_times() {
    let (folder, mut channels) = runtime(Behaviour::ClosesEachChannel);
    let child = start(folder.path(), "connect");

    let ended = ended(child, &[&first_line()]).await;

    assert_failed(&ended, CHANNEL_CLOSED);
    let mut opened = 0;
    while channels.try_recv().is_ok() {
        opened += 1;
    }

    assert_eq!(opened, 4);
}

#[tokio::test]
async fn what_is_meant_for_a_window_is_not_passed_on() {
    let (folder, mut channels) = runtime(Behaviour::TakesTheFirstForAWindow);
    let mut child = start(folder.path(), "connect");
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap()).lines();

    input.write_all(first_line().as_bytes()).await.unwrap();
    let answer = timeout(PATIENCE, output.next_line()).await;

    assert_eq!(answer.unwrap().unwrap().as_deref(), Some(r#""waiting""#));
    assert_eq!(channels.recv().await, Some(ChannelId(1)));
    assert_eq!(channels.recv().await, Some(ChannelId(2)));
}

#[tokio::test]
async fn another_argument_is_an_error() {
    let nowhere = tempfile::tempdir().unwrap();
    let child = start(nowhere.path(), "serve");

    let (code, errors) = ended(child, &[]).await;

    assert_ne!(code, Some(0));
    assert!(errors.contains("connect"), "{errors}");
}

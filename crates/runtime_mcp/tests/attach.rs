#![allow(clippy::unwrap_used)]

use std::{
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};

use serde_json::Value;
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    net::{
        TcpListener,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    process::{Child, Command},
    time::timeout,
};

const PATIENCE: Duration = Duration::from_secs(30);

fn start(file: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_runtime_mcp"))
        .arg("attach")
        .arg(file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

/// Listens on a new port, and writes it to `file` with `token`.
async fn listen(file: &Path, token: &str) -> TcpListener {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(file, format!("{port}\n{token}\n")).unwrap();
    listener
}

async fn accept(listener: &TcpListener) -> (Lines<BufReader<OwnedReadHalf>>, OwnedWriteHalf) {
    let (stream, _) = timeout(PATIENCE, listener.accept()).await.unwrap().unwrap();
    let (reading, writing) = stream.into_split();
    (BufReader::new(reading).lines(), writing)
}

async fn next(lines: &mut Lines<impl AsyncBufRead + Unpin>) -> String {
    let line = timeout(PATIENCE, lines.next_line()).await;
    line.unwrap().unwrap().unwrap()
}

async fn end(agent: Child) -> Output {
    let output = timeout(PATIENCE, agent.wait_with_output()).await;
    output.unwrap().unwrap()
}

#[tokio::test]
async fn the_agent_keeps_its_tools_when_the_server_restarts() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("tools");
    let mut agent = start(&file);
    let mut to_runtime = agent.stdin.take().unwrap();
    let mut from_runtime = BufReader::new(agent.stdout.take().unwrap()).lines();

    let listener = listen(&file, "first-token").await;
    let (mut received, mut writing) = accept(&listener).await;
    assert_eq!(next(&mut received).await, "first-token");
    let requests =
        "{\"id\":1,\"method\":\"tools/list\"}\n{\"id\":\"b\",\"method\":\"tools/call\"}\n";
    to_runtime.write_all(requests.as_bytes()).await.unwrap();
    assert!(next(&mut received).await.contains("tools/list"));
    assert!(next(&mut received).await.contains("tools/call"));
    writing
        .write_all(b"{\"id\":1,\"result\":{}}\n")
        .await
        .unwrap();
    assert_eq!(next(&mut from_runtime).await, "{\"id\":1,\"result\":{}}");

    let listener = listen(&file, "second-token").await;
    drop((received, writing));
    let lost: Value = serde_json::from_str(&next(&mut from_runtime).await).unwrap();
    assert_eq!(lost["id"], "b");
    assert!(lost["error"]["message"].is_string());

    let (mut received, _writing) = accept(&listener).await;
    assert_eq!(next(&mut received).await, "second-token");
    to_runtime
        .write_all(b"{\"id\":2,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    assert!(next(&mut received).await.contains("ping"));

    drop(to_runtime);
    assert!(end(agent).await.status.success());
}

#[tokio::test]
async fn a_refused_token_is_an_error_for_the_agent_that_does_not_show_it() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("tools");
    let listener = listen(&file, "refused-token").await;
    let mut agent = start(&file);
    let mut to_runtime = agent.stdin.take().unwrap();
    let mut from_runtime = BufReader::new(agent.stdout.take().unwrap()).lines();

    let (mut received, writing) = accept(&listener).await;
    assert_eq!(next(&mut received).await, "refused-token");
    to_runtime
        .write_all(b"{\"id\":1,\"method\":\"tools/list\"}\n")
        .await
        .unwrap();
    assert!(next(&mut received).await.contains("tools/list"));
    drop((received, writing));

    let answer = next(&mut from_runtime).await;
    let refused: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(refused["id"], 1);
    assert!(refused["error"]["message"].is_string());
    drop(to_runtime);
    let output = end(agent).await;
    assert!(output.status.success());
    let shown = answer + &String::from_utf8(output.stderr).unwrap();
    assert!(!shown.contains("refused-token"), "{shown}");
}

#[tokio::test]
async fn it_stops_with_its_agent_even_when_the_server_is_gone() {
    let folder = tempfile::tempdir().unwrap();
    let mut agent = start(&folder.path().join("missing"));

    drop(agent.stdin.take());

    assert!(end(agent).await.status.success());
}

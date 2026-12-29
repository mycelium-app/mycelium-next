//! Runs itself again as an app's server, with this test as its Runtime.

#![allow(clippy::unwrap_used)]

use std::{env, process::Stdio};

use runtime_client::app::{RequestError, Runtime, connect};
use runtime_protocol::{
    app::{self, Address, Event, NetworkIdentity, Record, Scope, Started},
    command::{Command, FromClient, FromServer, Reply, VERSION},
    id::{AppId, MachineId},
    raw::RawJson,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command as Process},
    sync::mpsc::UnboundedReceiver,
};

const IS_SERVER: &str = "TEST_IS_THE_SERVER_OF_AN_APP";
const WAITING: usize = 10_000;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if env::var_os(IS_SERVER).is_some() {
        let (runtime, messages) = connect().await.unwrap();
        run_server(runtime, messages).await;
    } else {
        an_answer_arrives_while_events_wait_and_the_server_ends_with_its_input().await;
        println!(
            "test an_answer_arrives_while_events_wait_and_the_server_ends_with_its_input ... ok"
        );
    }
}

/// Asks before it reads any event. All that Runtime sent before the answer is then there.
async fn run_server(runtime: Runtime, mut messages: UnboundedReceiver<FromServer>) {
    let record = runtime.read(address()).await.unwrap().unwrap();
    assert_eq!(record.value.as_str(), "\"harbour\"");

    let first = messages.try_recv().unwrap();
    assert!(matches!(first, FromServer::App(Event::Started(_))));
    let mut waited = 0;
    while let Ok(message) = messages.try_recv() {
        assert_eq!(message, FromServer::NetworkChanged);
        waited += 1;
    }

    assert_eq!(waited, WAITING);
    assert_eq!(messages.recv().await, None);
    let after = runtime.read(address()).await;
    assert!(matches!(after, Err(RequestError::Disconnected)));
}

async fn an_answer_arrives_while_events_wait_and_the_server_ends_with_its_input() {
    let mut server = Server::start();
    let FromClient::Hello { version } = server.receive().await else {
        panic!("the server did not begin with hello");
    };
    assert_eq!(version, VERSION);
    server.send(&FromServer::Hello { version }).await;
    server
        .send(&FromServer::App(Event::Started(started())))
        .await;
    for _ in 0..WAITING {
        server.send(&FromServer::NetworkChanged).await;
    }

    let FromClient::Request { id, command } = server.receive().await else {
        panic!("the server did not ask");
    };
    let read = app::Command::Read { address: address() };
    assert_eq!(command, Command::App(read));
    let record = Record {
        address: address(),
        value: RawJson::parse("\"harbour\"".to_owned()).unwrap(),
        version: 1,
    };
    let result = Ok(Reply::App(app::Reply::Record(Some(record))));
    server.send(&FromServer::Answer { id, result }).await;

    let Server {
        mut process, input, ..
    } = server;
    drop(input);
    assert!(process.wait().await.unwrap().success());
}

struct Server {
    process: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
}

impl Server {
    fn start() -> Self {
        let mut process = Process::new(env::current_exe().unwrap())
            .env(IS_SERVER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        Self {
            input: process.stdin.take().unwrap(),
            output: BufReader::new(process.stdout.take().unwrap()).lines(),
            process,
        }
    }

    async fn receive(&mut self) -> FromClient {
        let line = self.output.next_line().await.unwrap().unwrap();
        serde_json::from_str(&line).unwrap()
    }

    async fn send(&mut self, message: &FromServer) {
        let line = serde_json::to_string(message).unwrap() + "\n";
        self.input.write_all(line.as_bytes()).await.unwrap();
    }
}

fn address() -> Address {
    Address {
        scope: Scope::Network,
        key: "name".to_owned(),
    }
}

fn started() -> Started {
    Started {
        app: AppId::new("swarm"),
        network: Some(NetworkIdentity {
            id: "harbour".to_owned(),
            machine: MachineId::new("atlas"),
            key: RawJson::parse("{}".to_owned()).unwrap(),
        }),
    }
}

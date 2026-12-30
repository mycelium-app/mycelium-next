#![allow(clippy::unwrap_used)]

use std::{
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{net::UnixListener, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use runtime_client::{Connection, Lost, Remedy, Update};
use runtime_protocol::command::{FromServer, VERSION};
use tempfile::TempDir;
use tokio::sync::mpsc::UnboundedReceiver;

const SOCKET: &str = "TEST_SERVER_SOCKET";
const SERVER_VERSION: &str = "TEST_SERVER_VERSION";
const OLDER: &str = "Mycelium Runtime is running an older version";
const DIFFERENT: &str = "Mycelium Runtime is running a different version from this app";
const NOT_RUNNING: &str = "Mycelium Runtime is not running";
const REFUSED: &str = "Mycelium Runtime could not start. Other users can open /run/example. Run `chmod 700` on it, or choose another folder";

fn socket_in(folder: &TempDir) -> PathBuf {
    folder.path().join("server.sock")
}

/// Opens the app's connection, with `server` as the program that it starts.
fn open(folder: &TempDir, server: &str) -> (Connection, UnboundedReceiver<Update>) {
    let servers = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/servers");
    runtime_client::open(socket_in(folder), servers.join(server)).unwrap()
}

/// What the app says next, once it is not busy with the server.
fn lost(updates: &mut UnboundedReceiver<Update>) -> Lost {
    loop {
        match updates.blocking_recv().unwrap() {
            Update::Disconnected(lost) => return lost,
            Update::Connecting => {}
            update => panic!("connected: {update:?}"),
        }
    }
}

/// The first reason that is not `reason`.
fn reason_after(reason: &str, updates: &mut UnboundedReceiver<Update>) -> String {
    let mut reasons = std::iter::from_fn(|| Some(lost(updates).reason));
    reasons.find(|now| now != reason).unwrap()
}

struct OtherServer(Child);

impl OtherServer {
    /// Runs `answers_as_another_version` in a process of its own.
    fn start(folder: &TempDir, version: u32) -> Self {
        Self::run(Command::new(env::current_exe().unwrap()), folder, version)
    }

    /// One that goes on when it is asked to stop.
    fn start_stubborn(folder: &TempDir, version: u32) -> Self {
        let mut shell = Command::new("sh");
        shell
            .args(["-c", "trap '' TERM; exec \"$0\" \"$@\""])
            .arg(env::current_exe().unwrap());
        Self::run(shell, folder, version)
    }

    fn run(mut command: Command, folder: &TempDir, version: u32) -> Self {
        let mut process = command
            .args(["--exact", "answers_as_another_version"])
            .args(["--ignored", "--nocapture"])
            .env(SOCKET, socket_in(folder))
            .env(SERVER_VERSION, version.to_string())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(process.stdout.take().unwrap());
        let mut lines = output.lines().map(Result::unwrap);
        assert!(lines.any(|line| line.ends_with("listening")));
        Self(process)
    }
}

impl Drop for OtherServer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "other tests start it as a server"]
fn answers_as_another_version() {
    let listener = UnixListener::bind(env::var_os(SOCKET).unwrap()).unwrap();
    let version = env::var(SERVER_VERSION).unwrap().parse().unwrap();
    let hello = serde_json::to_string(&FromServer::Hello { version }).unwrap();
    println!("listening");
    let mut clients = Vec::new();
    for client in listener.incoming() {
        let mut client = client.unwrap();
        let _ = writeln!(client, "{hello}");
        clients.push(client);
    }
}

/// Greets every client, and tells what each one asks for and, after that, that
/// it left.
fn listen(listener: UnixListener, seen: mpsc::Sender<Option<String>>) {
    for client in listener.incoming() {
        let mut client = client.unwrap();
        let seen = seen.clone();
        thread::spawn(move || {
            let hello = FromServer::Hello { version: VERSION };
            let _ = writeln!(client, "{}", serde_json::to_string(&hello).unwrap());
            let mut lines = BufReader::new(client).lines().skip(1).peekable();
            let asks = lines.peek().is_some();
            for line in lines {
                seen.send(Some(line.unwrap())).unwrap();
            }

            if asks {
                seen.send(None).unwrap();
            }
        });
    }
}

#[test]
fn a_connection_apart_closes_while_its_answer_is_awaited() {
    let folder = tempfile::tempdir().unwrap();
    let listener = UnixListener::bind(socket_in(&folder)).unwrap();
    let (seen, clients) = mpsc::channel();
    thread::spawn(move || listen(listener, seen));
    let (connection, mut updates) = open(&folder, "refuses");
    while !matches!(updates.blocking_recv().unwrap(), Update::Connected) {}

    let apart = connection.apart();
    let _answer = apart.request(runtime_protocol::command::Command::ConfirmNetwork);
    let next = || clients.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(next().unwrap().contains("confirm_network"));

    drop(apart);
    assert_eq!(next(), None);
}

#[test]
fn a_server_that_cannot_start_says_why_until_it_is_started_again() {
    let folder = tempfile::tempdir().unwrap();
    let (_connection, mut updates) = open(&folder, "refuses");

    let reasons = [(); 2].map(|()| lost(&mut updates).reason);

    assert_eq!(reasons, [REFUSED, REFUSED]);
}

#[test]
fn a_message_from_an_earlier_start_is_not_shown() {
    let folder = tempfile::tempdir().unwrap();
    let log = folder.path().join("runtime_server.log");
    fs::write(log, "Error: An old reason\n").unwrap();
    let (_connection, mut updates) = open(&folder, "says_nothing");

    let reason = lost(&mut updates).reason;

    assert!(reason.starts_with("Mycelium Runtime stopped while starting: exit status: 1"));
    assert!(!reason.contains("An old reason"));
}

#[test]
fn an_older_server_is_replaced_once_that_is_asked_for() {
    let folder = tempfile::tempdir().unwrap();
    let mut older = OtherServer::start(&folder, VERSION - 1);
    let (connection, mut updates) = open(&folder, "refuses");

    let found = [(); 2].map(|()| lost(&mut updates));
    let running = Lost {
        reason: OLDER.to_owned(),
        remedy: Some(Remedy::Restart),
    };
    assert_eq!(found, [running.clone(), running.clone()]);
    assert!(older.0.try_wait().unwrap().is_none());

    connection.restart_runtime();
    assert_eq!(older.0.wait().unwrap().signal(), Some(15));
    assert_eq!(reason_after(OLDER, &mut updates), REFUSED);
}

/// A package of Runtime from this time, whose server fails with `REFUSED`.
fn package(folder: &TempDir, name: &str, built: u32) -> PathBuf {
    let package = folder.path().join(name);
    let share = package.join("share/mycelium-runtime");
    fs::create_dir_all(&share).unwrap();
    fs::write(share.join("built"), format!("{built}\n")).unwrap();
    fs::create_dir(package.join("bin")).unwrap();
    let program = package.join("bin/runtime_server");
    let refuses = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/servers/refuses");
    fs::copy(refuses, &program).unwrap();
    program
}

/// Runs a server that answers, as if it came from the package of `program`.
fn start_from(program: &Path, folder: &TempDir, version: u32) -> OtherServer {
    let answers = program.with_file_name(".runtime_server-wrapped");
    let mut copy = Command::new("cp");
    copy.arg(env::current_exe().unwrap()).arg(&answers);
    assert!(copy.status().unwrap().success());
    OtherServer::run(Command::new(answers), folder, version)
}

#[test]
fn only_the_newer_of_two_windows_replaces_the_server() {
    let folder = tempfile::tempdir().unwrap();
    let older = package(&folder, "older", 1_000);
    let newer = package(&folder, "newer", 2_000);
    let mut older_server = start_from(&older, &folder, VERSION);
    let open = |program: &PathBuf| runtime_client::open(socket_in(&folder), program.clone());
    let (older_window, mut told_older) = open(&older).unwrap();
    let (newer_window, mut told_newer) = open(&newer).unwrap();

    let connected = |update| matches!(update, Some(Update::Connected));
    assert!(connected(told_older.blocking_recv()));
    assert!(connected(told_newer.blocking_recv()));
    let offered = told_newer.blocking_recv().unwrap();
    assert!(
        matches!(&offered, Update::OtherServer(lost) if lost.reason == DIFFERENT && lost.remedy == Some(Remedy::Restart)),
        "{offered:?}"
    );

    newer_window.restart_runtime();
    assert_eq!(older_server.0.wait().unwrap().signal(), Some(15));
    assert_eq!(lost(&mut told_newer).reason, REFUSED);
    fs::remove_file(socket_in(&folder)).unwrap();
    let mut newer_server = start_from(&newer, &folder, VERSION);
    while !connected(told_older.blocking_recv()) {}
    while !connected(told_newer.blocking_recv()) {}

    for (window, mut told) in [(older_window, told_older), (newer_window, told_newer)] {
        window.restart_runtime();
        drop(window);
        let next = told.blocking_recv();
        assert!(next.is_none(), "{next:?}");
    }

    assert!(newer_server.0.try_wait().unwrap().is_none());
}

#[test]
fn an_older_window_starts_the_newer_server_that_it_has_seen() {
    for version in [VERSION, VERSION + 1] {
        let folder = tempfile::tempdir().unwrap();
        let older = package(&folder, "older", 1_000);
        let newer = package(&folder, "newer", 2_000);
        fs::write(
            &older,
            "#!/bin/sh\necho 'Error: The older one' >&2\nexit 1\n",
        )
        .unwrap();
        let mut server = start_from(&newer, &folder, version);
        let (window, mut updates) = runtime_client::open(socket_in(&folder), older).unwrap();
        let seen = updates.blocking_recv().unwrap();
        assert!(!matches!(seen, Update::Connecting), "{seen:?}");
        server.0.kill().unwrap();
        server.0.wait().unwrap();
        while lost(&mut updates).reason != NOT_RUNNING {}

        window.start_runtime();

        assert_eq!(reason_after(NOT_RUNNING, &mut updates), REFUSED);
    }
}

#[test]
fn this_apps_own_server_is_used_until_its_program_is_replaced() {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("runtime_server");
    fs::copy(env::current_exe().unwrap(), &program).unwrap();
    let mut own = OtherServer::run(Command::new(&program), &folder, VERSION);
    let connect = || runtime_client::open(socket_in(&folder), program.clone()).unwrap();

    let (_connection, mut before) = connect();
    assert!(matches!(before.blocking_recv().unwrap(), Update::Connected));
    fs::remove_file(&program).unwrap();
    fs::write(&program, "rebuilt").unwrap();
    let (_connection, mut after) = connect();
    assert!(matches!(after.blocking_recv().unwrap(), Update::Connected));
    assert!(matches!(
        after.blocking_recv().unwrap(),
        Update::OtherServer(_)
    ));

    own.0.kill().unwrap();
    own.0.wait().unwrap();
    assert!(matches!(
        before.blocking_recv().unwrap(),
        Update::Disconnected(_)
    ));
}

#[test]
fn the_next_server_waits_until_the_older_one_is_gone() {
    let folder = tempfile::tempdir().unwrap();
    let mut older = OtherServer::start_stubborn(&folder, VERSION - 1);
    let (connection, mut updates) = open(&folder, "refuses");
    assert_eq!(lost(&mut updates).reason, OLDER);

    connection.restart_runtime();
    let mut next = || updates.blocking_recv().unwrap();
    while !matches!(next(), Update::Connecting) {}
    assert!(matches!(next(), Update::Connecting));
    assert!(matches!(next(), Update::Connecting));

    older.0.kill().unwrap();
    older.0.wait().unwrap();
    assert_eq!(lost(&mut updates).reason, REFUSED);
}

#[test]
fn a_server_of_another_version_is_not_replaced_when_it_stops_by_itself() {
    let folder = tempfile::tempdir().unwrap();
    let mut older = OtherServer::start(&folder, VERSION - 1);
    let (_connection, mut updates) = open(&folder, "refuses");
    assert_eq!(lost(&mut updates).reason, OLDER);

    older.0.kill().unwrap();
    older.0.wait().unwrap();

    let reason = reason_after(OLDER, &mut updates);
    assert_eq!(reason, NOT_RUNNING);
}

#[test]
fn a_request_to_restart_does_not_outlive_the_server_it_was_about() {
    let folder = tempfile::tempdir().unwrap();
    let (connection, mut updates) = open(&folder, "refuses");
    assert_eq!(lost(&mut updates).reason, REFUSED);
    connection.restart_runtime();
    while !matches!(updates.blocking_recv().unwrap(), Update::Connecting) {}
    assert_eq!(lost(&mut updates).reason, REFUSED);

    let mut older = OtherServer::start(&folder, VERSION - 1);

    assert_eq!(reason_after(REFUSED, &mut updates), OLDER);
    assert_eq!(lost(&mut updates).reason, OLDER);
    assert!(older.0.try_wait().unwrap().is_none());
}

#[test]
fn an_older_server_is_named_after_a_start_that_failed() {
    let folder = tempfile::tempdir().unwrap();
    let (_connection, mut updates) = open(&folder, "refuses");
    assert_eq!(lost(&mut updates).reason, REFUSED);

    let _older = OtherServer::start(&folder, VERSION - 1);

    assert_eq!(reason_after(REFUSED, &mut updates), OLDER);
}

#[test]
fn a_newer_server_asks_for_an_update_of_the_app() {
    let folder = tempfile::tempdir().unwrap();
    let _newer = OtherServer::start(&folder, VERSION + 1);
    let (_connection, mut updates) = open(&folder, "refuses");

    let newer = Lost {
        reason: "Mycelium Runtime is running a newer version. Close this app and open it again"
            .to_owned(),
        remedy: None,
    };
    assert_eq!(lost(&mut updates), newer);
}

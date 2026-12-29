#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
};

use runtime_protocol::command::{Command, FromClient, FromServer, Reply, VERSION};
use serde_json::json;

use crate::server::{Folders, Server};

fn list_chats(id: u64) -> FromClient {
    FromClient::Request {
        id,
        command: Command::ListChats {
            tags: BTreeSet::new(),
        },
    }
}

#[test]
fn only_the_persons_user_can_reach_the_socket() {
    let folders = Folders::new();
    let server = Server::start(&folders);

    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

    assert_eq!(mode(folders.runtime()), 0o700);
    assert_eq!(mode(folders.data()), 0o700);
    assert_eq!(mode(&folders.socket()), 0o600);
    drop(server);
}

#[test]
fn a_folder_that_others_can_open_is_refused() {
    let folders = Folders::new();
    fs::create_dir(folders.runtime()).unwrap();
    fs::set_permissions(folders.runtime(), fs::Permissions::from_mode(0o755)).unwrap();

    let error = Server::fail_to_start(&folders);

    assert!(error.contains("Other users can open"), "{error}");
}

#[test]
fn a_server_repairs_the_permissions_of_its_own_folders() {
    let folders = Folders::new();
    drop(Server::start(&folders));

    for changed in [0o777, 0o000] {
        for folder in [folders.data(), folders.runtime()] {
            fs::set_permissions(folder, fs::Permissions::from_mode(changed)).unwrap();
        }

        let _server = Server::start(&folders);

        for folder in [folders.data(), folders.runtime()] {
            let mode = fs::metadata(folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }
}

#[test]
fn a_second_server_says_that_one_is_running() {
    let folders = Folders::new();
    let server = Server::start(&folders);

    let error = Server::fail_to_start(&folders);

    assert!(error.contains("already running"), "{error}");
    let mut client = server.connect();
    client.send(&list_chats(1));
    assert!(matches!(client.receive(), FromServer::Answer { id: 1, .. }));
}

#[test]
fn a_client_that_never_ends_its_line_is_disconnected() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut stream = UnixStream::connect(folders.socket()).unwrap();
    let part = vec![b'a'; 1024 * 1024];

    let sent = (0..80).take_while(|_| stream.write_all(&part).is_ok());

    assert!(sent.count() < 80);
    drop(server);
}

#[test]
fn a_server_starts_after_one_that_was_killed() {
    let folders = Folders::new();
    Server::start(&folders).kill();
    assert!(folders.socket().exists());

    let server = Server::start(&folders);

    server.connect();
}

#[test]
fn a_clean_stop_removes_the_socket() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();

    let status = server.stop();

    assert!(status.success());
    assert!(!folders.socket().exists());
    assert_eq!(client.receive_line(), "");
}

#[test]
fn a_client_of_another_version_is_told_and_disconnected() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect_without_hello();

    client.send(&FromClient::Hello {
        version: VERSION + 1,
    });

    assert_eq!(client.receive(), FromServer::Hello { version: VERSION });
    assert_eq!(client.receive_line(), "");
}

#[test]
fn an_unknown_command_gets_an_answer_and_the_connection_stays_open() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();

    client.send(&json!({ "request": { "id": 1, "command": { "from_the_future": {} } } }));
    client.send(&list_chats(2));

    assert!(matches!(
        client.receive(),
        FromServer::Answer {
            id: 1,
            result: Err(_)
        }
    ));
    assert_eq!(
        client.receive(),
        FromServer::Answer {
            id: 2,
            result: Ok(Reply::Chats(Vec::new()))
        }
    );
}

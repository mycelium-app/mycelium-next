//! An app that uses the connection of another one, against a stand-in for that.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use runtime_client::{Connection, Update};
use runtime_protocol::{
    command::{FromClient, FromServer, Reply, VERSION},
    id::ChatId,
};
use runtime_viewer::{App, Guest};
use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{mpsc, watch},
    time::Instant,
};

async fn say(stream: &mut BufReader<UnixStream>, message: &impl Serialize) {
    let line = serde_json::to_string(message).unwrap() + "\n";
    stream.write_all(line.as_bytes()).await.unwrap();
}

async fn hear(stream: &mut BufReader<UnixStream>) -> FromClient {
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_desktop_closes_with_the_connection_once_the_app_was_not_used_for_a_while() {
    let (streams, mut opened) = mpsc::unbounded_channel();
    let (apps, windows) = mpsc::unbounded_channel();
    let uses = watch::Sender::new(1);
    let guest = Guest {
        uses: uses.subscribe(),
        apps: windows,
        open: move || {
            let (ours, theirs) = UnixStream::pair().unwrap();
            streams.send(theirs).unwrap();
            async move { Some(ours) }
        },
    };
    tokio::spawn(guest.run());
    let (connection, requests) = Connection::new();
    let (updates, mut updated) = mpsc::unbounded_channel();
    assert!(apps.send(App { requests, updates }).is_ok());
    let mut next = async || {
        let mut stream = BufReader::new(opened.recv().await.unwrap());
        assert!(matches!(hear(&mut stream).await, FromClient::Hello { .. }));
        say(&mut stream, &FromServer::Hello { version: VERSION }).await;
        stream
    };
    let mut window = next().await;
    while !matches!(updated.recv().await.unwrap(), Update::Connected) {}
    let _desktop = connection.desktop(ChatId::generate());
    let mut desktop = next().await;
    let FromClient::Request { id, .. } = hear(&mut desktop).await else {
        panic!("it asks for no desktop");
    };
    let result = Ok(Reply::Done);
    say(&mut desktop, &FromServer::Answer { id, result }).await;

    let left = Instant::now();
    uses.send_replace(0);

    for stream in [&mut desktop, &mut window] {
        assert_eq!(stream.read_to_end(&mut Vec::new()).await.unwrap(), 0);
    }

    assert_eq!(left.elapsed(), Duration::from_secs(30));
}

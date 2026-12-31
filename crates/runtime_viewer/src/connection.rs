//! An app's connection, as `runtime_client` has it to the Runtime of its own
//! machine, over the network.

use std::time::Duration;

use runtime_client::{Lost, Request, Update};
use runtime_mesh::Stream;
use runtime_protocol::{
    client::{Client, ConnectError, RequestError},
    command::{Command, FromServer, VERSION},
    id::MachineId,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until},
};

use crate::member::{NotOpened, Visit};

const RETRY: Duration = Duration::from_millis(500);
/// How long it may look for a node before the person is told.
const LOOKS_FOR: Duration = Duration::from_secs(10);
const NO_CONNECTION: &str = "No connection to your network";
const NEWER_NETWORK: &str =
    "Your network runs a newer version of Mycelium Runtime. Update this app";
const OLDER_NETWORK: &str =
    "Your network runs an older version of Mycelium Runtime. Update it there";

/// Serves the app at one node after another. Returns once the app is gone. A network that is
/// newer than the app is `Update::OtherServer`: only a newer app helps.
pub(crate) async fn keep_connected(
    visit: &Visit<'_>,
    requests: &mut mpsc::UnboundedReceiver<Request>,
    updates: &mpsc::UnboundedSender<Update>,
) {
    let mut lost_at = Instant::now();

    loop {
        match connect(visit).await {
            Ok((node, client, messages)) => {
                let _ = updates.send(Update::Connected);

                if serve(visit, &node, &client, messages, requests, updates).await {
                    return;
                }

                lost_at = Instant::now();
                let _ = updates.send(Update::Connecting);
            }
            Err(Some(NotConnected::NeedsNewerApp)) => {
                let _ = updates.send(Update::OtherServer(lost(NEWER_NETWORK.to_owned())));
            }
            Err(Some(NotConnected::Refused(reason))) => {
                let _ = updates.send(Update::Disconnected(lost(reason)));
            }
            Err(None) if lost_at.elapsed() < LOOKS_FOR => {
                let _ = updates.send(Update::Connecting);
            }
            Err(None) => {
                let _ = updates.send(Update::Disconnected(lost(NO_CONNECTION.to_owned())));
            }
        }

        if !refuse_for(RETRY, requests).await {
            return;
        }
    }
}

pub(crate) fn lost(reason: String) -> Lost {
    Lost {
        reason,
        remedy: None,
    }
}

/// What a node said against the app.
enum NotConnected {
    NeedsNewerApp,
    Refused(String),
}

type Connected = (MachineId, Client, mpsc::UnboundedReceiver<FromServer>);

/// The first node that takes the app, or what one said against it.
async fn connect(visit: &Visit<'_>) -> Result<Connected, Option<NotConnected>> {
    let mut reason = None;

    for node in visit.nodes() {
        let stream = match visit.open_app(&node).await {
            Ok(stream) => stream,
            Err(NotOpened::NoNode) => continue,
            Err(NotOpened::Refused(error)) => {
                reason = Some(NotConnected::Refused(error.message));
                continue;
            }
        };

        match client_over(stream).await {
            Ok((client, messages)) => return Ok((node, client, messages)),
            Err(ConnectError::DifferentVersion { server, .. }) => {
                reason = Some(match server > VERSION {
                    true => NotConnected::NeedsNewerApp,
                    false => NotConnected::Refused(OLDER_NETWORK.to_owned()),
                });
            }
            Err(_) => {}
        }
    }

    Err(reason)
}

async fn client_over(
    stream: Stream,
) -> Result<(Client, mpsc::UnboundedReceiver<FromServer>), ConnectError> {
    let (messages, received) = mpsc::unbounded_channel();
    let on_message = move |message| {
        let _ = messages.send(message);
    };
    let client = Client::over(stream.recv, stream.send, on_message).await?;

    Ok((client, received))
}

/// Returns whether the app is gone, and not the node.
async fn serve(
    visit: &Visit<'_>,
    node: &MachineId,
    client: &Client,
    mut messages: mpsc::UnboundedReceiver<FromServer>,
    requests: &mut mpsc::UnboundedReceiver<Request>,
    updates: &mpsc::UnboundedSender<Update>,
) -> bool {
    loop {
        tokio::select! {
            message = messages.recv() => match message {
                Some(message) => {
                    let _ = updates.send(Update::Message(message));
                }
                None => return false,
            },
            request = requests.recv() => match request {
                Some(Request::Command { command, answer }) => pass_on(client, command, answer),
                Some(Request::Apart(requests)) => {
                    if let Ok(stream) = visit.open_app(node).await {
                        tokio::spawn(serve_apart(stream, requests));
                    }
                }
                Some(_) => {}
                None => return true,
            },
        }
    }
}

fn pass_on(client: &Client, command: Command, answer: oneshot::Sender<runtime_client::Answer>) {
    let reply = client.request(command);
    tokio::spawn(async move {
        let _ = answer.send(reply.await);
    });
}

async fn serve_apart(stream: Stream, mut requests: mpsc::UnboundedReceiver<Request>) {
    let Ok((client, _messages)) = client_over(stream).await else {
        return;
    };

    while let Some(request) = requests.recv().await {
        if let Request::Command { command, answer } = request {
            pass_on(&client, command, answer);
        }
    }
}

/// Answers every command with the loss of the connection. Returns whether the
/// app is still there.
async fn refuse_for(time: Duration, requests: &mut mpsc::UnboundedReceiver<Request>) -> bool {
    let until = Instant::now() + time;

    loop {
        tokio::select! {
            () = sleep_until(until) => return true,
            request = requests.recv() => match request {
                Some(Request::Command { answer, .. }) => {
                    let _ = answer.send(Err(RequestError::Disconnected));
                }
                Some(_) => {}
                None => return false,
            },
        }
    }
}

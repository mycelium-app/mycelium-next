//! `memory_server connect`: passes the messages of a connected app between
//! standard input and output and the server on this machine.

use memory_protocol::{
    APP,
    contract::{FromApp, ToApp},
};
use runtime_protocol::{
    app::{self, ChannelId, Event},
    client::{self, Client, ConnectError, RequestError},
    command::{Command, ErrorReason, FromServer, Reply},
    id::AppId,
    raw::RawJson,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines, Stdin};

/// A line is not a message of the contract, or is longer than 1 MiB.
pub const NOT_THE_CONTRACT: u8 = 64;
/// Runtime or the Memories server is not running.
pub const NOT_RUNNING: u8 = 69;
/// The channel to the server closed.
pub const CHANNEL_CLOSED: u8 = 75;
/// The running Runtime is of another protocol version.
pub const OTHER_VERSION: u8 = 76;

/// How many more channels are opened for one that closes before an answer.
const MORE_CHANNELS: usize = 3;

enum Failed {
    NotTheContract,
    NotRunning,
    ChannelClosed,
    OtherVersion,
}

/// Serves one app until it closes standard input, and returns the exit code.
/// What went wrong is one line on standard error, without any message.
pub async fn run() -> u8 {
    let Err(failed) = pass_on().await else {
        return 0;
    };
    let (code, message) = match failed {
        Failed::NotTheContract => (
            NOT_THE_CONTRACT,
            "a line is not a message that Memories knows, or is longer than 1 MiB",
        ),
        Failed::NotRunning => (NOT_RUNNING, "Mycelium Runtime or Memories is not running"),
        Failed::ChannelClosed => (CHANNEL_CLOSED, "the connection to Memories closed"),
        Failed::OtherVersion => (
            OTHER_VERSION,
            "Mycelium Runtime is of another version. Restart it",
        ),
    };
    eprintln!("memory_server connect: {message}");
    code
}

async fn pass_on() -> Result<(), Failed> {
    let mut input = BufReader::new(tokio::io::stdin()).lines();
    let Some(connect) = read_line(&mut input).await? else {
        return Ok(());
    };
    if !matches!(connect.read::<FromApp>(), Ok(FromApp::Connect { .. })) {
        return Err(Failed::NotTheContract);
    }

    let folder = client::runtime_folder().ok_or(Failed::NotRunning)?;
    let connected = Client::connect(&client::socket_in(&folder)).await;
    let (client, mut messages) = connected.map_err(|error| match error {
        ConnectError::DifferentVersion { .. } => Failed::OtherVersion,
        ConnectError::NotRunning(_) | ConnectError::Failed(_) => Failed::NotRunning,
    })?;
    let mut channel = open(&client, &connect).await?;
    let mut output = tokio::io::stdout();
    let mut is_answered = false;
    let mut more_channels = 0;
    loop {
        tokio::select! {
            line = read_line(&mut input), if is_answered => {
                let Some(line) = line? else {
                    return Ok(());
                };
                if line.read::<FromApp>().is_err() {
                    return Err(Failed::NotTheContract);
                }

                send(&client, channel, line).await?;
            }
            message = messages.recv() => match message {
                Some(FromServer::App(Event::Message { channel: from, message }))
                    if from == channel =>
                {
                    let read = message.read::<ToApp>();
                    if !is_answered && !read.as_ref().is_ok_and(is_first_answer) {
                        channel = open_another(&client, &connect, channel, &mut more_channels).await?;
                        continue;
                    }

                    if read.is_err() {
                        return Err(Failed::NotTheContract);
                    }

                    let line = message.as_str().replace(['\n', '\r'], " ") + "\n";
                    let written = output.write_all(line.as_bytes()).await;
                    if written.is_err() || output.flush().await.is_err() {
                        return Ok(());
                    }

                    is_answered = true;
                }
                Some(FromServer::App(Event::ChannelClosed { channel: closed, .. }))
                    if closed == channel =>
                {
                    if is_answered {
                        return Err(Failed::ChannelClosed);
                    }

                    channel = open_another(&client, &connect, channel, &mut more_channels).await?;
                }
                Some(_) => {}
                None => return Err(Failed::ChannelClosed),
            }
        }
    }
}

/// `None` once standard input is closed.
async fn read_line(input: &mut Lines<BufReader<Stdin>>) -> Result<Option<RawJson>, Failed> {
    let line = input.next_line().await;
    let line = line.map_err(|_| Failed::NotTheContract)?;
    let line = line.map(|line| RawJson::parse(line.trim().to_owned()));
    line.transpose().map_err(|_| Failed::NotTheContract)
}

/// Whether the server took the other end for an app.
fn is_first_answer(message: &ToApp) -> bool {
    match message {
        ToApp::Waiting
        | ToApp::Denied
        | ToApp::Expired
        | ToApp::NotConnected
        | ToApp::NoNetwork
        | ToApp::OtherContract { .. }
        | ToApp::Refused { .. }
        | ToApp::Connected => true,
        ToApp::Rules(_)
        | ToApp::Update { .. }
        | ToApp::Complete
        | ToApp::InReach(_)
        | ToApp::Answer { .. } => false,
    }
}

/// Opens a channel in the place of one that brought no answer.
async fn open_another(
    client: &Client,
    connect: &RawJson,
    channel: ChannelId,
    more_channels: &mut usize,
) -> Result<ChannelId, Failed> {
    let close = app::Command::CloseChannel { channel };
    let _ = client.request(Command::App(close)).await;
    if *more_channels == MORE_CHANNELS {
        return Err(Failed::ChannelClosed);
    }

    *more_channels += 1;
    open(client, connect).await
}

/// Opens a channel and sends the first message on it.
async fn open(client: &Client, connect: &RawJson) -> Result<ChannelId, Failed> {
    let open = app::Command::OpenChannel {
        app: AppId::new(APP),
        machine: None,
    };
    let opened = client.request(Command::App(open)).await;
    let Ok(Reply::App(app::Reply::ChannelOpened { channel })) = opened else {
        return Err(Failed::NotRunning);
    };
    send(client, channel, connect.clone()).await?;
    Ok(channel)
}

/// That the channel closed is heard of apart from this.
async fn send(client: &Client, channel: ChannelId, message: RawJson) -> Result<(), Failed> {
    let send = app::Command::Send { channel, message };
    let sent = client.request(Command::App(send)).await;
    match sent {
        Err(RequestError::Refused(error)) if error.reason == ErrorReason::TooLarge => {
            Err(Failed::NotTheContract)
        }
        _ => Ok(()),
    }
}

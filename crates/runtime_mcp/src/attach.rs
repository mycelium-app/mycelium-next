use std::{io, net::Ipv4Addr, path::Path, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader},
    net::TcpStream,
};

const FIRST_RETRY: Duration = Duration::from_millis(100);
const LONGEST_RETRY: Duration = Duration::from_secs(5);
const CONNECTION_LOST: i32 = -32000;

/// Passes an agent's MCP messages to the server and back, until the agent closes
/// `input`. `file` holds the server's port and, on the next line, the token that
/// says which chat it is. The token goes to the server and nowhere else.
///
/// It outlives the server, as the agent does. When the connection breaks, each
/// unanswered request gets an error, and the next ones wait for a new connection.
/// The file is read again each time, since a new server has another port and token.
pub async fn attach(
    input: impl AsyncRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
    file: &Path,
) -> anyhow::Result<()> {
    let mut from_agent = BufReader::new(input).lines();
    let mut unsent: Vec<String> = Vec::new();
    let mut wait = Duration::ZERO;
    loop {
        let stream = {
            let connecting = connect(file, &mut wait);
            tokio::pin!(connecting);
            loop {
                tokio::select! {
                    stream = &mut connecting => break stream,
                    line = from_agent.next_line() => match line? {
                        Some(line) => unsent.push(line),
                        None => return Ok(()),
                    },
                }
            }
        };
        let (reading, mut to_server) = stream.into_split();
        let mut from_server = BufReader::new(reading).lines();
        let mut unanswered: Vec<Value> = Vec::new();
        let mut is_open = true;
        for line in std::mem::take(&mut unsent) {
            note_sent(&mut unanswered, &line);
            is_open = is_open && write_line(&mut to_server, &line).await.is_ok();
        }

        while is_open {
            tokio::select! {
                line = from_agent.next_line() => {
                    let Some(line) = line? else {
                        return Ok(());
                    };
                    note_sent(&mut unanswered, &line);
                    is_open = write_line(&mut to_server, &line).await.is_ok();
                }
                line = from_server.next_line() => {
                    let Ok(Some(line)) = line else {
                        break;
                    };
                    wait = Duration::ZERO;
                    if let Some(id) = response_id(&line) {
                        unanswered.retain(|waiting| *waiting != id);
                    }

                    write_line(&mut output, &line).await?;
                }
            }
        }

        for id in unanswered {
            let message = "Runtime restarted before this finished. The tool may have run";
            let error = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": CONNECTION_LOST, "message": message },
            });
            write_line(&mut output, &error.to_string()).await?;
        }
    }
}

/// Waits longer each time, until the server has sent something: one that refuses
/// the token closes the connection without a word.
async fn connect(file: &Path, wait: &mut Duration) -> TcpStream {
    loop {
        tokio::time::sleep(*wait).await;
        *wait = (*wait * 2).clamp(FIRST_RETRY, LONGEST_RETRY);
        if let Ok(stream) = open(file).await {
            return stream;
        }
    }
}

async fn open(file: &Path) -> io::Result<TcpStream> {
    let text = std::fs::read_to_string(file)?;
    let mut lines = text.lines();
    let port = lines.next().and_then(|port| port.parse::<u16>().ok());
    let (Some(port), Some(token)) = (port, lines.next()) else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream.set_nodelay(true)?;
    write_line(&mut stream, token).await?;
    Ok(stream)
}

/// Keeps track of which requests still need an answer. One that the agent took
/// back never gets one.
fn note_sent(unanswered: &mut Vec<Value>, line: &str) {
    let Ok(mut message) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if message["method"] == "notifications/cancelled" {
        unanswered.retain(|waiting| *waiting != message["params"]["requestId"]);
    } else if message.get("method").is_some() {
        unanswered.extend(message.get_mut("id").map(Value::take));
    }
}

fn response_id(line: &str) -> Option<Value> {
    let mut message: Value = serde_json::from_str(line).ok()?;
    if message.get("method").is_some() {
        return None;
    }

    message.get_mut("id").map(Value::take)
}

async fn write_line(output: &mut (impl AsyncWrite + Unpin), line: &str) -> io::Result<()> {
    output.write_all(line.as_bytes()).await?;
    output.write_all(b"\n").await?;
    output.flush().await
}

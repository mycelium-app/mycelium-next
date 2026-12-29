//! Hears from the browser once a sign-in page sends it back to this computer.

use std::{io, time::Duration};

use runtime_protocol::mcp::Secret;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinSet,
    time::{sleep, timeout},
};

/// Always the same, because a person may have to register it with a server.
pub const RETURN_ADDRESS: &str = "http://127.0.0.1:4790/callback";

const HOST: &str = "127.0.0.1:4790";
const PATH: &str = "/callback";
const PORT_RETRY: Duration = Duration::from_millis(200);
const SLOW_REQUEST: Duration = Duration::from_secs(10);
const LONGEST_REQUEST: usize = 64 * 1024;

/// Answers with the whole address that the browser ended on. Gives up when
/// nobody waits for it any more.
pub async fn answer(mut answer: oneshot::Sender<Secret>) {
    let returned = tokio::select! {
        returned = wait_on(HOST) => returned,
        () = answer.closed() => return,
    };
    let _ = answer.send(Secret::new(format!("http://{HOST}{returned}")));
}

/// Another sign-in may hold the port for a moment, or another app for longer.
async fn wait_on(host: &str) -> String {
    loop {
        if let Ok(listener) = TcpListener::bind(host).await
            && let Ok(returned) = wait_for_return(&listener).await
        {
            return returned;
        }

        sleep(PORT_RETRY).await;
    }
}

/// The path and query of the first request that comes back from a sign-in page.
pub async fn wait_for_return(listener: &TcpListener) -> io::Result<String> {
    let mut visits = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (visit, _) = accepted?;
                visits.spawn(timeout(SLOW_REQUEST, serve(visit)));
            }
            Some(served) = visits.join_next() => {
                if let Ok(Ok(Ok(Some(returned)))) = served {
                    return Ok(returned);
                }
            }
        }
    }
}

async fn serve(mut visit: TcpStream) -> io::Result<Option<String>> {
    let mut request = Vec::new();
    while !request.windows(4).any(|end| end == b"\r\n\r\n") {
        let read = visit.read_buf(&mut request).await?;
        if read == 0 || request.len() > LONGEST_REQUEST {
            return Ok(None);
        }
    }

    let request = String::from_utf8_lossy(&request);
    let mut words = request.split_whitespace();
    let target = words.next().filter(|method| *method == "GET");
    let target = target.and(words.next()).unwrap_or_default();
    let returned = target
        .split_once('?')
        .filter(|(path, _)| *path == PATH)
        .map(|_| target.to_owned());
    let (status, text) = match returned {
        Some(_) => (
            "200 OK",
            "You can close this page and go back to Mycelium Runtime.",
        ),
        None => ("404 Not Found", "There is nothing here."),
    };
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Mycelium Runtime</title><p>{text}</p></html>"
    );
    let answer = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let written = async {
        visit.write_all(answer.as_bytes()).await?;
        visit.shutdown().await
    };
    let written = written.await;
    if returned.is_none() {
        written?;
    }

    Ok(returned)
}

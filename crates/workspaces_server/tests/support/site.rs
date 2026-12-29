//! The way to a server of Git through the filter of a policy.

use std::{fs, path::PathBuf};

use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

/// How the way answers.
pub enum Speaks {
    /// The filter lets nothing through.
    Refusal,
    /// The filter lets it through, and the server wants a login.
    WantsLogin,
    /// The filter waits for a person before the first request. The server then
    /// gives the files of a repository.
    FilesOnce {
        allowed: oneshot::Receiver<()>,
        files: PathBuf,
    },
}

pub struct Site {
    port: u16,
    scheme: &'static str,
    asked: mpsc::UnboundedReceiver<()>,
    task: JoinHandle<()>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Site {
    pub async fn open(speaks: Speaks) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let scheme = match speaks {
            Speaks::Refusal => "https",
            Speaks::WantsLogin | Speaks::FilesOnce { .. } => "http",
        };
        let (tell, asked) = mpsc::unbounded_channel();
        let task = tokio::spawn(serve(listener, speaks, tell));
        Self {
            port,
            scheme,
            asked,
            task,
        }
    }

    pub fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// A request without encryption reaches the server without a tunnel.
    pub fn scheme(&self) -> &'static str {
        self.scheme
    }

    /// Waits until something wants to go through.
    pub async fn asked(&mut self) {
        self.asked.recv().await.unwrap();
    }
}

async fn serve(listener: TcpListener, mut speaks: Speaks, tell: mpsc::UnboundedSender<()>) {
    let mut has_waited = false;
    loop {
        let (mut stream, _) = listener.accept().await.unwrap();
        let path = path_asked(&mut stream).await;
        let _ = tell.send(());
        let answer = match &mut speaks {
            Speaks::Refusal => answer("403 Forbidden", "", b""),
            Speaks::WantsLogin => {
                let wanted = "WWW-Authenticate: Basic realm=\"harbour\"\r\n";
                answer("401 Unauthorized", wanted, b"")
            }
            Speaks::FilesOnce { allowed, files } => {
                if !has_waited {
                    allowed.await.unwrap();
                    has_waited = true;
                }

                match fs::read(files.join(path)) {
                    Ok(bytes) => answer("200 OK", "", &bytes),
                    Err(_) => answer("404 Not Found", "", b""),
                }
            }
        };
        let _ = stream.write_all(&answer).await;
    }
}

/// The part of the address inside the repository.
async fn path_asked(stream: &mut TcpStream) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read_u8().await {
            Ok(byte) => head.push(byte),
            Err(_) => break,
        }
    }

    let head = String::from_utf8_lossy(&head);
    let address = head.split(' ').nth(1).unwrap_or_default();
    let address = address.split('?').next().unwrap_or_default();
    let inside = address.split_once("/harbour.git/");
    inside.map_or_else(String::new, |(_, path)| path.to_owned())
}

fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let head = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {length}\r\nConnection: close\r\n\r\n"
    );
    [head.as_bytes(), body].concat()
}

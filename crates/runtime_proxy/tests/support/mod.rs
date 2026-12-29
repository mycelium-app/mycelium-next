use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
};

use runtime_protocol::id::{AccountId, ChatId, MachineId};
use runtime_proxy::messages::{self, Answer, Command, Provider, Question, Reply};
use tempfile::TempDir;
use tokio::{
    io::{self, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UnixListener, UnixStream},
    process::{Child, Command as Process},
    sync::mpsc,
    task::JoinHandle,
};

pub const KEY: &str = "sk-0123456789-made-up";
pub const PASS: &str = "pass-0123456789";

type Seen<T> = Arc<Mutex<Vec<T>>>;

/// One machine's `runtime_proxy`, with the test playing its server.
pub struct Machine {
    pub folder: TempDir,
    pub process: Child,
    pub port: u16,
    pub questions: Seen<Question>,
    /// Whose key the server gives out.
    pub account: AccountId,
    /// Every byte the server got for its agents from another machine.
    pub received: Seen<u8>,
    pub server: JoinHandle<()>,
}

impl Machine {
    /// Holds the key, and calls the provider at `address`.
    pub async fn control_plane(address: &str) -> Self {
        let provider = Provider {
            address: address.to_owned(),
            key: KEY.to_owned(),
        };

        let account = AccountId::generate();

        Self {
            account,
            ..Self::start(Answer::Call { account, provider }, None).await
        }
    }

    pub async fn worker(control_plane: &Self) -> Self {
        Self::start(Answer::PassOn, Some(control_plane.socket())).await
    }

    pub async fn refusing(reason: &str) -> Self {
        let reason = reason.to_owned();

        Self::start(Answer::Refuse { reason }, None).await
    }

    async fn start(answer: Answer, next: Option<PathBuf>) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(folder.path().join("server")).unwrap();
        let questions = Seen::default();
        let received = Seen::default();
        let server = play_server(
            listener,
            answer,
            next,
            Arc::clone(&questions),
            Arc::clone(&received),
        );
        let mut process = proxy(folder.path());
        let port = port_of(&mut process).await;

        Self {
            folder,
            process,
            port,
            questions,
            account: AccountId::generate(),
            received,
            server: tokio::spawn(server),
        }
    }

    fn socket(&self) -> PathBuf {
        self.folder.path().join("proxy")
    }

    pub async fn command(&self, command: Command) -> Reply {
        let mut stream = BufReader::new(UnixStream::connect(self.socket()).await.unwrap());
        messages::write(&mut stream, &command).await.unwrap();

        messages::read(&mut stream).await.unwrap()
    }

    /// Ends the proxy and starts another one with the same files.
    pub async fn restart(&mut self) {
        self.process.kill().await.unwrap();
        self.process = proxy(self.folder.path());
        self.port = port_of(&mut self.process).await;
    }

    /// Sends a request the way an agent does. The reply is read as raw bytes.
    pub async fn post(&self, path: &str, headers: &str, body: &str) -> BufReader<TcpStream> {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();

        BufReader::new(stream)
    }

    pub async fn message(&self) -> BufReader<TcpStream> {
        let pass = format!("x-api-key: {PASS}\r\n");

        self.post("/v1/messages", &pass, r#"{"model":"small"}"#)
            .await
    }
}

async fn port_of(process: &mut Child) -> u16 {
    let mut port = String::new();
    BufReader::new(process.stdout.as_mut().unwrap())
        .read_line(&mut port)
        .await
        .unwrap();

    port.trim().parse().unwrap()
}

pub fn proxy(folder: &Path) -> Child {
    Process::new(env!("CARGO_BIN_EXE_runtime_proxy"))
        .arg("--server")
        .arg(folder.join("server"))
        .arg("--listen")
        .arg(folder.join("proxy"))
        .arg("--spending")
        .arg(folder.join("spending"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap()
}

async fn play_server(
    listener: UnixListener,
    answer: Answer,
    next: Option<PathBuf>,
    questions: Seen<Question>,
    received: Seen<u8>,
) {
    while let Ok((stream, _)) = listener.accept().await {
        let mut stream = BufReader::new(stream);
        let question = messages::read(&mut stream).await.unwrap();
        questions.lock().unwrap().push(question);
        messages::write(&mut stream, &answer).await.unwrap();
        if let Some(next) = &next {
            let next = UnixStream::connect(next).await.unwrap();
            tokio::spawn(carry(stream, next, Arc::clone(&received)));
        }
    }
}

/// Ends both ways once either side is gone, as a lost machine would.
async fn carry(worker: BufReader<UnixStream>, mut next: UnixStream, received: Seen<u8>) {
    let command = Command::Serve {
        machine: MachineId::new("orion"),
        chat: ChatId::generate(),
    };
    messages::write(&mut next, &command).await.unwrap();
    let (mut from_worker, mut to_worker) = io::split(worker);
    let (mut from_next, mut to_next) = next.into_split();
    let back = async {
        let mut bytes = [0; 4096];
        while let Ok(count @ 1..) = from_next.read(&mut bytes).await {
            received.lock().unwrap().extend(&bytes[..count]);
            if to_worker.write_all(&bytes[..count]).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        () = back => {}
        _ = io::copy(&mut from_worker, &mut to_next) => {}
    }
}

/// A provider that waits to be told what to reply.
pub struct PretendProvider {
    pub address: String,
    calls: mpsc::UnboundedReceiver<Call>,
}

pub struct Call {
    pub head: String,
    pub body: Vec<u8>,
    pub stream: BufReader<TcpStream>,
}

impl PretendProvider {
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let address = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let (sender, calls) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let _ = sender.send(read_call(stream).await);
            }
        });

        Self { address, calls }
    }

    pub async fn call(&mut self) -> Call {
        self.calls.recv().await.unwrap()
    }

    pub fn was_called(&mut self) -> bool {
        self.calls.try_recv().is_ok()
    }
}

async fn read_call(stream: TcpStream) -> Call {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut head).await.unwrap(), 0);
    }

    let head = head.to_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.unwrap();

    Call { head, body, stream }
}

impl Call {
    pub async fn send(&mut self, bytes: &str) {
        self.stream.write_all(bytes.as_bytes()).await.unwrap();
    }

    pub async fn reply(&mut self, status: &str, body: &str) {
        self.send(&format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
    }

    /// Starts a streamed reply.
    pub async fn begin(&mut self) {
        self.send(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .await;
    }

    pub async fn event(&mut self, text: &str) {
        self.send(&format!("{:x}\r\n{text}\r\n", text.len())).await;
    }

    pub async fn end(mut self) {
        self.send("0\r\n\r\n").await;
    }
}

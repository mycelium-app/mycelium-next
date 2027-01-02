use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
};

use runtime_protocol::{
    id::{ChatId, MachineId},
    mcp::Secret,
};
use runtime_proxy::messages::{
    self, Asked, Command, Reply,
    bao::{Answer, Login, Question, Serve},
    git::{Ended, Servers},
};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader, copy_bidirectional},
    net::{UnixListener, UnixStream},
    process::{Child, Command as Process},
    sync::mpsc,
};

pub use crate::{
    internet::{PASS, Seen},
    openbao::{BAO, BAO_TOKEN, COLOUR, Known, OpenBao},
};

/// One machine's `runtime_proxy`, with the test playing its server.
pub struct Machine {
    pub folder: TempDir,
    process: Child,
    port: u16,
    pub questions: Seen<Question>,
    pub ended: mpsc::UnboundedReceiver<Ended>,
}

type Decide = dyn Fn(&Question) -> Answer + Send + Sync;

pub fn with_token() -> Answer {
    Answer::Call {
        token: Secret::new(BAO_TOKEN),
    }
}

pub fn login(token: &str) -> Login {
    Login {
        address: BAO.to_owned(),
        token: Secret::new(token),
    }
}

impl Machine {
    /// Holds the token.
    pub async fn control_plane(bao: &OpenBao) -> Self {
        Self::deciding(bao, |_| with_token()).await
    }

    pub async fn deciding(
        bao: &OpenBao,
        decide: impl Fn(&Question) -> Answer + Send + Sync + 'static,
    ) -> Self {
        Self::start(bao, Arc::new(decide), None).await
    }

    pub async fn worker(bao: &OpenBao, control_plane: &Self) -> Self {
        let next = control_plane.folder.path().join("proxy");

        Self::start(bao, Arc::new(|_| Answer::PassOn), Some(next)).await
    }

    async fn start(bao: &OpenBao, decide: Arc<Decide>, next: Option<PathBuf>) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(folder.path().join("server")).unwrap();
        let questions = Seen::default();
        let (sender, ended) = mpsc::unbounded_channel();
        let seen = Arc::clone(&questions);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let played = play_server(
                    stream,
                    Arc::clone(&decide),
                    next.clone(),
                    Arc::clone(&seen),
                    sender.clone(),
                );
                tokio::spawn(played);
            }
        });
        let (process, port) = proxy(folder.path(), bao).await;
        let machine = Self {
            folder,
            process,
            port,
            questions,
            ended,
        };
        let servers = Servers([BAO.to_owned()].into());
        let reply = machine.command(Command::UseBaoServers(servers)).await;
        let Reply::Certificate { pem } = reply else {
            panic!("{reply:?}");
        };
        std::fs::write(machine.folder.path().join("certificate.pem"), pem).unwrap();

        machine
    }

    pub async fn command(&self, command: Command) -> Reply {
        let socket = self.folder.path().join("proxy");
        let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
        messages::write(&mut stream, &command).await.unwrap();

        messages::read(&mut stream).await.unwrap()
    }

    /// Asks the way `bao` does.
    pub fn client(&self) -> reqwest::Client {
        self.client_named("bao")
    }

    pub fn client_named(&self, name: &str) -> reqwest::Client {
        let pem = std::fs::read(self.folder.path().join("certificate.pem")).unwrap();
        let proxy = format!("http://{name}:{PASS}@127.0.0.1:{}", self.port);

        reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(proxy).unwrap())
            .tls_certs_only([reqwest::Certificate::from_pem(&pem).unwrap()])
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    /// The status and the answer to one request.
    pub async fn ask(&self, method: &str, path: &str, body: &str) -> (u16, Value) {
        let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let request = self
            .client()
            .request(method, format!("{BAO}/v1/{path}"))
            .body(body.to_owned());
        let reply = request.send().await.unwrap();
        let status = reply.status().as_u16();
        let text = reply.text().await.unwrap();

        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    pub fn asked(&self) -> Vec<Question> {
        self.questions.lock().unwrap().clone()
    }

    /// What the program printed. It ends the program.
    pub async fn output(mut self) -> String {
        self.process.kill().await.unwrap();
        let mut output = String::new();
        let mut errors = self.process.stderr.take().unwrap();
        errors.read_to_string(&mut output).await.unwrap();

        output
    }
}

async fn proxy(folder: &Path, bao: &OpenBao) -> (Child, u16) {
    let mut process = Process::new(env!("CARGO_BIN_EXE_runtime_proxy"))
        .arg("--server")
        .arg(folder.join("server"))
        .arg("--listen")
        .arg(folder.join("proxy"))
        .arg("--spending")
        .arg(folder.join("spending"))
        .env_clear()
        .env("HTTPS_PROXY", format!("http://127.0.0.1:{}", bao.port))
        .env("SSL_CERT_FILE", bao.folder.path().join("authority.pem"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut port = String::new();
    BufReader::new(process.stdout.as_mut().unwrap())
        .read_line(&mut port)
        .await
        .unwrap();

    (process, port.trim().parse().unwrap())
}

async fn play_server(
    stream: UnixStream,
    decide: Arc<Decide>,
    next: Option<PathBuf>,
    questions: Seen<Question>,
    ended: mpsc::UnboundedSender<Ended>,
) {
    let mut stream = BufReader::new(stream);
    let Asked::Bao(question) = messages::read(&mut stream).await.unwrap() else {
        panic!("this is not a question about OpenBao");
    };
    questions.lock().unwrap().push(question.clone());
    let answer = decide(&question);
    messages::write(&mut stream, &answer).await.unwrap();
    let Some(next) = next else {
        if let Ok(how) = messages::read(&mut stream).await {
            let _ = ended.send(how);
        }

        return;
    };
    let mut next = UnixStream::connect(next).await.unwrap();
    let serve = Command::ServeBao(Serve {
        machine: MachineId::new("orion"),
        chat: ChatId::generate(),
        number: "7".to_owned(),
    });
    messages::write(&mut next, &serve).await.unwrap();
    let _ = copy_bidirectional(&mut stream, &mut next).await;
}

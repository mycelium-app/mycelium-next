use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::Arc,
};

use runtime_protocol::{
    id::{ChatId, MachineId},
    mcp::Secret,
};
use runtime_proxy::messages::{
    self, Asked, Command, Reply,
    git::{Answer, Ended, Question, Serve, Servers},
};
use tempfile::TempDir;
use tokio::{
    io::{self, AsyncBufReadExt, AsyncReadExt, BufReader, copy_bidirectional},
    net::{UnixListener, UnixStream},
    process::{Child, Command as Process},
    sync::{mpsc, oneshot},
};

pub use crate::internet::{ADDRESS, Internet, PASS, SSH, Seen, TOKEN, basic, git, run, tls};

type Decide = Arc<dyn Fn(&Question) -> Answer + Send + Sync>;

/// A question that waits for the test to answer it.
pub struct Waiting {
    pub question: Question,
    pub answer: oneshot::Sender<Answer>,
    /// Ends when the proxy no longer wants an answer.
    pub given_up: oneshot::Receiver<()>,
}

/// One machine's `runtime_proxy`, with the test playing its server.
pub struct Machine {
    pub folder: TempDir,
    pub process: Child,
    pub port: u16,
    pub questions: Seen<Question>,
    pub ended: mpsc::UnboundedReceiver<Ended>,
    /// Every byte that came back from the control plane node.
    pub received: Seen<u8>,
}

enum Server {
    Decides(Decide, Option<PathBuf>),
    Waits(mpsc::UnboundedSender<Waiting>),
}

impl Machine {
    /// Holds the login.
    pub async fn control_plane(internet: &Internet) -> Self {
        Self::deciding(internet, |_| with_login()).await
    }

    pub async fn deciding(
        internet: &Internet,
        decide: impl Fn(&Question) -> Answer + Send + Sync + 'static,
    ) -> Self {
        Self::start(internet, Server::Decides(Arc::new(decide), None)).await
    }

    pub async fn worker(internet: &Internet, control_plane: &Self) -> Self {
        let next = Some(control_plane.folder.path().join("proxy"));

        Self::start(
            internet,
            Server::Decides(Arc::new(|_| Answer::PassOn), next),
        )
        .await
    }

    pub async fn waiting(internet: &Internet) -> (Self, mpsc::UnboundedReceiver<Waiting>) {
        let (sender, waiting) = mpsc::unbounded_channel();

        (Self::start(internet, Server::Waits(sender)).await, waiting)
    }

    async fn start(internet: &Internet, server: Server) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(folder.path().join("server")).unwrap();
        let questions = Seen::default();
        let received = Seen::default();
        let (sender, ended) = mpsc::unbounded_channel();
        tokio::spawn(play_server(
            listener,
            Arc::new(server),
            Arc::clone(&questions),
            sender,
            Arc::clone(&received),
        ));
        let (process, port) = proxy(folder.path(), internet).await;
        let machine = Self {
            folder,
            process,
            port,
            questions,
            ended,
            received,
        };
        machine.use_servers(&[ADDRESS]).await;

        machine
    }

    pub async fn command(&self, command: Command) -> Reply {
        let socket = self.folder.path().join("proxy");
        let mut stream = BufReader::new(UnixStream::connect(socket).await.unwrap());
        messages::write(&mut stream, &command).await.unwrap();

        messages::read(&mut stream).await.unwrap()
    }

    /// Keeps the certificate in a file, as the server does for agents.
    pub async fn use_servers(&self, addresses: &[&str]) -> String {
        let addresses = addresses.iter().map(|address| (*address).to_owned());
        let servers = Servers(addresses.collect::<BTreeSet<_>>());
        let reply = self.command(Command::UseGitServers(servers)).await;
        let Reply::Certificate { pem } = reply else {
            panic!("{reply:?}");
        };
        std::fs::write(self.certificate(), &pem).unwrap();

        pem
    }

    pub fn certificate(&self) -> PathBuf {
        self.folder.path().join("certificate.pem")
    }

    pub async fn restart(&mut self, internet: &Internet) {
        self.process.kill().await.unwrap();
        (self.process, self.port) = proxy(self.folder.path(), internet).await;
    }

    /// Git as an agent of this machine has it.
    pub fn git(&self, folder: &Path) -> Process {
        let mut git = git(folder);
        let settings = [
            (
                format!("http.{ADDRESS}/.proxy"),
                format!("http://chat:{PASS}@127.0.0.1:{}", self.port),
            ),
            (
                format!("http.{ADDRESS}/.proxyAuthMethod"),
                "basic".to_owned(),
            ),
            (
                format!("http.{ADDRESS}/.sslCAInfo"),
                self.certificate().to_str().unwrap().to_owned(),
            ),
            (format!("url.{ADDRESS}/.insteadOf"), SSH.to_owned()),
        ];
        git.env("GIT_CONFIG_COUNT", settings.len().to_string());
        for (index, (name, value)) in settings.into_iter().enumerate() {
            git.env(format!("GIT_CONFIG_KEY_{index}"), name);
            git.env(format!("GIT_CONFIG_VALUE_{index}"), value);
        }

        git
    }

    pub async fn run(&self, folder: &Path, arguments: &[&str]) -> Output {
        let output = self.git(folder).args(arguments).output().await.unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");

        output
    }

    /// What Git prints when it fails.
    pub async fn fail(&self, folder: &Path, arguments: &[&str]) -> String {
        let output = self.git(folder).args(arguments).output().await.unwrap();
        assert!(!output.status.success(), "{arguments:?}: {output:?}");

        String::from_utf8(output.stderr).unwrap()
    }

    /// Asks the way Git does, for what Git would not show.
    pub fn client(&self) -> reqwest::Client {
        let pem = std::fs::read(self.certificate()).unwrap();
        let proxy = format!("http://chat:{PASS}@127.0.0.1:{}", self.port);

        reqwest::Client::builder()
            .proxy(reqwest::Proxy::https(proxy).unwrap())
            .tls_certs_only([reqwest::Certificate::from_pem(&pem).unwrap()])
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap()
    }

    pub fn asked(&self) -> Vec<Question> {
        self.questions.lock().unwrap().clone()
    }

    /// What the program printed. It ends the program.
    pub async fn output(mut self) -> Vec<u8> {
        self.process.kill().await.unwrap();
        let mut output = Vec::new();
        let mut errors = self.process.stderr.take().unwrap();
        errors.read_to_end(&mut output).await.unwrap();

        output
    }
}

pub fn with_login() -> Answer {
    Answer::Call {
        login: Some(Secret::new(TOKEN)),
        without_login: None,
    }
}

async fn proxy(folder: &Path, internet: &Internet) -> (Child, u16) {
    let mut process = Process::new(env!("CARGO_BIN_EXE_runtime_proxy"))
        .arg("--server")
        .arg(folder.join("server"))
        .arg("--listen")
        .arg(folder.join("proxy"))
        .arg("--spending")
        .arg(folder.join("spending"))
        .env_clear()
        .env("HTTPS_PROXY", format!("http://127.0.0.1:{}", internet.port))
        .env(
            "SSL_CERT_FILE",
            internet.folder.path().join("authority.pem"),
        )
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
    listener: UnixListener,
    server: Arc<Server>,
    questions: Seen<Question>,
    ended: mpsc::UnboundedSender<Ended>,
    received: Seen<u8>,
) {
    while let Ok((stream, _)) = listener.accept().await {
        let server = Arc::clone(&server);
        let questions = Arc::clone(&questions);
        let ended = ended.clone();
        let received = Arc::clone(&received);
        tokio::spawn(async move {
            let mut stream = BufReader::new(stream);
            let Asked::Git(question) = messages::read(&mut stream).await.unwrap() else {
                panic!("this is a question about a model");
            };
            questions.lock().unwrap().push(question.clone());
            let (answer, next) = match &*server {
                Server::Decides(decide, next) => (decide(&question), next.clone()),
                Server::Waits(waiting) => {
                    let (answer, decided) = oneshot::channel();
                    let (still_there, given_up) = oneshot::channel();
                    let _ = waiting.send(Waiting {
                        question: question.clone(),
                        answer,
                        given_up,
                    });
                    tokio::select! {
                        answer = decided => (answer.unwrap(), None),
                        _ = stream.read_u8() => {
                            drop(still_there);
                            return;
                        }
                    }
                }
            };
            messages::write(&mut stream, &answer).await.unwrap();
            if let (Answer::PassOn, Some(next)) = (&answer, next) {
                carry(stream, next, question, received).await;
            } else if let Ok(how) = messages::read(&mut stream).await {
                let _ = ended.send(how);
            }
        });
    }
}

async fn carry(
    worker: BufReader<UnixStream>,
    next: PathBuf,
    question: Question,
    received: Seen<u8>,
) {
    let mut next = UnixStream::connect(next).await.unwrap();
    let command = Command::ServeGit(Serve {
        machine: MachineId::new("orion"),
        chat: ChatId::generate(),
        session: question.session,
        allowed: question.allowed,
    });
    messages::write(&mut next, &command).await.unwrap();
    let mut worker = worker;
    let mut next = Recorded(next, received);
    let _ = copy_bidirectional(&mut worker, &mut next).await;
}

/// Keeps what is read.
struct Recorded(UnixStream, Seen<u8>);

impl io::AsyncRead for Recorded {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let read = std::pin::Pin::new(&mut self.0).poll_read(context, buffer);
        self.1.lock().unwrap().extend(&buffer.filled()[before..]);

        read
    }
}

impl io::AsyncWrite for Recorded {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(context, bytes)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(context)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(context)
    }
}

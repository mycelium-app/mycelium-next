//! A pretend GitLab and GitHub with real repositories. Tests of other crates include
//! this file too, so it uses nothing of this one.

use std::{
    convert::Infallible,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    Request, Response, StatusCode, body::Incoming, header::HeaderName, server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{self, AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::Command as Process,
};
use tokio_rustls::TlsAcceptor;

pub const TOKEN: &str = "glpat-0123456789-made-up";
pub const PASS: &str = "chat.pass-0123456789";
pub const ADDRESS: &str = "https://git.example.com";
pub const SSH: &str = "ssh://git@git.example.com:2222/";

pub type Seen<T> = Arc<Mutex<Vec<T>>>;

pub fn tls(certificate: CertificateDer<'static>, key: &KeyPair) -> TlsAcceptor {
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key.serialize_der()));
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();

    TlsAcceptor::from(Arc::new(config))
}

/// What a request to the pretend servers looked like.
#[derive(Clone, Debug)]
pub struct Call {
    pub host: String,
    pub address: String,
    pub login: Option<String>,
}

/// What a token other than [`TOKEN`] reaches.
struct Grant {
    token: String,
    repository: String,
    may_push: bool,
}

pub struct Canned {
    pub address: String,
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

/// The internet of these tests: every host is a Git server on this machine. It is
/// reached like a company's proxy, so real names can be used.
pub struct Internet {
    pub folder: TempDir,
    pub port: u16,
    pub calls: Seen<Call>,
    canned: Arc<Mutex<Vec<Canned>>>,
    grants: Arc<Mutex<Vec<Grant>>>,
    /// The first byte of every connection. 22 starts TLS.
    pub first_bytes: Seen<u8>,
}

impl Internet {
    pub async fn start() -> Self {
        let folder = tempfile::tempdir().unwrap();
        for repository in ["studio/harbour", "studio/open", "sam/harvest"] {
            let path = folder.path().join(format!("{repository}.git"));
            let path = path.to_str().unwrap();
            run(folder.path(), &["init", "-q", "--bare", "-b", "main", path]).await;
            for setting in [
                ["http.receivepack", "true"],
                ["receive.advertisePushOptions", "true"],
                ["receive.denyNonFastForwards", "true"],
            ] {
                run(
                    folder.path(),
                    &["-C", path, "config", setting[0], setting[1]],
                )
                .await;
            }
        }

        let mut parameters = CertificateParams::default();
        parameters.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let authority =
            CertifiedIssuer::self_signed(parameters, KeyPair::generate().unwrap()).unwrap();
        std::fs::write(folder.path().join("authority.pem"), authority.pem()).unwrap();
        let hosts = ["git.example.com", "api.github.com", "github.com"].map(str::to_owned);
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(hosts)
            .unwrap()
            .signed_by(&key, &authority)
            .unwrap();
        let tls = tls(certificate.der().clone(), &key);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let internet = Self {
            folder,
            port,
            calls: Seen::default(),
            canned: Arc::default(),
            grants: Arc::default(),
            first_bytes: Seen::default(),
        };
        let root = internet.folder.path().to_owned();
        let calls = Arc::clone(&internet.calls);
        let canned = Arc::clone(&internet.canned);
        let grants = Arc::clone(&internet.grants);
        let first_bytes = Arc::clone(&internet.first_bytes);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (root, tls) = (root.clone(), tls.clone());
                let (calls, canned) = (Arc::clone(&calls), Arc::clone(&canned));
                let grants = Arc::clone(&grants);
                let first_bytes = Arc::clone(&first_bytes);
                tokio::spawn(async move {
                    let stream = tunnelled(stream, &first_bytes).await?;
                    let stream = tls.accept(stream).await?;
                    let service = service_fn(|request| {
                        answer(
                            root.clone(),
                            Arc::clone(&calls),
                            Arc::clone(&canned),
                            Arc::clone(&grants),
                            request,
                        )
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;

                    io::Result::Ok(())
                });
            }
        });

        internet
    }

    pub fn repository(&self, name: &str) -> PathBuf {
        self.folder.path().join(format!("{name}.git"))
    }

    pub async fn refs(&self, name: &str) -> Vec<String> {
        let path = self.repository(name);
        let path = path.to_str().unwrap();
        let format = "--format=%(refname)";
        let output = run(self.folder.path(), &["-C", path, "for-each-ref", format]).await;

        String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Lets this token read the repository, and push to it if it may. Replaces what it could
    /// do there before.
    pub fn grant(&self, token: &str, repository: &str, may_push: bool) {
        let mut grants = self.grants.lock().unwrap();
        grants.retain(|grant| grant.token != token || grant.repository != repository);
        grants.push(Grant {
            token: token.to_owned(),
            repository: repository.to_owned(),
            may_push,
        });
    }

    /// Answers every request for `address`, with its host and query, like this.
    pub fn say(&self, address: &str, status: u16, headers: &[(&'static str, &str)], body: &str) {
        let headers = headers
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        self.canned.lock().unwrap().push(Canned {
            address: address.to_owned(),
            status,
            headers: headers.collect(),
            body: body.to_owned(),
        });
    }
}

pub async fn tunnelled(stream: TcpStream, first_bytes: &Seen<u8>) -> io::Result<TcpStream> {
    let mut stream = BufReader::new(stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }

    assert!(head.starts_with("CONNECT "), "{head}");
    stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await?;
    let stream = stream.into_inner();
    let mut first = [0];
    stream.peek(&mut first).await?;
    first_bytes.lock().unwrap().push(first[0]);

    Ok(stream)
}

type ServerBody = BoxBody<Bytes, Infallible>;

async fn answer(
    root: PathBuf,
    calls: Seen<Call>,
    canned: Arc<Mutex<Vec<Canned>>>,
    grants: Arc<Mutex<Vec<Grant>>>,
    request: Request<Incoming>,
) -> Result<Response<ServerBody>, Infallible> {
    let text = |name: &str| {
        let value = request.headers().get(name)?;

        Some(value.to_str().unwrap().to_owned())
    };
    let call = Call {
        host: text("host").unwrap(),
        address: request.uri().to_string(),
        login: text("authorization"),
    };
    calls.lock().unwrap().push(call.clone());
    let address = format!("{}{}", call.host, call.address);
    if let Some(canned) = canned
        .lock()
        .unwrap()
        .iter()
        .find(|canned| canned.address == address)
    {
        let mut response = Response::builder().status(canned.status);
        for (name, value) in &canned.headers {
            response = response.header(*name, value);
        }

        return Ok(response
            .body(Full::from(canned.body.clone()).boxed())
            .unwrap());
    }

    let granted = grants.lock().unwrap().iter().find_map(|grant| {
        let is_it = call.login.as_ref() == Some(&basic_of(&grant.token))
            && call
                .address
                .starts_with(&format!("/{}.git/", grant.repository));

        is_it.then_some(grant.may_push)
    });
    if granted == Some(false) && call.address.contains("git-receive-pack") {
        return Ok(Response::builder()
            .status(403)
            .body(Full::from("this token only reads").boxed())
            .unwrap());
    }

    let may_read = call.login == Some(basic())
        || granted.is_some()
        || call.address.starts_with("/studio/open");
    let path = request.uri().path().to_owned();
    let is_there = [
        "/studio/harbour.git/",
        "/studio/open.git/",
        "/sam/harvest.git/",
    ]
    .iter()
    .any(|repository| path.starts_with(repository));
    if !may_read || !is_there {
        let status = if may_read { 404 } else { 401 };

        return Ok(Response::builder()
            .status(status)
            .header("www-authenticate", "Basic realm=\"GitLab\"")
            .body(Full::from(format!("no {path}")).boxed())
            .unwrap());
    }

    if path.ends_with("/info/lfs/objects/batch") || path.contains(FILES) {
        return Ok(answer_about_files(&root.join("files"), request).await);
    }

    let mut backend = Process::new("git")
        .arg("http-backend")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("PATH_INFO", path)
        .env("QUERY_STRING", request.uri().query().unwrap_or_default())
        .env("REQUEST_METHOD", request.method().as_str())
        .env("CONTENT_TYPE", text("content-type").unwrap_or_default())
        .env(
            "HTTP_CONTENT_ENCODING",
            text("content-encoding").unwrap_or_default(),
        )
        .env("GIT_PROTOCOL", text("git-protocol").unwrap_or_default())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = backend.stdin.take().unwrap();
    let mut body = request.into_body();
    let sent = async move {
        while let Some(Ok(frame)) = body.frame().await {
            if input.write_all(frame.data_ref().unwrap()).await.is_err() {
                break;
            }
        }
    };
    let (output, ()) = tokio::join!(backend.wait_with_output(), sent);
    let output = output.unwrap().stdout;
    let end = output
        .windows(4)
        .position(|end| end == b"\r\n\r\n")
        .unwrap();
    let mut response = Response::builder();
    for line in str::from_utf8(&output[..end]).unwrap().lines() {
        let (name, value) = line.split_once(": ").unwrap();
        if name == "Status" {
            let status = StatusCode::from_bytes(&value.as_bytes()[..3]).unwrap();
            response = response.status(status);
        } else {
            let name: HeaderName = name.parse().unwrap();
            response = response.header(name, value);
        }
    }

    let body = Bytes::copy_from_slice(&output[end + 4..]);

    Ok(response.body(Full::from(body).boxed()).unwrap())
}

const FILES: &str = "/gitlab-lfs/objects/";

/// Git LFS as GitLab has it, which repeats the login. Each file has its ID as its name.
async fn answer_about_files(folder: &Path, request: Request<Incoming>) -> Response<ServerBody> {
    let (head, body) = request.into_parts();
    let sent = body.collect().await.unwrap().to_bytes();
    let reply = |status: u16, body: Bytes| {
        let reply = Response::builder().status(status);
        let reply = reply.header("content-type", "application/vnd.git-lfs+json");
        reply.body(Full::from(body).boxed()).unwrap()
    };
    let path = head.uri.path();
    if let Some((_, file)) = path.split_once(FILES) {
        let file = folder.join(file.split('/').next().unwrap());
        if head.method == "GET" {
            return reply(200, std::fs::read(file).unwrap().into());
        }

        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(file, sent).unwrap();

        return reply(200, Bytes::new());
    }

    let (repository, _) = path.split_once("/info/lfs/").unwrap();
    let asked: Value = serde_json::from_slice(&sent).unwrap();
    let operation = asked["operation"].as_str().unwrap();
    let files = asked["objects"].as_array().unwrap().iter().map(|file| {
        let (id, size) = (file["oid"].as_str().unwrap(), &file["size"]);
        let address = format!("{ADDRESS}{repository}{FILES}{id}");
        let action = json!({ "href": address, "header": { "Authorization": basic() } });
        let is_there = folder.join(id).exists();
        let actions = match operation {
            "download" if is_there => json!({ "download": action }),
            "upload" if !is_there => {
                let address = format!("{address}/{size}");
                json!({ "upload": { "href": address, "header": action["header"] } })
            }
            _ => json!({}),
        };

        json!({ "oid": id, "size": size, "authenticated": true, "actions": actions })
    });
    let files: Vec<Value> = files.collect();

    reply(
        200,
        json!({ "transfer": "basic", "objects": files })
            .to_string()
            .into(),
    )
}

pub fn basic() -> String {
    basic_of(TOKEN)
}

pub fn basic_of(token: &str) -> String {
    use base64::{Engine, prelude::BASE64_STANDARD};

    format!("Basic {}", BASE64_STANDARD.encode(format!("git:{token}")))
}

/// Git without any setting of the person who runs these tests.
pub fn git(folder: &Path) -> Process {
    let mut git = Process::new("git");
    git.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", folder)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_NAME", "Sam")
        .env("GIT_AUTHOR_EMAIL", "sam@example.com")
        .env("GIT_COMMITTER_NAME", "Sam")
        .env("GIT_COMMITTER_EMAIL", "sam@example.com")
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    git
}

pub async fn run(folder: &Path, arguments: &[&str]) -> Output {
    let output = git(folder).args(arguments).output().await.unwrap();
    assert!(output.status.success(), "{arguments:?}: {output:?}");

    output
}

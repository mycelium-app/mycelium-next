//! One request of an agent's Git, and its reply.

use std::{
    collections::HashSet,
    io::Read as _,
    pin::Pin,
    sync::{Mutex, PoisonError},
    task::{Context, Poll, ready},
};

use base64::{Engine, prelude::BASE64_STANDARD};
use bytes::Bytes;
use flate2::bufread::GzDecoder;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::{Body as HttpBody, Frame, Incoming, SizeHint},
    client::conn::http1,
    header::{AUTHORIZATION, CONTENT_ENCODING, CONTENT_TYPE, HOST, HeaderValue, LOCATION},
};
use hyper_util::rt::TokioIo;
use reqwest::Url;
use runtime_protocol::mcp::Secret;
use runtime_proxy::messages::{
    self, Caller,
    git::{Answer, Ended, Push, Question, Request as Asked, Serve},
};
use tokio::{io::BufReader, net::UnixStream, time::timeout};

use super::{
    authority::{self, Authority},
    files::{self, Transfer, Whose},
    packets::{self, Abilities, Report, Start, Unreadable},
    target::{self, Kind},
    tunnel::Agent,
};
use crate::request::{Body, BoxError, Proxy, REQUEST_TIME};

const LARGEST_LIST: usize = 16 * 1024 * 1024;
const LARGEST_SEARCH: usize = 1024 * 1024;
const LARGEST_REASON: usize = 64 * 1024;

const PASSED_ON: [&str; 5] = [
    "accept",
    "accept-language",
    "content-encoding",
    "git-protocol",
    "user-agent",
];

const PASSED_BACK: [&str; 5] = [
    "cache-control",
    "content-encoding",
    "content-type",
    "location",
    "retry-after",
];

/// The same for a private repository and for one that does not exist.
const NOTHING_HERE: &str = "There is no repository at this address that this chat can read";
const UNREADABLE: &str = "Runtime cannot read what Git sent";
const LOST: &str = "The connection to the machine that holds the login was lost";

pub enum Source {
    Agent(Agent),
    /// Another machine's agent, as this machine's server vouches.
    Machine(Serve),
}

pub struct Refusal(pub StatusCode, pub String);

impl Refusal {
    pub fn new(status: StatusCode, reason: impl Into<String>) -> Self {
        Self(status, reason.into())
    }
}

impl From<Unreadable> for Refusal {
    fn from(_: Unreadable) -> Self {
        Self::new(StatusCode::BAD_REQUEST, UNREADABLE)
    }
}

/// What is known of a request before anybody is asked about it.
struct Known {
    asked: Asked,
    body: Resumed,
    push: Option<(Push, Abilities)>,
}

pub async fn answer(proxy: &Proxy, source: &Source, request: Request<Incoming>) -> Response<Body> {
    let is_for_files = target::target(request.method(), request.uri()).is_some_and(|target| {
        matches!(
            target.kind,
            Kind::FindFiles | Kind::Download(_) | Kind::Upload(_)
        )
    });
    let result = forward(proxy, source, request).await;

    result.unwrap_or_else(|Refusal(status, reason)| {
        let (kind, text) = if is_for_files {
            let text = serde_json::json!({ "message": reason }).to_string();

            ("application/vnd.git-lfs+json", text)
        } else {
            ("text/plain; charset=utf-8", format!("{reason}\n"))
        };

        reply(status, kind, text.into())
    })
}

pub fn reply(status: StatusCode, kind: &'static str, body: Bytes) -> Response<Body> {
    let body = Full::new(body)
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    let kind = HeaderValue::from_static(kind);
    response.headers_mut().insert(CONTENT_TYPE, kind);

    response
}

async fn forward(
    proxy: &Proxy,
    source: &Source,
    request: Request<Incoming>,
) -> Result<Response<Body>, Refusal> {
    let (head, body) = request.into_parts();
    let Some(target) = target::target(&head.method, &head.uri) else {
        return Err(Refusal::new(
            StatusCode::NOT_FOUND,
            "Runtime does not pass this request on to Git servers",
        ));
    };
    let server = match source {
        Source::Agent(agent) => agent.server.clone(),
        Source::Machine(_) => server_of(&head.headers, &proxy.authority)?,
    };
    let repository = format!(
        "{}{}",
        server.origin().ascii_serialization(),
        target.repository
    );
    let known = read(target.kind, &head.headers, body);
    let known = timeout(REQUEST_TIME, known).await.map_err(|_| Unreadable)?;
    let Known { asked, body, push } = known?;
    let mut headers = only(&head.headers, &PASSED_ON);
    if target.kind == Kind::FindFiles {
        headers.remove(CONTENT_ENCODING);
    }

    if let Some(kind) = kind_of_body(target.kind) {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    }

    let transfer = match (source, &asked) {
        (Source::Agent(agent), Asked::DownloadFiles(_) | Asked::UploadFiles { .. }) => {
            Some(proxy.transfers.begin(Whose {
                pass: agent.pass.clone(),
                repository: repository.clone(),
                is_upload: matches!(asked, Asked::UploadFiles { .. }),
                reference: match &asked {
                    Asked::UploadFiles { reference, .. } => reference.clone(),
                    _ => None,
                },
            }))
        }
        _ => None,
    };
    let is_fetch = matches!(asked, Asked::ListForFetch | Asked::Fetch { .. });
    let (caller, session, allowed) = match source {
        Source::Agent(agent) => {
            let caller = Caller::Pass(agent.pass.clone());
            match &transfer {
                Some((session, allowed, _)) => (caller, session.clone(), *allowed),
                None => {
                    let allowed = is_fetch && agent.allowed.contains(&repository);

                    (caller, agent.session.clone(), allowed)
                }
            }
        }
        Source::Machine(serve) => {
            let caller = Caller::Chat {
                machine: serve.machine.clone(),
                chat: serve.chat,
            };

            (caller, serve.session.clone(), serve.allowed)
        }
    };
    let question = Question {
        caller,
        session,
        repository: repository.clone(),
        request: asked,
        allowed,
    };
    let answered = proxy.ask(&question);
    let answered = match source {
        Source::Agent(agent) => tokio::select! {
            answered = answered => answered,
            () = agent.connection.leaves() => {
                return Err(Refusal::new(StatusCode::REQUEST_TIMEOUT, "Git has stopped"));
            }
        },
        Source::Machine(_) => answered.await,
    };
    let (answer, stream) = answered.map_err(|_| {
        Refusal::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "Runtime's server is not answering",
        )
    })?;
    if let Answer::Refuse { reason } = answer {
        return refuse(reason, body, push).await;
    }

    if let Source::Agent(agent) = source {
        match &transfer {
            Some((_, _, transfer)) => transfer.allow(),
            None if is_fetch => agent.allowed.insert(repository),
            None => {}
        }
    }

    let transfer = transfer.map(|(_, _, transfer)| transfer);
    let address = head
        .uri
        .path_and_query()
        .map_or(target.path, |address| address.as_str());
    match (answer, source) {
        (
            Answer::Call {
                login,
                without_login,
            },
            _,
        ) => {
            let call = Call {
                login,
                without_login,
                kind: target.kind,
                server,
                ending: Ending(stream),
                report: push.map(|(_, abilities)| Report::new(&abilities)),
                transfer,
            };

            call.make(proxy, &head.method, address, headers, body).await
        }
        (_, Source::Agent(_)) => {
            let host = server.authority().parse();
            headers.insert(HOST, host.map_err(|_| Unreadable)?);
            let passed_on = pass_on(stream, &head.method, address, headers, body).await;
            let reply = passed_on.map_err(|_| Refusal::new(StatusCode::BAD_GATEWAY, LOST))?;

            Ok(passed_back(reply, None, None, transfer))
        }
        (_, Source::Machine(_)) => Err(Refusal::new(
            StatusCode::BAD_GATEWAY,
            "This machine does not hold the login of the Git server",
        )),
    }
}

/// The server that another machine's agent asks, if it is one of the network's.
pub fn server_of(headers: &HeaderMap, authority: &Authority) -> Result<Url, Refusal> {
    let host = headers.get(HOST).and_then(|host| host.to_str().ok());
    let server = host.map(|host| authority::https(&format!("https://{host}/")));

    match server {
        Some(Ok(server)) if authority.knows(&server) => Ok(server),
        Some(Ok(_)) => Err(Refusal::new(
            StatusCode::FORBIDDEN,
            "This is not a server of the network's tools",
        )),
        _ => Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "Runtime cannot read the address of the server",
        )),
    }
}

/// A Git server could read a body of another kind in another way.
fn kind_of_body(kind: Kind) -> Option<&'static str> {
    match kind {
        Kind::ListForFetch | Kind::ListForPush | Kind::Download(_) => None,
        Kind::Fetch => Some("application/x-git-upload-pack-request"),
        Kind::Push => Some("application/x-git-receive-pack-request"),
        Kind::FindFiles => Some("application/vnd.git-lfs+json"),
        Kind::Upload(_) => Some("application/octet-stream"),
    }
}

/// Git shows a reason only after it has sent everything.
async fn refuse(
    reason: String,
    mut body: Resumed,
    push: Option<(Push, Abilities)>,
) -> Result<Response<Body>, Refusal> {
    let report = push.and_then(|(push, abilities)| packets::refusal(&push, &abilities, &reason));
    while let Some(Ok(_)) = body.frame().await {}

    match report {
        Some(report) => Ok(self::reply(
            StatusCode::OK,
            "application/x-git-receive-pack-result",
            report.into(),
        )),
        None => Err(Refusal::new(StatusCode::FORBIDDEN, reason)),
    }
}

async fn read(kind: Kind, headers: &HeaderMap, mut body: Incoming) -> Result<Known, Refusal> {
    let mut push = None;
    let (asked, body) = match kind {
        Kind::ListForFetch => (Asked::ListForFetch, Resumed::default()),
        Kind::ListForPush => (Asked::ListForPush, Resumed::default()),
        Kind::Download(files) => (Asked::DownloadFiles(files), Resumed::default()),
        Kind::Upload(files) => (
            Asked::UploadFiles {
                files,
                reference: None,
            },
            Resumed {
                first: None,
                rest: Some(body),
            },
        ),
        Kind::Fetch => {
            let sent = whole(body, LARGEST_LIST).await?;
            let asked = match packets::is_clone(&unpacked(headers, &sent)?)? {
                Some(is_clone) => Asked::Fetch { is_clone },
                None => Asked::ListForFetch,
            };

            (asked, Resumed::from(sent))
        }
        Kind::FindFiles => {
            let sent = whole(body, LARGEST_SEARCH).await?;
            let (asked, written) = files::searched(&unpacked(headers, &sent)?)?;

            (asked, Resumed::from(Bytes::from(written)))
        }
        Kind::Push => {
            if headers.contains_key(CONTENT_ENCODING) {
                return Err(Unreadable.into());
            }

            let mut start = Start::default();
            loop {
                let frame = body.frame().await.transpose().map_err(|_| Unreadable)?;
                let part = frame.and_then(|frame| frame.into_data().ok());
                if start.read(&part.ok_or(Unreadable)?)? {
                    break;
                }

                if start.sent.len() > LARGEST_LIST {
                    return Err(Unreadable.into());
                }
            }

            let asked = if start.push.changes.is_empty() {
                Asked::ListForPush
            } else {
                push = Some((start.push.clone(), start.abilities));

                Asked::Push(start.push)
            };
            let body = Resumed {
                first: Some(start.sent.into()),
                rest: Some(body),
            };

            (asked, body)
        }
    };

    Ok(Known { asked, body, push })
}

pub async fn whole(body: Incoming, most: usize) -> Result<Bytes, Unreadable> {
    let body = Limited::new(body, most).collect().await;

    body.map(|body| body.to_bytes()).map_err(|_| Unreadable)
}

/// Git packs a request that is longer than 1 KB, in one piece. Not every Git server reads
/// what comes after that piece, so nothing may.
fn unpacked(headers: &HeaderMap, sent: &Bytes) -> Result<Bytes, Unreadable> {
    let mut encodings = headers.get_all(CONTENT_ENCODING).iter();
    let encoding = encodings.next().map(HeaderValue::as_bytes);
    if encodings.next().is_some() {
        return Err(Unreadable);
    }

    match encoding {
        None => Ok(sent.clone()),
        Some(b"gzip") => {
            let mut unpacked = Vec::new();
            let mut packed = GzDecoder::new(&sent[..]).take(LARGEST_LIST as u64 + 1);
            packed.read_to_end(&mut unpacked).map_err(|_| Unreadable)?;
            let is_whole = packed.into_inner().into_inner().is_empty();
            if unpacked.len() > LARGEST_LIST || !is_whole {
                return Err(Unreadable);
            }

            Ok(unpacked.into())
        }
        Some(_) => Err(Unreadable),
    }
}

pub fn only(headers: &HeaderMap, names: &[&str]) -> HeaderMap {
    let mut kept = HeaderMap::new();
    for (name, value) in headers {
        if names.contains(&name.as_str()) {
            kept.append(name, value.clone());
        }
    }

    kept
}

pub async fn pass_on(
    server: BufReader<UnixStream>,
    method: &Method,
    address: &str,
    headers: HeaderMap,
    body: Resumed,
) -> Result<Response<Incoming>, BoxError> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(server)).await?;
    tokio::spawn(connection);
    let mut request = Request::builder().method(method).uri(address).body(body)?;
    *request.headers_mut() = headers;
    let reply = sender.send_request(request).await?;

    Ok(reply)
}

/// The connection to this machine's server, which waits to hear how a request ended.
pub struct Ending(pub BufReader<UnixStream>);

impl Ending {
    pub fn tell(mut self, ended: Ended) {
        tokio::spawn(async move { messages::write(&mut self.0, &ended).await });
    }
}

struct Call {
    login: Option<Secret>,
    /// What Git prints if the server wants a login and there is none.
    without_login: Option<String>,
    kind: Kind,
    server: Url,
    ending: Ending,
    report: Option<Report>,
    transfer: Option<Transfer>,
}

impl Call {
    async fn make(
        self,
        proxy: &Proxy,
        method: &Method,
        address: &str,
        mut headers: HeaderMap,
        body: Resumed,
    ) -> Result<Response<Body>, Refusal> {
        let address = self.server.join(address).map_err(|_| Unreadable)?;
        if let Some(login) = &self.login {
            let mut login = HeaderValue::from_str(&basic(login)).map_err(|_| {
                Refusal::new(
                    StatusCode::BAD_GATEWAY,
                    "The login of this Git server has characters that cannot be sent",
                )
            })?;
            login.set_sensitive(true);
            headers.insert(AUTHORIZATION, login);
        }

        let mut request = proxy.git.request(method.clone(), address).headers(headers);
        if *method != Method::GET {
            request = request.body(reqwest::Body::wrap(body));
        }

        let Ok(reply) = request.send().await else {
            self.ending.tell(Ended::Unreachable);

            return Err(unreachable());
        };
        let status = reply.status();
        if status.is_success() {
            if self.kind == Kind::FindFiles {
                return self.find_files(reply).await;
            }

            let reply: Response<reqwest::Body> = reply.into();

            return Ok(passed_back(
                reply,
                Some(self.ending),
                self.report,
                self.transfer,
            ));
        }

        if status.is_redirection() {
            return self.redirect(&reply);
        }

        let is_hidden = matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
        );
        let refused = Ended::Refused {
            status: status.as_u16(),
        };
        if self.login.is_none() && is_hidden {
            self.ending.tell(refused);

            return Err(match self.without_login {
                Some(reason) => Refusal::new(StatusCode::FORBIDDEN, reason),
                None => Refusal::new(StatusCode::NOT_FOUND, NOTHING_HERE),
            });
        }

        // Git answers a 401 by asking for a login, or by forgetting the one it has.
        if status == StatusCode::UNAUTHORIZED {
            self.ending.tell(Ended::LoginRefused);

            return Err(Refusal::new(
                StatusCode::FORBIDDEN,
                "The Git server refuses the login that Runtime has for it. A person has to enter a new token under Tools in Runtime",
            ));
        }

        self.ending.tell(refused);
        let is_text = reply
            .headers()
            .get(CONTENT_TYPE)
            .is_some_and(|kind| kind.as_bytes().starts_with(b"text/plain"));
        let reason = match small(reply, LARGEST_REASON).await {
            Some(reason) if is_text && !has_login(&reason, self.login.as_ref()) => {
                String::from_utf8_lossy(&reason).trim().to_owned()
            }
            _ => String::new(),
        };
        let reason = if reason.is_empty() {
            format!("The Git server answered with status {}", status.as_u16())
        } else {
            reason
        };

        Err(Refusal::new(status, reason))
    }

    /// Git asks again at the new address, which can be another repository.
    fn redirect(self, reply: &reqwest::Response) -> Result<Response<Body>, Refusal> {
        let status = reply.status();
        self.ending.tell(Ended::Refused {
            status: status.as_u16(),
        });
        let to = reply
            .headers()
            .get(LOCATION)
            .and_then(|to| self.server.join(to.to_str().ok()?).ok())
            .filter(|to| {
                to.origin() == self.server.origin()
                    && to.username().is_empty()
                    && to.password().is_none()
                    && !has_login(to.as_str().as_bytes(), self.login.as_ref())
            })
            .and_then(|to| HeaderValue::from_str(to.as_str()).ok());
        let Some(to) = to else {
            return Err(Refusal::new(
                StatusCode::BAD_GATEWAY,
                "The Git server sends Git to another server. Runtime does not follow it there",
            ));
        };
        let mut response = self::reply(status, "text/plain; charset=utf-8", Bytes::new());
        response.headers_mut().insert(LOCATION, to);

        Ok(response)
    }

    async fn find_files(self, reply: reqwest::Response) -> Result<Response<Body>, Refusal> {
        let status = reply.status();
        let Some(found) = small(reply, LARGEST_LIST).await else {
            self.ending.tell(Ended::Unreachable);

            return Err(unreachable());
        };
        self.ending.tell(Ended::Succeeded);
        match files::without_login(&found, &self.server) {
            Ok(Some(found)) if !has_login(&found, self.login.as_ref()) => Ok(self::reply(
                status,
                "application/vnd.git-lfs+json",
                found.into(),
            )),
            _ => Err(Refusal::new(
                StatusCode::BAD_GATEWAY,
                "The Git server says where the files are in a way that Runtime does not pass on",
            )),
        }
    }
}

fn unreachable() -> Refusal {
    Refusal::new(
        StatusCode::BAD_GATEWAY,
        "The Git server does not answer, or its certificate is not valid",
    )
}

/// Without the spaces and lines that come along when a person pastes one.
pub fn pasted(token: &Secret) -> &str {
    token.expose().trim()
}

/// GitLab and GitHub take any name with a token.
pub fn basic(token: &Secret) -> String {
    let login = BASE64_STANDARD.encode(format!("git:{}", pasted(token)));

    format!("Basic {login}")
}

fn has_login(text: &[u8], login: Option<&Secret>) -> bool {
    let text = String::from_utf8_lossy(text);

    login.is_some_and(|login| {
        let encoded = basic(login);
        let encoded = encoded.trim_start_matches("Basic ");

        text.contains(pasted(login)) || text.contains(encoded)
    })
}

/// `None` if it is cut off or longer than `most`.
pub async fn small(mut reply: reqwest::Response, most: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(part) = reply.chunk().await.ok()? {
        body.extend_from_slice(&part);
        if body.len() > most {
            return None;
        }
    }

    Some(body)
}

fn passed_back<B>(
    reply: Response<B>,
    ending: Option<Ending>,
    report: Option<Report>,
    transfer: Option<Transfer>,
) -> Response<Body>
where
    B: HttpBody<Data = Bytes> + Send + Unpin + 'static,
    B::Error: Into<BoxError>,
{
    let (mut head, body) = reply.into_parts();
    head.headers = only(&head.headers, &PASSED_BACK);
    let body = Followed {
        body,
        ending,
        report,
        _transfer: transfer,
    };

    Response::from_parts(head, body.boxed_unsync())
}

/// Tells the server how a request ended, once its answer has passed by.
struct Followed<B> {
    body: B,
    ending: Option<Ending>,
    report: Option<Report>,
    _transfer: Option<Transfer>,
}

impl<B> HttpBody for Followed<B>
where
    B: HttpBody<Data = Bytes> + Unpin,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, BoxError>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(context));
        let ended = match &frame {
            Some(Ok(frame)) => {
                if let (Some(report), Some(bytes)) = (&mut self.report, frame.data_ref()) {
                    report.read(bytes);
                }

                None
            }
            Some(Err(_)) => Some(Ended::Unreachable),
            None => match self.report.take().map(Report::rejected) {
                Some(None) => {
                    self.ending = None;

                    None
                }
                Some(Some(rejected)) if !rejected.is_empty() => Some(Ended::Rejected(rejected)),
                _ => Some(Ended::Succeeded),
            },
        };
        if let Some(ended) = ended
            && let Some(ending) = self.ending.take()
        {
            ending.tell(ended);
        }

        Poll::Ready(frame.map(|frame| frame.map_err(Into::into)))
    }
}

/// What was read of a request already, and then the rest of it.
#[derive(Default)]
pub struct Resumed {
    first: Option<Bytes>,
    rest: Option<Incoming>,
}

impl From<Bytes> for Resumed {
    fn from(whole: Bytes) -> Self {
        Self {
            first: Some(whole),
            rest: None,
        }
    }
}

impl HttpBody for Resumed {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        if let Some(first) = self.first.take() {
            return Poll::Ready(Some(Ok(Frame::data(first))));
        }

        match &mut self.rest {
            Some(rest) => Pin::new(rest).poll_frame(context),
            None => Poll::Ready(None),
        }
    }

    fn is_end_stream(&self) -> bool {
        self.first.is_none() && self.rest.as_ref().is_none_or(HttpBody::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        let first = self.first.as_ref().map_or(0, Bytes::len) as u64;
        let rest = match &self.rest {
            Some(rest) => rest.size_hint().exact(),
            None => Some(0),
        };

        rest.map_or_else(SizeHint::default, |rest| SizeHint::with_exact(first + rest))
    }
}

/// The repositories that one command may read, as the server said.
#[derive(Default)]
pub struct Allowed(Mutex<HashSet<String>>);

impl Allowed {
    fn insert(&self, repository: String) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.insert(repository);
    }

    fn contains(&self, repository: &str) -> bool {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);

        all.contains(repository)
    }
}

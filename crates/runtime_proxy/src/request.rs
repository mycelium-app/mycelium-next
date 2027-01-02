//! One request from an agent, and its reply.

use std::{path::PathBuf, sync::Arc, time::Duration};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, LengthLimitError, Limited, combinators::UnsyncBoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1,
    header::{
        AUTHORIZATION, CONNECTION, CONTENT_TYPE, HOST, HeaderName, PROXY_AUTHENTICATE, SET_COOKIE,
        TE, TRAILER, TRANSFER_ENCODING, UPGRADE,
    },
};
use hyper_util::rt::TokioIo;
use runtime_protocol::{providers::KeyForm, settings::ApiFormat};
use runtime_proxy::messages::{self, Answer, Caller, Question};
use serde::{Serialize, de::DeserializeOwned};
use tokio::{io::BufReader, net::UnixStream, time::timeout};

use crate::{
    git::{authority::Authority, files::Transfers},
    models, provider,
    spending::Book,
    usage::Reader,
};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub type Body = UnsyncBoxBody<Bytes, BoxError>;

const LARGEST_REQUEST: usize = 64 * 1024 * 1024;

/// An agent that never finishes a request must not keep this program running.
pub const REQUEST_TIME: Duration = Duration::from_secs(10 * 60);

/// Every request that may use a key. Others, such as managing keys, are refused.
const ENDPOINTS: [(&str, ApiFormat); 5] = [
    ("/messages", ApiFormat::AnthropicMessages),
    ("/messages/count_tokens", ApiFormat::AnthropicMessages),
    ("/responses", ApiFormat::OpenaiResponses),
    ("/responses/compact", ApiFormat::OpenaiResponses),
    ("/chat/completions", ApiFormat::OpenaiChatCompletions),
];

/// Whatever else an agent sends is left out, because a header could choose a
/// model or an account that the server was not asked about. `accept-encoding` is
/// left out because a compressed reply cannot be counted.
const PASSED_ON: [&str; 14] = [
    "accept",
    "anthropic-beta",
    "anthropic-version",
    "content-type",
    "conversation_id",
    "http-referer",
    "openai-beta",
    "originator",
    "session-id",
    "session_id",
    "user-agent",
    "x-client-request-id",
    "x-session-affinity",
    "x-title",
];

/// The same for a query. Claude Code sends this one.
const QUERY: &str = "beta=true";

/// About one connection and not about what it carries.
const CONNECTION_HEADERS: [HeaderName; 8] = [
    CONNECTION,
    HeaderName::from_static("keep-alive"),
    HeaderName::from_static("proxy-connection"),
    PROXY_AUTHENTICATE,
    TE,
    TRAILER,
    TRANSFER_ENCODING,
    UPGRADE,
];

pub struct Proxy {
    /// The server's socket.
    pub server: PathBuf,
    pub client: reqwest::Client,
    pub book: Arc<Book>,
    /// Only for addresses that start with https://.
    pub git: reqwest::Client,
    pub authority: Authority,
    /// The same two for OpenBao.
    pub bao: reqwest::Client,
    pub bao_authority: Authority,
    pub transfers: Arc<Transfers>,
}

/// Why a request got no reply from a provider. The agent is told.
struct Refusal(StatusCode, String);

impl Refusal {
    fn new(status: StatusCode, reason: impl Into<String>) -> Self {
        Self(status, reason.into())
    }
}

/// `chat` is set if the server vouched for the caller. Otherwise the request
/// has to carry a pass.
pub async fn answer(
    proxy: Arc<Proxy>,
    chat: Option<Caller>,
    request: Request<Incoming>,
) -> Response<Body> {
    let result = proxy.forward(chat, request).await;

    result.unwrap_or_else(|Refusal(status, message)| {
        let error = serde_json::json!({
            "type": "error",
            "error": { "type": "runtime_proxy", "message": message },
        });
        let body = Full::from(error.to_string())
            .map_err(|never| match never {})
            .boxed_unsync();
        let mut response = Response::new(body);
        *response.status_mut() = status;
        response.headers_mut().insert(
            CONTENT_TYPE,
            hyper::header::HeaderValue::from_static("application/json"),
        );

        response
    })
}

impl Proxy {
    async fn forward(
        &self,
        chat: Option<Caller>,
        request: Request<Incoming>,
    ) -> Result<Response<Body>, Refusal> {
        let (head, body) = request.into_parts();
        let path = head.uri.path();
        let path = path.strip_prefix("/v1").unwrap_or(path);
        let query = head.uri.query();
        let known = head.method == Method::POST && query.is_none_or(|query| query == QUERY);
        let endpoint = ENDPOINTS.iter().find(|(endpoint, _)| *endpoint == path);
        let Some((path, format)) = endpoint.filter(|_| known) else {
            return Err(Refusal::new(
                StatusCode::NOT_FOUND,
                "Runtime does not pass this request on to providers",
            ));
        };
        let Some(caller) = chat.clone().or_else(|| pass(&head.headers)) else {
            return Err(Refusal::new(
                StatusCode::UNAUTHORIZED,
                "the request has no pass",
            ));
        };
        let body = Limited::new(body, LARGEST_REQUEST).collect();
        let body = match timeout(REQUEST_TIME, body).await {
            Ok(Ok(body)) => body.to_bytes(),
            Ok(Err(error)) if error.is::<LengthLimitError>() => {
                return Err(Refusal::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "the request is larger than 64 MB",
                ));
            }
            Ok(Err(_)) | Err(_) => {
                return Err(Refusal::new(
                    StatusCode::BAD_REQUEST,
                    "the request was cut off",
                ));
            }
        };
        let models = models::named_in(&body).map_err(|_| {
            Refusal::new(
                StatusCode::BAD_REQUEST,
                "Runtime cannot tell which model the request is for",
            )
        })?;
        let question = Question {
            caller,
            format: *format,
            models,
        };
        let (answer, server) = self.ask(&question).await.map_err(|_| {
            Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Runtime's server is not answering",
            )
        })?;

        let mut headers = HeaderMap::new();
        for (name, value) in &head.headers {
            if PASSED_ON.contains(&name.as_str()) {
                headers.append(name, value.clone());
            }
        }

        let path = match query {
            Some(query) => format!("{path}?{query}"),
            None => (*path).to_owned(),
        };
        match answer {
            Answer::Call { account, provider } => {
                let reply =
                    provider::call(&self.client, &provider, Method::POST, &path, headers, body)
                        .await
                        .map_err(|error| {
                            Refusal::new(StatusCode::BAD_GATEWAY, error.to_string())
                        })?;

                self.book.answered(account, provider, reply.status());
                if !reply.status().is_success() {
                    return Ok(cleaned(reply));
                }

                let mut reader =
                    Reader::new(self.book.clone(), account, question.models, reply.headers());

                Ok(cleaned(reply.map(|body| {
                    body.map_frame(move |frame| {
                        if let Some(bytes) = frame.data_ref() {
                            reader.read(bytes);
                        }

                        frame
                    })
                })))
            }
            Answer::PassOn if chat.is_none() => {
                let reply = pass_on(server, &path, headers, body).await.map_err(|_| {
                    Refusal::new(
                        StatusCode::BAD_GATEWAY,
                        "the connection to the machine that calls the provider was lost",
                    )
                })?;

                Ok(cleaned(reply))
            }
            Answer::PassOn => Err(Refusal::new(
                StatusCode::BAD_GATEWAY,
                "this machine does not hold the provider's key",
            )),
            Answer::Refuse { reason } => Err(Refusal::new(StatusCode::FORBIDDEN, reason)),
        }
    }

    pub async fn ask<A: DeserializeOwned>(
        &self,
        question: &impl Serialize,
    ) -> std::io::Result<(A, BufReader<UnixStream>)> {
        let stream = UnixStream::connect(&self.server).await?;
        let mut server = BufReader::new(stream);
        messages::write(&mut server, question).await?;
        let answer = messages::read(&mut server).await?;

        Ok((answer, server))
    }
}

/// Agents send it the way they would send a key.
fn pass(headers: &HeaderMap) -> Option<Caller> {
    let bearer = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
    let key = || {
        headers
            .get(KeyForm::ApiKeyHeader.header())
            .and_then(|value| value.to_str().ok())
    };

    bearer
        .or_else(key)
        .map(|pass| Caller::Pass(pass.to_owned()))
}

async fn pass_on(
    server: BufReader<UnixStream>,
    path: &str,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response<Incoming>, BoxError> {
    let (mut sender, connection) = http1::handshake(TokioIo::new(server)).await?;
    tokio::spawn(connection);
    let mut request = Request::post(path)
        .header(HOST, "runtime")
        .body(Full::new(body))?;
    request.headers_mut().extend(headers);
    let reply = sender.send_request(request).await?;

    Ok(reply)
}

fn cleaned<B>(reply: Response<B>) -> Response<Body>
where
    B: hyper::body::Body<Data = Bytes> + Send + 'static,
    B::Error: Into<BoxError>,
{
    let mut reply = reply.map(|body| body.map_err(Into::into).boxed_unsync());
    remove_connection_headers(reply.headers_mut());
    reply.headers_mut().remove(SET_COOKIE);

    reply
}

fn remove_connection_headers(headers: &mut HeaderMap) {
    let named: Vec<HeaderName> = headers
        .get_all(CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| name.trim().parse().ok())
        .collect();
    for name in named.into_iter().chain(CONNECTION_HEADERS) {
        headers.remove(name);
    }
}

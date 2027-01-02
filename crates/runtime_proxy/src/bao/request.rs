//! One request of an agent's `bao`, and its reply.

use std::{fmt, time::Duration};

use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode,
    body::Incoming,
    header::{CONTENT_ENCODING, CONTENT_TYPE, HOST, HeaderValue},
};
use reqwest::Url;
use runtime_protocol::mcp::Secret;
use runtime_proxy::messages::{
    Caller,
    bao::{Answer, Operation, Question, Request as Asked, Serve},
    git::Ended,
};
use serde::{
    Deserializer as _,
    de::{IgnoredAny, MapAccess, Visitor},
};
use serde_json::{Value, json};
use tokio::time::timeout;

use super::{
    target::target,
    token::{self, TOKEN},
};
use crate::{
    git::{
        request::{
            Ending, Refusal, Resumed, only, pass_on, pasted, reply, server_of, small, whole,
        },
        tunnel::Connection,
    },
    request::{Body, Proxy, REQUEST_TIME},
};

const LARGEST: usize = 32 * 1024 * 1024;

/// OpenBao gives up on a request after 90 seconds.
const CALL_TIME: Duration = Duration::from_secs(120);

const PASSED_ON: [&str; 4] = ["accept", "content-type", "user-agent", "x-vault-request"];
const PASSED_BACK: [&str; 2] = ["cache-control", "content-type"];

/// `bao` tries again by itself after a 412, a 429 or a 5xx, which could do a thing twice and
/// would ask a person twice.
const NOT_TO_TRY_AGAIN: StatusCode = StatusCode::FAILED_DEPENDENCY;

const HOLD_LOGINS: [&str; 3] = ["auth", "wrap_info", "access_token"];

const HOLDS_TOKEN: &str = "OpenBao did this, but its answer has a token or a login in it, or cannot be read. Runtime does not show that to a chat";

pub enum Source {
    Agent(Agent),
    /// Another machine's agent, as this machine's server vouches.
    Machine(Serve),
}

/// The `bao` at the other end of a connection.
pub struct Agent {
    pub pass: String,
    pub server: Url,
    pub connection: Connection,
}

pub async fn answer(proxy: &Proxy, source: &Source, request: Request<Incoming>) -> Response<Body> {
    let result = forward(proxy, source, request).await;

    result.unwrap_or_else(|Refusal(status, reason)| {
        let text = json!({ "errors": [reason] }).to_string();

        reply(status, "application/json", text.into())
    })
}

fn failed(reason: impl Into<String>) -> Refusal {
    Refusal::new(NOT_TO_TRY_AGAIN, reason)
}

async fn forward(
    proxy: &Proxy,
    source: &Source,
    request: Request<Incoming>,
) -> Result<Response<Body>, Refusal> {
    let (head, body) = request.into_parts();
    let target = target(&head.method, &head.uri, &head.headers)
        .map_err(|reason| Refusal::new(StatusCode::FORBIDDEN, reason))?;
    let server = match source {
        Source::Agent(agent) => agent.server.clone(),
        Source::Machine(_) => server_of(&head.headers, &proxy.bao_authority)?,
    };
    let has_body = matches!(
        target.request,
        Asked::Use {
            operation: Operation::Write | Operation::Patch,
            ..
        }
    );
    let most = if has_body { LARGEST } else { 0 };
    let Ok(Ok(body)) = timeout(REQUEST_TIME, whole(body, most)).await else {
        let reason = if has_body {
            "Runtime cannot read what was sent to OpenBao, or it is larger than 32 MB"
        } else {
            "Runtime does not pass on this request to OpenBao with something in its body"
        };

        return Err(Refusal::new(StatusCode::BAD_REQUEST, reason));
    };
    let (caller, number) = match source {
        Source::Agent(agent) => (Caller::Pass(agent.pass.clone()), None),
        Source::Machine(serve) => {
            let caller = Caller::Chat {
                machine: serve.machine.clone(),
                chat: serve.chat,
            };

            (caller, Some(serve.number.clone()))
        }
    };
    let question = Question {
        caller,
        server: server.origin().ascii_serialization(),
        path: target.path,
        request: target.request,
        number,
    };
    let answered = proxy.ask(&question);
    let answered = match source {
        Source::Agent(agent) => tokio::select! {
            answered = answered => answered,
            () = agent.connection.leaves() => return Err(failed("bao has stopped")),
        },
        Source::Machine(_) => answered.await,
    };
    let (answer, stream) =
        answered.map_err(|_| failed("Runtime's server is not answering. Nothing was sent"))?;
    let mut headers = only(&head.headers, &PASSED_ON);
    match (answer, source) {
        (Answer::Refuse { reason }, _) => Err(Refusal::new(StatusCode::FORBIDDEN, reason)),
        (Answer::Call { token }, _) => {
            let call = Call {
                token,
                server,
                request: question.request,
                ending: Ending(stream),
            };

            call.make(proxy, head.method, &target.address, headers, body)
                .await
        }
        (Answer::PassOn, Source::Agent(_)) => {
            let host = HeaderValue::from_str(server.authority());
            headers.insert(
                HOST,
                host.map_err(|_| failed("This address cannot be sent"))?,
            );
            let body = Resumed::from(body);
            let passed_on = pass_on(stream, &head.method, &target.address, headers, body).await;
            let reply = passed_on.map_err(|_| {
                failed("The connection to the machine that holds the token was lost. It is not known whether OpenBao did this")
            })?;
            let (mut head, body) = reply.into_parts();
            head.headers = only(&head.headers, &PASSED_BACK);

            Ok(Response::from_parts(
                head,
                body.map_err(Into::into).boxed_unsync(),
            ))
        }
        (Answer::PassOn, Source::Machine(_)) => {
            Err(failed("This machine does not hold the token of OpenBao"))
        }
    }
}

struct Call {
    token: Secret,
    server: Url,
    request: Asked,
    ending: Ending,
}

impl Call {
    async fn make(
        self,
        proxy: &Proxy,
        method: Method,
        address: &str,
        mut headers: HeaderMap,
        body: Bytes,
    ) -> Result<Response<Body>, Refusal> {
        let Self {
            token: secret,
            server,
            request: asked,
            ending,
        } = self;
        let address = server.join(address);
        let address = address.map_err(|_| failed("This address cannot be sent"))?;
        let token = token::header(&secret);
        let token = token
            .ok_or_else(|| failed("The token of this tool has characters that cannot be sent"))?;
        headers.insert(TOKEN, token);
        let request = proxy
            .bao
            .request(method, address)
            .headers(headers)
            .body(body);
        let answer = async {
            let reply = request.send().await.ok()?;
            let (status, headers) = (reply.status(), reply.headers().clone());

            Some((status, headers, small(reply, LARGEST).await?))
        };
        let answer = timeout(CALL_TIME, answer).await.ok().flatten();
        let Some((status, headers, text)) = answer else {
            ending.tell(Ended::Unreachable);

            return Err(failed(
                "OpenBao does not answer, its certificate is not valid, or its answer is larger than 32 MB. It is not known whether it did this",
            ));
        };
        ending.tell(if status.is_success() {
            Ended::Succeeded
        } else {
            Ended::Refused {
                status: status.as_u16(),
            }
        });
        if status.is_redirection() {
            return Err(failed(
                "OpenBao sends this request to another address. Runtime does not follow it there",
            ));
        }

        let is_encoded = headers.contains_key(CONTENT_ENCODING);
        let text = match without_token(&asked, &secret, text) {
            Some(text) if !is_encoded => text,
            _ if status.is_success() => {
                return Err(Refusal::new(StatusCode::FORBIDDEN, HOLDS_TOKEN));
            }
            _ => Vec::new(),
        };
        let is_tried_again = status.is_server_error()
            || matches!(
                status,
                StatusCode::PRECONDITION_FAILED | StatusCode::TOO_MANY_REQUESTS
            );
        if is_tried_again {
            return Err(failed(format!(
                "OpenBao answered with status {}. {}",
                status.as_u16(),
                errors(&text)
            )));
        }

        let mut response = reply(status, "application/json", text.into());
        response.headers_mut().remove(CONTENT_TYPE);
        response.headers_mut().extend(only(&headers, &PASSED_BACK));

        Ok(response)
    }
}

/// `None` if a token could be in it. Only what the token says of itself is taken out.
fn without_token(asked: &Asked, token: &Secret, text: Vec<u8>) -> Option<Vec<u8>> {
    let text = if *asked == Asked::LookUpToken {
        let mut answer: Value = serde_json::from_slice(&text).ok()?;
        if let Some(data) = answer.get_mut("data").and_then(Value::as_object_mut) {
            data.remove("id");
            data.remove("accessor");
        }

        answer.to_string().into_bytes()
    } else {
        text
    };
    let has_token = has_login(&text) || String::from_utf8_lossy(&text).contains(pasted(token));

    (!has_token).then_some(text)
}

/// A token that OpenBao made is in `auth`, and one that leads to an answer is in
/// `wrap_info`. As a provider of logins it puts one in `access_token`. An object that cannot
/// be read counts as one with a token.
fn has_login(text: &[u8]) -> bool {
    let is_object = text.trim_ascii_start().starts_with(b"{");
    let mut reader = serde_json::Deserializer::from_slice(text);
    let has_login = reader.deserialize_map(HasLogin);

    is_object && (has_login.unwrap_or(true) || reader.end().is_err())
}

struct HasLogin;

impl<'de> Visitor<'de> for HasLogin {
    type Value = bool;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an answer of OpenBao")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<bool, M::Error> {
        let mut has_login = false;
        while let Some(name) = map.next_key::<String>()? {
            let is_filled = map.next_value::<Option<IgnoredAny>>()?.is_some();
            let is_login = HOLD_LOGINS
                .iter()
                .any(|holds| name.eq_ignore_ascii_case(holds));
            has_login |= is_filled && is_login;
        }

        Ok(has_login)
    }
}

fn errors(text: &[u8]) -> String {
    let answer: Value = serde_json::from_slice(text).unwrap_or_default();
    let errors = answer["errors"].as_array().into_iter().flatten();

    errors
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(". ")
}

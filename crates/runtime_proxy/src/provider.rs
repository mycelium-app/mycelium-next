//! Calls a provider with its key.

use std::{collections::HashMap, time::Duration};

use bytes::Bytes;
use hyper::{
    HeaderMap, Method, Response, StatusCode,
    header::{AUTHORIZATION, HeaderName, HeaderValue, InvalidHeaderValue},
};
use reqwest::{Client, Url, redirect::Policy, retry};
use runtime_protocol::{
    account::{OfferedModel, Spending},
    id::{ModelId, Timestamp},
    providers,
};
use runtime_proxy::messages::{KeyCheck, Provider};
use serde_json::Value;
use tokio::time::timeout;

use crate::{
    offered::{self, Prices},
    spending::millionths,
};

/// The longest list known is 2 MB.
const LONGEST_REPLY: usize = 8 * 1024 * 1024;
const PROBE_TIME: Duration = Duration::from_secs(10);
const CREDITS_TIME: Duration = Duration::from_secs(10);

const UNEXPECTED: &str = "the provider did not answer as expected, so the key could not be checked";

/// Never says what was sent, because that includes the key.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error(
        "the provider's address is not valid. Write it as https://api.example.com/v1, without a key"
    )]
    Address,
    #[error("the provider's key has characters that cannot be sent")]
    Key(#[from] InvalidHeaderValue),
    #[error("could not reach the provider: its address may be wrong, or it may be offline")]
    Unreachable,
    #[error("the provider's reply was cut off")]
    CutOff,
    #[error("the provider's reply is too long to be a list of models")]
    TooLong,
    #[error("the provider answered with status {0}")]
    Status(u16),
    #[error("cannot read what was spent")]
    Files(#[from] std::io::Error),
    #[error(
        "there is no list of models at this address. Check that it includes its version, such as /v1"
    )]
    NoList,
}

/// The error itself names the whole address.
impl From<reqwest::Error> for CallError {
    fn from(_: reqwest::Error) -> Self {
        Self::Unreachable
    }
}

/// A redirect is handed back and not followed, because it could lead the key
/// to another site.
pub fn client() -> reqwest::Result<Client> {
    Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .build()
}

/// The same for Git servers, which are never asked without encryption.
pub fn client_of_git() -> reqwest::Result<Client> {
    Client::builder()
        .redirect(Policy::none())
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .build()
}

/// The same for OpenBao. Nothing is sent a second time, whatever goes wrong.
pub fn client_of_bao() -> reqwest::Result<Client> {
    Client::builder()
        .redirect(Policy::none())
        .retry(retry::never())
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .build()
}

/// A login, a query or a fragment in an address could hold a key.
fn address_of(provider: &Provider) -> Result<Url, CallError> {
    let address = Url::parse(&provider.address).map_err(|_| CallError::Address)?;
    let is_plain = matches!(address.scheme(), "http" | "https")
        && address.username().is_empty()
        && address.password().is_none()
        && address.query().is_none()
        && address.fragment().is_none();

    if is_plain {
        Ok(address)
    } else {
        Err(CallError::Address)
    }
}

/// `path` comes after the provider's address, and may have a query.
pub async fn call(
    client: &Client,
    provider: &Provider,
    method: Method,
    path: &str,
    mut headers: HeaderMap,
    body: Bytes,
) -> Result<Response<reqwest::Body>, CallError> {
    let address = address_of(provider)?;
    let whole = format!("{}{path}", address.as_str().trim_end_matches('/'));
    let whole = Url::parse(&whole).map_err(|_| CallError::Address)?;
    let known = address.host_str().and_then(providers::with_host);
    let form = known.map_or(providers::KeyForm::Bearer, |known| known.key);
    let name = match form {
        providers::KeyForm::Bearer => AUTHORIZATION,
        providers::KeyForm::ApiKeyHeader => HeaderName::from_static(form.header()),
    };
    let mut value = HeaderValue::from_str(&form.format().replace("{}", &provider.key))?;
    value.set_sensitive(true);
    headers.insert(name, value);
    let reply = client
        .request(method, whole)
        .headers(headers)
        .body(body)
        .send()
        .await?;

    Ok(reply.into())
}

pub async fn list_models(
    client: &Client,
    provider: &Provider,
) -> Result<Vec<OfferedModel>, CallError> {
    let list = list(client, provider).await?;

    offered::read(&list).ok_or(CallError::NoList)
}

pub async fn list_prices(
    client: &Client,
    provider: &Provider,
) -> Result<HashMap<ModelId, Prices>, CallError> {
    let list = list(client, provider).await?;

    offered::prices(&list).ok_or(CallError::NoList)
}

async fn list(client: &Client, provider: &Provider) -> Result<Vec<u8>, CallError> {
    let reply = ask_for_models(client, provider).await?;
    if !reply.status().is_success() {
        return Err(CallError::Status(reply.status().as_u16()));
    }

    whole(reply).await
}

pub struct AboutKey {
    pub works: bool,
    pub limit: Option<Spending>,
}

/// `None` if the provider has no answer to this. Only OpenRouter does.
pub async fn ask_about_key(
    client: &Client,
    provider: &Provider,
) -> Result<Option<AboutKey>, CallError> {
    if address_of(provider)?.host_str() != Some(providers::OPENROUTER.host) {
        return Ok(None);
    }

    let reply = ask_openrouter(client, provider, "/key").await?;
    if reply.status() == StatusCode::UNAUTHORIZED {
        return Ok(Some(AboutKey {
            works: false,
            limit: None,
        }));
    }

    if !reply.status().is_success() {
        return Err(CallError::Status(reply.status().as_u16()));
    }

    let about: Value = serde_json::from_slice(&whole(reply).await?).unwrap_or_default();
    let Some(is_management_key) = about.pointer("/data/is_management_key") else {
        return Ok(None);
    };

    Ok(Some(AboutKey {
        works: is_management_key != &Value::Bool(true),
        limit: limit(&about["data"]),
    }))
}

fn limit(key: &Value) -> Option<Spending> {
    let limit = key.get("limit")?.as_f64()?;
    let left = key.get("limit_remaining")?.as_f64()?;
    let budgets = key.get("budgets").and_then(Value::as_array);
    let resets_at = budgets.and_then(|budgets| {
        let own = budgets
            .iter()
            .find(|budget| budget["scope"] == "key_limit")?;
        let instant: jiff::Timestamp = own["resets_at"].as_str()?.parse().ok()?;

        Some(Timestamp(instant.as_millisecond().unsigned_abs()))
    });

    Some(Spending::OfLimit {
        used: millionths(limit - left),
        limit: millionths(limit),
        resets_at,
    })
}

/// In millionths of a US dollar. Only OpenRouter tells, and not every key: one that is
/// refused here can still work.
pub async fn credits_left(client: &Client, provider: &Provider) -> Option<u64> {
    if address_of(provider).ok()?.host_str() != Some(providers::OPENROUTER.host) {
        return None;
    }

    let read = async {
        let reply = ask_openrouter(client, provider, "/credits").await.ok()?;
        if !reply.status().is_success() {
            return None;
        }

        whole(reply).await.ok()
    };
    let body = timeout(CREDITS_TIME, read).await.ok()??;
    let credits: Value = serde_json::from_slice(&body).ok()?;
    let bought = credits.pointer("/data/total_credits")?.as_f64()?;
    let used = credits.pointer("/data/total_usage")?.as_f64()?;

    Some(millionths(bought - used))
}

/// Asks only for what a key can read for free. What the provider says about a bad
/// key is not passed on, because some repeat the key.
pub async fn check_key(client: &Client, provider: &Provider) -> Result<KeyCheck, CallError> {
    let address = address_of(provider)?;
    if provider.key.trim().is_empty() {
        return Ok(KeyCheck::Refused {
            reason: "there is no key. Enter one".to_owned(),
        });
    }

    if address.host_str() == Some(providers::OPENROUTER.host) {
        return check_openrouter_key(client, provider).await;
    }

    let reply = ask_for_models(client, provider).await?;
    let status = reply.status();
    let body = whole(reply).await?;
    if let Some(problem) = problem(status, &body) {
        return Ok(problem);
    }

    if offered::read(&body).is_none() {
        return Ok(unknown(CallError::NoList));
    }

    // Some providers show their list to anyone, and some to anyone without a key.
    let made_up = Provider {
        address: provider.address.clone(),
        key: "not-a-key".to_owned(),
    };
    let probe = timeout(PROBE_TIME, ask_for_models(client, &made_up)).await;
    let status = match &probe {
        Ok(Ok(reply)) => reply.status().as_u16(),
        _ => 0,
    };

    Ok(match status {
        400 | 401 | 403 => KeyCheck::Works,
        200..=299 => {
            unknown("this provider shows its models with any key, so the key could not be checked")
        }
        _ => unknown(UNEXPECTED),
    })
}

/// OpenRouter shows its models to anyone, and tells a key about itself.
async fn check_openrouter_key(client: &Client, provider: &Provider) -> Result<KeyCheck, CallError> {
    let reply = ask_openrouter(client, provider, "/key").await?;
    let status = reply.status();
    let body = whole(reply).await?;
    if let Some(problem) = problem(status, &body) {
        return Ok(problem);
    }

    let about: Value = serde_json::from_slice(&body).unwrap_or_default();

    Ok(match about.pointer("/data/is_management_key") {
        Some(Value::Bool(true)) => KeyCheck::Refused {
            reason: "this key can only manage other keys. Make an ordinary API key".to_owned(),
        },
        Some(_) => KeyCheck::Works,
        None => unknown(UNEXPECTED),
    })
}

async fn ask_openrouter(
    client: &Client,
    provider: &Provider,
    path: &str,
) -> Result<reqwest::Response, CallError> {
    let nothing = HeaderMap::new();
    let reply = call(client, provider, Method::GET, path, nothing, Bytes::new()).await?;

    Ok(reply.into())
}

async fn ask_for_models(
    client: &Client,
    provider: &Provider,
) -> Result<reqwest::Response, CallError> {
    let mut headers = HeaderMap::new();
    let mut path = "/models";
    if address_of(provider)?.host_str() == Some(providers::ANTHROPIC.host) {
        headers.insert("anthropic-version", HeaderValue::from_static("2023-06-01"));
        path = "/models?limit=1000";
    }

    let reply = call(client, provider, Method::GET, path, headers, Bytes::new()).await?;

    Ok(reply.into())
}

async fn whole(mut reply: reqwest::Response) -> Result<Vec<u8>, CallError> {
    let mut body = Vec::new();
    while let Some(part) = reply.chunk().await.map_err(|_| CallError::CutOff)? {
        if body.len() + part.len() > LONGEST_REPLY {
            return Err(CallError::TooLong);
        }

        body.extend_from_slice(&part);
    }

    Ok(body)
}

/// What a reply says about the key, if it is not a success. Google and xAI answer
/// 400 to a wrong key, and others to a wrong address. A 403 can be about a good key
/// with few rights.
fn problem(status: StatusCode, body: &[u8]) -> Option<KeyCheck> {
    let is_about_key = || {
        let body = String::from_utf8_lossy(body).to_lowercase();

        ["api key", "api_key", "api-key"]
            .iter()
            .any(|name| body.contains(name))
    };

    Some(match status.as_u16() {
        200..=299 => return None,
        code if code == 401 || (code == 400 && is_about_key()) => KeyCheck::Refused {
            reason: "the provider does not accept this key. Check that all of it was copied, \
                     and that it was not deleted"
                .to_owned(),
        },
        403 => unknown(
            "the provider does not allow this check with the key. Check what the key is allowed to do",
        ),
        404 => unknown(CallError::NoList),
        429 => unknown("the provider gets too many requests at the moment. Try again later"),
        _ => unknown(CallError::Status(status.as_u16())),
    })
}

fn unknown(reason: impl ToString) -> KeyCheck {
    KeyCheck::Unknown {
        reason: reason.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::net::SocketAddr;

    use runtime_protocol::id::AccountId;
    use runtime_proxy::messages::KeyState;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;
    use crate::spending::{Book, Spent};

    fn openrouter(place: SocketAddr) -> (Client, Provider) {
        resolved("openrouter.ai", "/api/v1", place)
    }

    fn resolved(host: &str, path: &str, place: SocketAddr) -> (Client, Provider) {
        let client = Client::builder().no_proxy().resolve(host, place);
        let provider = Provider {
            address: format!("http://{host}:{}{path}", place.port()),
            key: "sk-0123456789-made-up".to_owned(),
        };

        (client.build().unwrap(), provider)
    }

    /// Answers one request, and gives back its head.
    async fn serve(listener: &TcpListener, status: &str, body: &str) -> String {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }

        let length = body.len();
        let reply = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n{body}");
        stream.write_all(reply.as_bytes()).await.unwrap();

        String::from_utf8(head).unwrap()
    }

    #[tokio::test]
    async fn anthropic_gets_the_key_in_its_own_header() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let place = listener.local_addr().unwrap();
        let (client, provider) = resolved("api.anthropic.com", "/v1", place);
        let serve = serve(&listener, "200 OK", r#"{"data":[]}"#);

        let (models, head) = tokio::join!(list_models(&client, &provider), serve);

        models.unwrap();
        assert!(head.starts_with("GET /v1/models?limit=1000 HTTP/1.1"));
        assert!(
            head.contains("x-api-key: sk-0123456789-made-up\r\n"),
            "{head}"
        );
        assert!(head.contains("anthropic-version: 2023-06-01\r\n"), "{head}");
        assert!(!head.contains("authorization"), "{head}");
    }

    #[tokio::test]
    async fn others_get_the_key_as_a_bearer_token_also_if_their_host_is_not_known() {
        for host in ["openrouter.ai", "atlas.example.com"] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let (client, provider) = resolved(host, "/v1", listener.local_addr().unwrap());
            let serve = serve(&listener, "200 OK", r#"{"data":[]}"#);

            let (models, head) = tokio::join!(list_models(&client, &provider), serve);

            models.unwrap();
            assert!(
                head.contains("authorization: Bearer sk-0123456789-made-up\r\n"),
                "{head}"
            );
            assert!(!head.contains("x-api-key"), "{head}");
        }
    }

    #[tokio::test]
    async fn an_openrouter_key_is_asked_about_itself() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, provider) = openrouter(listener.local_addr().unwrap());
        let ordinary = r#"{"data":{"is_management_key":false}}"#;
        let management = r#"{"data":{"is_management_key":true}}"#;
        for (status, body, expected) in [
            ("200 OK", ordinary, "Works"),
            ("200 OK", management, "Refused"),
            ("401 Unauthorized", "{}", "Refused"),
            ("200 OK", "<html></html>", "Unknown"),
        ] {
            let serve = serve(&listener, status, body);
            let (check, head) = tokio::join!(check_key(&client, &provider), serve);

            assert!(format!("{:?}", check.unwrap()).starts_with(expected));
            assert!(head.starts_with("GET /api/v1/key HTTP/1.1"));
        }
    }

    #[tokio::test]
    async fn openrouter_says_how_much_of_a_limit_is_used() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, provider) = openrouter(listener.local_addr().unwrap());
        let limited = r#"{"data":{"is_management_key":false,"usage":300.0,"limit":100,
            "limit_remaining":74.5,"budgets":[
            {"scope":"workspace","resets_at":"2026-12-29T00:00:00Z"},
            {"scope":"key_limit","resets_at":"2027-01-01T00:00:00Z"}]}}"#;
        let unlimited = r#"{"data":{"is_management_key":false,"usage":300.0,"limit":null,
            "limit_remaining":null,"budgets":[]}}"#;
        let of_limit = Spending::OfLimit {
            used: 25_500_000,
            limit: 100_000_000,
            resets_at: Some(Timestamp(1_798_761_600_000)),
        };
        for (status, body, works, limit) in [
            ("200 OK", limited, true, Some(of_limit)),
            ("200 OK", unlimited, true, None),
            ("401 Unauthorized", "{}", false, None),
        ] {
            let serve = serve(&listener, status, body);
            let (about, _) = tokio::join!(ask_about_key(&client, &provider), serve);

            let about = about.unwrap().unwrap();
            assert_eq!((about.works, about.limit), (works, limit));
        }
    }

    /// What is known about a key with a limit. `None` never answers to `/credits`.
    async fn read_with_credits(credits: Option<(&str, &str)>) -> KeyState {
        read_after(credits, None).await
    }

    /// The same, after a request that cost this many dollars.
    async fn read_after(credits: Option<(&str, &str)>, dollars: Option<f64>) -> KeyState {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, provider) = openrouter(listener.local_addr().unwrap());
        let folder = tempfile::tempdir().unwrap();
        let book = Book::open(folder.path().join("spending")).unwrap();
        let about = r#"{"data":{"is_management_key":false,"limit":50,"limit_remaining":35.8}}"#;
        let serve = async {
            let mut unanswered = Vec::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.unwrap());
                }

                let is_about_credits = head.starts_with(b"GET /api/v1/credits ");
                let reply = if is_about_credits {
                    credits
                } else {
                    Some(("200 OK", about))
                };
                let Some((status, body)) = reply else {
                    unanswered.push(stream);
                    continue;
                };
                let length = body.len();
                let reply = format!(
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let account = AccountId::generate();
        if dollars.is_some() {
            let spent = Spent {
                models: Vec::new(),
                input: 1,
                cached: 0,
                written: 0,
                output: 1,
                dollars,
            };
            book.count(account, &spent);
        }

        tokio::select! {
            state = book.read_key(&client, account, &provider) => state.unwrap(),
            () = serve => unreachable!(),
        }
    }

    fn known(credits_left: Option<u64>) -> KeyState {
        KeyState {
            works: Some(true),
            spending: Some(Spending::OfLimit {
                used: 14_200_000,
                limit: 50_000_000,
                resets_at: None,
            }),
            counted: None,
            credits_left,
        }
    }

    #[tokio::test]
    async fn what_a_key_with_a_limit_of_its_own_cost_is_counted_too() {
        let refused = Some(("403 Forbidden", "{}"));

        let state = read_after(refused, Some(1.5)).await;

        assert_eq!(state.counted.unwrap().used, 1_500_000);
        assert_eq!(state.spending, known(None).spending);
    }

    #[tokio::test]
    async fn openrouter_says_how_many_credits_are_left_to_keys_that_may_know() {
        let credits = r#"{"data":{"total_credits":100.5,"total_usage":64.1}}"#;
        let refusal = r#"{"error":{"code":403,"message":"made up"}}"#;
        for (reply, left) in [
            (("200 OK", credits), Some(36_400_000)),
            (("200 OK", r#"{"data":{}}"#), None),
            (("200 OK", "<html></html>"), None),
            (("403 Forbidden", refusal), None),
            (("401 Unauthorized", refusal), None),
            (("500 Internal Server Error", ""), None),
        ] {
            assert_eq!(
                read_with_credits(Some(reply)).await,
                known(left),
                "{reply:?}"
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn what_else_is_known_does_not_wait_for_credits_that_never_come() {
        assert_eq!(read_with_credits(None).await, known(None));
    }
}

//! A pretend OpenBao, reached like a company's proxy, so real names can be used. Tests of
//! other crates include this file too, next to `internet.rs`, so it uses nothing else.

use std::{
    collections::BTreeMap,
    convert::Infallible,
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{io, net::TcpListener};

use crate::internet::{Seen, tls, tunnelled};

pub const BAO: &str = "https://bao.example.com";
pub const BAO_TOKEN: &str = "made-up-harvest-0123456789";
pub const COLOUR: &str = "green-0123456789";

#[derive(Clone, Debug)]
pub struct BaoCall {
    pub host: String,
    pub method: String,
    pub address: String,
    pub headers: BTreeMap<String, String>,
    pub body: String,
}

impl BaoCall {
    pub fn token(&self) -> Option<&str> {
        self.headers.get("x-vault-token").map(String::as_str)
    }

    /// Such as `GET /v1/secret/data/harvest`.
    pub fn line(&self) -> String {
        format!("{} {}", self.method, self.address)
    }
}

/// What a token of the pretend server is.
#[derive(Clone)]
pub struct Known {
    pub policies: Vec<String>,
    /// The start of a path, and what it may do there.
    pub may: Vec<(String, Vec<String>)>,
    pub is_renewable: bool,
    /// `None` if it never ends. Otherwise when, in seconds since 1970.
    pub ends_at: Option<u64>,
    pub made_at: u64,
    pub renewed_at: Option<u64>,
    pub lifetime: u64,
    /// What a renewal asks for. `lifetime` is what it gets.
    pub period: u64,
}

impl Known {
    pub fn may(policy: &str, may: &[(&str, &[&str])]) -> Self {
        let may = may.iter().map(|(path, all)| {
            let all = all.iter().map(|one| (*one).to_owned());

            ((*path).to_owned(), all.collect())
        });

        Self {
            policies: vec!["default".to_owned(), policy.to_owned()],
            may: may.collect(),
            is_renewable: false,
            ends_at: None,
            made_at: 1_798_761_600,
            renewed_at: None,
            lifetime: 0,
            period: 0,
        }
    }
}

struct Said {
    line: String,
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

#[derive(Default)]
struct State {
    tokens: BTreeMap<String, Known>,
    said: Vec<Said>,
}

pub struct OpenBao {
    pub folder: TempDir,
    pub port: u16,
    pub calls: Seen<BaoCall>,
    state: Arc<Mutex<State>>,
}

impl OpenBao {
    /// It knows [`BAO_TOKEN`], which may do everything.
    pub async fn start() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let mut parameters = CertificateParams::default();
        parameters.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let authority =
            CertifiedIssuer::self_signed(parameters, KeyPair::generate().unwrap()).unwrap();
        std::fs::write(folder.path().join("authority.pem"), authority.pem()).unwrap();
        let hosts = ["bao.example.com", "other.example.com"].map(str::to_owned);
        let key = KeyPair::generate().unwrap();
        let certificate = CertificateParams::new(hosts)
            .unwrap()
            .signed_by(&key, &authority)
            .unwrap();
        let tls = tls(certificate.der().clone(), &key);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let bao = Self {
            folder,
            port: listener.local_addr().unwrap().port(),
            calls: Seen::default(),
            state: Arc::default(),
        };
        bao.know(BAO_TOKEN, Known::may("harvest", &[("", &["root"])]));
        let (calls, state) = (Arc::clone(&bao.calls), Arc::clone(&bao.state));
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (tls, calls, state) = (tls.clone(), Arc::clone(&calls), Arc::clone(&state));
                tokio::spawn(async move {
                    let stream = tunnelled(stream, &Seen::default()).await?;
                    let stream = tls.accept(stream).await?;
                    let service = service_fn(|request| {
                        answer(Arc::clone(&calls), Arc::clone(&state), request)
                    });
                    let _ = http1::Builder::new()
                        .serve_connection(TokioIo::new(stream), service)
                        .await;

                    io::Result::Ok(())
                });
            }
        });

        bao
    }

    /// Replaces what the token was before.
    pub fn know(&self, token: &str, known: Known) {
        let mut state = self.state.lock().unwrap();
        state.tokens.insert(token.to_owned(), known);
    }

    pub fn forget(&self, token: &str) {
        self.state.lock().unwrap().tokens.remove(token);
    }

    /// Answers every request with this line, such as `GET /v1/secret/data/harvest`, like this.
    pub fn say(&self, line: &str, status: u16, headers: &[(&'static str, &str)], body: &str) {
        let headers = headers
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()));
        let said = Said {
            line: line.to_owned(),
            status,
            headers: headers.collect(),
            body: body.to_owned(),
        };
        self.state.lock().unwrap().said.insert(0, said);
    }

    /// The requests so far, without those that Runtime makes for itself.
    pub fn lines(&self) -> Vec<String> {
        let own = ["/v1/auth/token/", "/v1/sys/capabilities-self"];
        let calls = self.calls.lock().unwrap();
        let calls = calls
            .iter()
            .filter(|call| !own.iter().any(|own| call.address.starts_with(own)));

        calls.map(BaoCall::line).collect()
    }
}

/// As OpenBao writes a time.
fn written(seconds: u64) -> String {
    let (day, second) = (seconds / 86_400, seconds % 86_400);
    let (mut year, mut day) = (1970, day);
    let is_leap = |year: u64| year.is_multiple_of(4);
    while day >= 365 + u64::from(is_leap(year)) {
        day -= 365 + u64::from(is_leap(year));
        year += 1;
    }

    let months = [
        31,
        28 + u64::from(is_leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut month = 0;
    while day >= months[month] {
        day -= months[month];
        month += 1;
    }

    format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.5Z",
        month + 1,
        day + 1,
        second / 3600,
        second / 60 % 60,
        second % 60
    )
}

fn now() -> u64 {
    let now = std::time::SystemTime::now();

    now.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()
}

async fn answer(
    calls: Seen<BaoCall>,
    state: Arc<Mutex<State>>,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let (head, body) = request.into_parts();
    let body = body.collect().await.unwrap().to_bytes();
    let headers = head
        .headers
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()));
    let call = BaoCall {
        host: head.headers["host"].to_str().unwrap().to_owned(),
        method: head.method.to_string(),
        address: head.uri.to_string(),
        headers: headers.collect(),
        body: String::from_utf8_lossy(&body).into_owned(),
    };
    calls.lock().unwrap().push(call.clone());
    let mut state = state.lock().unwrap();
    if let Some(said) = state.said.iter().find(|said| said.line == call.line()) {
        let mut response = Response::builder().status(said.status);
        for (name, value) in &said.headers {
            response = response.header(*name, value);
        }

        return Ok(response.body(Full::from(said.body.clone())).unwrap());
    }

    let (status, answer) = answered(&mut state, &call, head.uri.path());

    Ok(Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::from(answer.to_string()))
        .unwrap())
}

fn answered(state: &mut State, call: &BaoCall, path: &str) -> (u16, Value) {
    let refused = (403, json!({ "errors": ["permission denied"] }));
    let token = call.token().unwrap_or_default();
    let Some(known) = state.tokens.get_mut(token) else {
        return refused;
    };
    let with = |data: Value| {
        (
            200,
            json!({ "data": data, "wrap_info": null, "auth": null }),
        )
    };
    let path = path.strip_prefix("/v1/").unwrap();
    if let Some(path) = path.strip_prefix("sys/internal/ui/mounts/") {
        let mounts = [
            ("secret/", "kv", "2"),
            ("transit/", "transit", ""),
            ("team/sys/", "ns_system", ""),
            ("team/auth/token/", "ns_token", ""),
        ];
        let mount = mounts.iter().find(|(mount, ..)| path.starts_with(mount));

        return mount.map_or(refused, |(path, kind, version)| {
            with(json!({ "path": path, "type": kind, "options": { "version": version } }))
        });
    }

    match path {
        "auth/token/lookup-self" => with(json!({
            "id": token,
            "accessor": "made-up-accessor",
            "policies": known.policies,
            "renewable": known.is_renewable,
            "expire_time": known.ends_at.map(written),
            "issue_time": written(known.made_at),
            "last_renewal": known.renewed_at.map(written),
            "creation_ttl": known.lifetime,
            "period": known.period,
        })),
        "auth/token/renew-self" if known.is_renewable => {
            known.renewed_at = Some(now());
            known.ends_at = Some(now() + known.lifetime);

            (200, json!({ "auth": { "client_token": token } }))
        }
        "sys/capabilities-self" => {
            let asked: Value = serde_json::from_str(&call.body).unwrap();
            let paths = asked["paths"].as_array().unwrap().iter();
            let found = paths.map(|path| {
                let path = path.as_str().unwrap();

                (path.to_owned(), json!(granted(known, path)))
            });

            with(Value::Object(found.collect()))
        }
        _ => {
            let needed: &[&str] = match call.method.as_str() {
                "GET" => &["read", "root"],
                "LIST" => &["list", "root"],
                "DELETE" => &["delete", "root"],
                _ => &["create", "update", "root"],
            };
            let granted = granted(known, path);
            if !granted.iter().any(|one| needed.contains(&one.as_str())) {
                return refused;
            }

            with(json!({ "data": { "colour": COLOUR }, "metadata": { "version": 1 } }))
        }
    }
}

fn granted(known: &Known, path: &str) -> Vec<String> {
    let found = known.may.iter().find(|(start, _)| path.starts_with(start));

    found.map_or_else(|| vec!["deny".to_owned()], |(_, all)| all.clone())
}

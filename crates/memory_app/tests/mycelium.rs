//! Reading memories from a stand-in for Mycelium, with invented data.

#![allow(clippy::unwrap_used)]

use std::{
    env,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};

use memory_app::mycelium::{Read, Step, read, read_into};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, UnboundedReceiver},
    task::yield_now,
    time::timeout,
};

const TOKEN: &str = "an-invented-token";
const LOGOUT: &str = "/auth/logout";

/// Answers each request with the next of the answers to its path, and repeats the
/// last one. A login can end unless an answer says otherwise.
struct Mycelium {
    address: String,
    /// The head and body of every request.
    requests: Arc<Mutex<Vec<String>>>,
}

type Answers = Vec<(&'static str, u16, Value)>;

impl Mycelium {
    async fn start(answers: impl FnOnce(&str) -> Answers) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let mut answers = answers(&address);
        answers.push((LOGOUT, 200, json!({})));
        let received = requests.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let Some(request) = receive(&mut stream).await else {
                    continue;
                };
                let path = request.split(' ').nth(1).unwrap().to_owned();
                received.lock().unwrap().push(request);
                let known = path.strip_prefix("/api/v1/").unwrap_or(&path);
                let is_next = |(answered, ..): &(&str, u16, Value)| *answered == known;
                let at = answers.iter().position(is_next);
                let at = at.unwrap_or_else(|| panic!("nothing answers {path}"));
                let is_last = answers.iter().filter(|answer| is_next(answer)).count() == 1;
                let (_, status, body) = match is_last {
                    true => answers[at].clone(),
                    false => answers.remove(at),
                };
                let body = body.to_string();
                let answer = format!(
                    "HTTP/1.1 {status} Answer\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        Self { address, requests }
    }

    fn read(&self) -> UnboundedReceiver<Step> {
        read(self.address.clone(), "atlas".to_owned())
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }
}

/// `None` if the app gave up before it had asked.
async fn receive(stream: &mut TcpStream) -> Option<String> {
    let mut request = Vec::new();
    loop {
        let mut part = [0; 4096];
        let count = stream.read(&mut part).await.ok();
        let count = count.filter(|count| *count > 0)?;
        request.extend_from_slice(&part[..count]);
        let text = String::from_utf8_lossy(&request).into_owned();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let head = head.to_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "));
        let length: usize = length.map_or(0, |length| length.parse().unwrap());
        if body.len() >= length {
            return Some(text);
        }
    }
}

fn device(address: &str, expires_in: u64) -> (&'static str, u16, Value) {
    let approve = format!("{address}/approve?code=BCDF-GHJK");
    let device = json!({
        "device_code": "an-invented-code",
        "user_code": "BCDF-GHJK",
        "verification_uri": format!("{address}/approve"),
        "verification_uri_complete": approve,
        "interval": 0,
        "expires_in": expires_in,
    });
    ("device", 200, device)
}

fn refused(error: &str) -> (&'static str, u16, Value) {
    let refusal = json!({ "error": error, "message": "Not now." });
    ("device/token", 400, refusal)
}

fn allowed() -> (&'static str, u16, Value) {
    (
        "device/token",
        200,
        json!({ "kind": "memories", "token": TOKEN }),
    )
}

async fn next(steps: &mut UnboundedReceiver<Step>) -> Step {
    let step = timeout(Duration::from_secs(20), steps.recv());
    step.await.unwrap().unwrap()
}

async fn failure(mut steps: UnboundedReceiver<Step>) -> String {
    loop {
        match next(&mut steps).await {
            Step::Approve(_) => {}
            Step::Failed(message) => return message,
            Step::Read(read) => panic!("{read:?}"),
        }
    }
}

fn memory(number: u8, more: Value) -> Value {
    let mut memory = json!({
        "id": format!("0191d2a4-0000-7000-8000-00000000000{number}"),
        "text": "The port is 4100.",
        "global": true,
        "groups": [],
        "project": null,
        "bank": null,
        "models": "cloud",
        "author": { "agent": null, "model": null, "chat_id": null, "chat": null },
        "created_at": "2026-11-02T09:00:00Z",
        "updated_at": "2026-11-02T09:00:00Z",
    });
    let more = more.as_object().unwrap().clone();
    memory.as_object_mut().unwrap().extend(more);
    memory
}

#[tokio::test]
async fn a_memory_that_only_some_models_may_read_is_counted_and_never_handed_over() {
    let only_for = |number, models: &str| {
        let text = format!("A secret for {models} models.");
        memory(number, json!({ "models": models, "text": text }))
    };
    let memories = [
        only_for(1, "private"),
        only_for(2, "zdr"),
        only_for(3, "a kind that comes later"),
        memory(4, json!({})),
    ];
    let page = json!({ "memories": memories, "next": null });
    let mycelium = Mycelium::start(|address| {
        vec![
            device(address, 600),
            allowed(),
            ("export/memories", 200, page),
        ]
    })
    .await;
    let mut steps = mycelium.read();
    next(&mut steps).await;

    let read = next(&mut steps).await;

    assert!(!format!("{read:?}").contains("secret"), "{read:?}");
    let Step::Read(Read { memories, staying }) = read else {
        panic!("the memories were not read");
    };
    assert_eq!((memories.len(), staying), (1, 3));
}

#[tokio::test]
async fn every_page_is_read_once_the_person_has_approved() {
    let first = memory(
        1,
        json!({
            "global": false,
            "groups": [{ "id": "0191d2a4-0000-7000-8000-0000000000aa", "name": "Work" }],
            "project": "harbour",
            "author": {
                "agent": "claude",
                "model": "opus",
                "chat_id": "0191d2a4-0000-7000-8000-0000000000bb",
                "chat": "Plan the release",
            },
        }),
    );
    let second = memory(2, json!({}));
    let mycelium = Mycelium::start(|address| {
        vec![
            device(address, 600),
            refused("authorization_pending"),
            ("device/token", 503, json!({})),
            allowed(),
            (
                "export/memories",
                200,
                json!({ "memories": [first], "next": "two" }),
            ),
            ("export/memories?after=two", 502, json!({})),
            ("export/memories?after=two", 503, json!({})),
            (
                "export/memories?after=two",
                200,
                json!({ "memories": [second], "next": null }),
            ),
        ]
    })
    .await;

    let mut steps = mycelium.read();

    let approve = format!("{}/approve?code=BCDF-GHJK", mycelium.address);
    assert_eq!(next(&mut steps).await, Step::Approve(approve));
    let Step::Read(Read { memories, staying }) = next(&mut steps).await else {
        panic!("the memories were not read");
    };
    let [first, second] = memories.as_slice() else {
        panic!("{memories:?}");
    };
    assert_eq!(staying, 0);
    assert_eq!(
        (first.global, first.groups[0].name.as_str()),
        (false, "Work")
    );
    assert_eq!(first.project.as_deref(), Some("harbour"));
    assert!(first.author.chat_id.is_some());
    assert_eq!((second.global, second.groups.len()), (true, 0));
    assert_eq!(second.author.chat_id, None);
    let requests = mycelium.requests();
    assert!(requests[0].contains(r#""hostname":"atlas""#));
    let pages = requests
        .iter()
        .filter(|request| request.contains("export/memories"));
    let pages: Vec<_> = pages.collect();
    assert_eq!(pages.len(), 4);
    assert!(pages.iter().all(|page| page.contains(TOKEN)));
}

fn ends_the_login(request: &str) -> bool {
    request.starts_with(&format!("POST {LOGOUT} ")) && request.contains(TOKEN)
}

#[tokio::test]
async fn the_login_ends_after_the_import_and_a_refusal_changes_nothing() {
    for status in [200, 403] {
        let mycelium = Mycelium::start(|address| {
            vec![
                device(address, 600),
                allowed(),
                (
                    "export/memories",
                    200,
                    json!({ "memories": [], "next": null }),
                ),
                (LOGOUT, status, json!({})),
            ]
        })
        .await;
        let mut steps = mycelium.read();
        next(&mut steps).await;

        let read = next(&mut steps).await;
        let end = timeout(Duration::from_secs(20), steps.recv()).await;

        assert_eq!(read, Step::Read(Read::default()));
        assert_eq!(end.unwrap(), None);
        let requests = mycelium.requests();
        assert!(ends_the_login(requests.last().unwrap()), "{requests:?}");
    }
}

#[tokio::test]
async fn closing_the_import_while_it_reads_ends_the_login() {
    let endless = json!({ "memories": [], "next": "two" });
    let mycelium = Mycelium::start(|address| {
        vec![
            device(address, 600),
            allowed(),
            ("export/memories", 200, endless.clone()),
            ("export/memories?after=two", 200, endless),
        ]
    })
    .await;
    let (steps, received) = mpsc::unbounded_channel();
    let reading = read_into(steps, &mycelium.address, "atlas");
    let closing = async {
        let is_page = |request: &String| request.contains("after=two");
        while !mycelium.requests().iter().any(is_page) {
            yield_now().await;
        }

        drop(received);
    };

    let both = async { tokio::join!(reading, closing) };
    timeout(Duration::from_secs(20), both).await.unwrap();

    let requests = mycelium.requests();
    assert!(ends_the_login(requests.last().unwrap()), "{requests:?}");
}

#[tokio::test]
async fn a_mycelium_that_stays_broken_ends_the_import() {
    let mycelium = Mycelium::start(|address| {
        vec![
            device(address, 600),
            allowed(),
            ("export/memories", 503, json!({})),
        ]
    })
    .await;

    let broken = failure(mycelium.read()).await;

    assert_eq!(
        broken,
        "Mycelium answered with an error (503). Try again later"
    );
}

#[test]
fn a_mycelium_on_this_computer_is_read_past_a_proxy() {
    let nobody = "http://127.0.0.1:1";
    let test = Command::new(env::current_exe().unwrap())
        .args(["--exact", "every_page_is_read_once_the_person_has_approved"])
        .env_remove("REQUEST_METHOD")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .env("HTTP_PROXY", nobody)
        .env("http_proxy", nobody)
        .output();
    let test = test.unwrap();

    let output = String::from_utf8_lossy(&test.stdout);
    assert!(test.status.success(), "{output}");
    assert!(output.contains("1 passed"), "{output}");
}

#[tokio::test]
async fn a_denied_and_a_late_approval_are_told_apart() {
    let denied = Mycelium::start(|address| vec![device(address, 600), refused("access_denied")]);
    let expired = Mycelium::start(|address| vec![device(address, 600), refused("expired_token")]);
    let forgotten =
        Mycelium::start(|address| vec![device(address, 0), refused("authorization_pending")]);

    let late = "The approval was not given in time. Sign in again";
    assert_eq!(
        failure(denied.await.read()).await,
        "The import was denied in Mycelium. Sign in again to approve it"
    );
    assert_eq!(failure(expired.await.read()).await, late);
    assert_eq!(failure(forgotten.await.read()).await, late);
}

#[tokio::test]
async fn a_mycelium_that_is_too_old_is_told_apart_from_none() {
    let old = Mycelium::start(|_| vec![("device", 422, json!("unknown variant"))]).await;
    let free = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nobody = format!("http://{}", free.local_addr().unwrap());
    drop(free);

    let too_old = failure(old.read()).await;
    let no_answer = failure(read(nobody, "atlas".to_owned())).await;

    assert!(too_old.ends_with("or update Mycelium"), "{too_old}");
    assert!(no_answer.starts_with("Nothing answers"), "{no_answer}");
}

#[tokio::test]
async fn an_address_that_others_could_read_along_is_refused() {
    let plain = read("http://mycelium.example.com".to_owned(), "atlas".to_owned());
    let nonsense = read(" ".to_owned(), "atlas".to_owned());
    let page = Mycelium::start(|_| vec![device("http://mycelium.example.com", 600)]).await;

    let plain = failure(plain).await;
    assert_eq!(plain, "Enter an address that starts with https://");
    let nonsense = failure(nonsense).await;
    assert!(
        nonsense.starts_with("Enter the address of Mycelium"),
        "{nonsense}"
    );
    let page = failure(page.read()).await;
    assert!(page.starts_with("No Mycelium"), "{page}");
}

#[tokio::test]
async fn closing_the_import_ends_the_sign_in() {
    let mycelium =
        Mycelium::start(|address| vec![device(address, 600), refused("authorization_pending")])
            .await;
    let (steps, mut received) = mpsc::unbounded_channel();
    let reading = read_into(steps, &mycelium.address, "atlas");
    let closing = async {
        next(&mut received).await;
        drop(received);
    };

    let both = async { tokio::join!(reading, closing) };
    timeout(Duration::from_secs(20), both).await.unwrap();
}

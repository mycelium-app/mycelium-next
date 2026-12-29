//! Drives the program as agents, a server and a provider would.
#![allow(clippy::unwrap_used)]

mod support;

use std::{collections::BTreeSet, time::Duration};

use runtime_protocol::{
    account::{OfferedModel, Spending},
    id::{AccountId, ModelId},
    settings::ApiFormat,
};
use runtime_proxy::messages::{Caller, Command, KeyCheck, KeyState, Provider, Reply};
use support::{KEY, Machine, PASS, PretendProvider, proxy};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    process::Command as Process,
    time::timeout,
};

/// Only so that a failure ends. Nothing here takes this long.
const TOO_LONG: Duration = Duration::from_secs(20);

async fn read_until(stream: &mut (impl AsyncBufRead + Unpin), text: &str) -> String {
    let mut seen = String::new();
    let reading = async {
        while !seen.contains(text) {
            assert_ne!(
                stream.read_line(&mut seen).await.unwrap(),
                0,
                "the reply ended"
            );
        }
    };
    timeout(TOO_LONG, reading).await.expect("nothing came");

    seen
}

async fn read_rest(stream: &mut (impl AsyncRead + Unpin)) -> String {
    let mut bytes = Vec::new();
    let reading = stream.read_to_end(&mut bytes);
    let _ = timeout(TOO_LONG, reading).await.expect("it did not end");

    String::from_utf8(bytes).unwrap()
}

#[tokio::test]
async fn each_part_of_a_reply_arrives_at_once() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let worker = Machine::worker(&control_plane).await;

    let mut reply = worker.message().await;
    let mut call = provider.call().await;
    call.begin().await;
    call.event("data: one\n").await;
    let first = read_until(&mut reply, "data: one\n").await;
    call.event("data: two\n").await;
    read_until(&mut reply, "data: two\n").await;
    call.end().await;

    assert!(first.starts_with("HTTP/1.1 200"), "{first}");
    assert!(first.contains("text/event-stream"), "{first}");
}

#[tokio::test]
async fn the_key_replaces_the_pass_only_on_the_control_plane() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let mut worker = Machine::worker(&control_plane).await;

    let headers =
        format!("x-api-key: {PASS}\r\nanthropic-beta: a, b\r\nCookie: a=b\r\nX-Model: other\r\n");
    let body = r#"{"model":"small","models":["other"]}"#;
    let mut reply = worker.post("/v1/messages?beta=true", &headers, body).await;
    let mut call = provider.call().await;
    call.send("HTTP/1.1 200 OK\r\nSet-Cookie: a=b\r\nRequest-Id: 7\r\nContent-Length: 2\r\n\r\nok")
        .await;
    let reply = read_rest(&mut reply).await;

    let head = &call.head;
    assert!(
        head.starts_with("post /api/v1/messages?beta=true http/1.1"),
        "{head}"
    );
    assert!(
        head.contains(&format!("authorization: bearer {KEY}\r\n")),
        "{head}"
    );
    assert!(head.contains("anthropic-beta: a, b\r\n"), "{head}");
    assert!(!head.contains(PASS), "{head}");
    assert!(!head.contains("cookie"), "{head}");
    assert!(!head.contains("x-model"), "{head}");
    assert_eq!(call.body, body.as_bytes());
    let lower = reply.to_lowercase();
    assert!(lower.contains("request-id: 7"), "{reply}");
    assert!(!lower.contains("set-cookie"), "{reply}");
    assert!(reply.ends_with("\r\n\r\nok"), "{reply}");

    let models = BTreeSet::from([ModelId::new("small"), ModelId::new("other")]);
    let asked = worker.questions.lock().unwrap()[0].clone();
    assert_eq!(asked.caller, Caller::Pass(PASS.to_owned()));
    assert_eq!(asked.format, ApiFormat::AnthropicMessages);
    assert_eq!(asked.models, models);
    let checked = control_plane.questions.lock().unwrap()[0].clone();
    assert!(matches!(checked.caller, Caller::Chat { .. }));
    assert_eq!(checked.models, models);

    let received = worker.received.lock().unwrap().clone();
    assert!(!String::from_utf8_lossy(&received).contains(KEY));
    worker.process.start_kill().unwrap();
    let mut printed = read_rest(&mut worker.process.stdout.take().unwrap()).await;
    printed += &read_rest(&mut worker.process.stderr.take().unwrap()).await;
    assert_eq!(printed, "");
}

#[tokio::test]
async fn a_reply_that_is_cut_off_arrives_cut_off() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let worker = Machine::worker(&control_plane).await;

    for machine in [&control_plane, &worker] {
        let mut reply = machine.message().await;
        let mut call = provider.call().await;
        call.begin().await;
        call.event("data: one\n").await;
        read_until(&mut reply, "data: one\n").await;
        drop(call);

        let rest = read_rest(&mut reply).await;
        assert!(!rest.contains("0\r\n\r\n"), "it looks finished: {rest:?}");
    }
}

#[tokio::test]
async fn an_agent_that_leaves_ends_the_call() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let worker = Machine::worker(&control_plane).await;

    for replying in [false, true] {
        let mut reply = worker.message().await;
        let mut call = provider.call().await;
        if replying {
            call.begin().await;
            call.event("data: one\n").await;
            read_until(&mut reply, "data: one\n").await;
        }

        drop(reply);

        assert_eq!(read_rest(&mut call.stream).await, "");
    }
}

#[tokio::test]
async fn a_long_conversation_fits_and_an_endless_one_does_not() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let worker = Machine::worker(&control_plane).await;
    let pass = format!("Authorization: Bearer {PASS}\r\n");
    let body = |megabytes: usize| {
        format!(
            r#"{{"input":"{}","model":"small"}}"#,
            "a".repeat(megabytes << 20)
        )
    };

    let long = body(20);
    let _reply = worker.post("/v1/responses", &pass, &long).await;
    assert!(provider.call().await.body == long.as_bytes());

    let mut stream = TcpStream::connect(("127.0.0.1", worker.port))
        .await
        .unwrap();
    let endless = body(65);
    let head = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: localhost\r\n{pass}Content-Length: {}\r\n\r\n",
        endless.len()
    );
    // It may stop reading before all of it is sent.
    let _ = stream.write_all((head + &endless).as_bytes()).await;
    let reply = read_rest(&mut stream).await;
    assert!(!reply.contains("200 OK"), "{reply}");
    assert!(!provider.was_called());
}

#[tokio::test]
async fn requests_that_must_not_use_the_key_are_refused() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let refusing = Machine::refusing("this group may not use small").await;
    let model = r#"{"model":"small"}"#;
    let pass = format!("x-api-key: {PASS}\r\n");

    for (machine, path, headers, body, expected) in [
        (&control_plane, "/v1/keys", pass.as_str(), model, "404"),
        (&control_plane, "/v1/messages/../keys", &pass, model, "404"),
        (
            &control_plane,
            "/v1/messages?model=big",
            &pass,
            model,
            "404",
        ),
        (&control_plane, "/v1/messages", "", model, "401"),
        (&control_plane, "/v1/messages", &pass, "{}", "400"),
        (
            &refusing,
            "/v1/messages",
            &pass,
            model,
            "this group may not use small",
        ),
    ] {
        let mut reply = machine.post(path, headers, body).await;
        let reply = read_rest(&mut reply).await;
        assert!(reply.contains(expected), "{path}: {reply}");
    }

    assert!(!provider.was_called());
}

#[tokio::test]
async fn the_server_may_restart_during_a_reply() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let mut reply = control_plane.message().await;
    let mut call = provider.call().await;
    call.begin().await;

    control_plane.server.abort();
    std::fs::remove_file(control_plane.folder.path().join("server")).unwrap();

    let mut refused = control_plane.message().await;
    assert!(read_rest(&mut refused).await.contains("503"));
    call.event("data: one\n").await;
    call.end().await;
    let reply = read_rest(&mut reply).await;
    assert!(reply.contains("data: one\n"), "{reply}");
    assert!(reply.ends_with("0\r\n\r\n"), "{reply}");
}

#[tokio::test]
async fn it_finishes_a_reply_before_it_stops() {
    let mut provider = PretendProvider::start().await;
    let mut control_plane = Machine::control_plane(&provider.address).await;
    let mut reply = control_plane.message().await;
    let mut call = provider.call().await;
    call.begin().await;
    read_until(&mut reply, "\r\n").await;

    let id = control_plane.process.id().unwrap().to_string();
    let stopped = Process::new("kill").args(["-TERM", &id]).status().await;
    assert!(stopped.unwrap().success());
    call.event("data: one\n").await;
    call.end().await;

    let reply = read_rest(&mut reply).await;
    assert!(reply.ends_with("0\r\n\r\n"), "{reply}");
    let status = timeout(TOO_LONG, control_plane.process.wait()).await;
    assert!(status.expect("it did not stop").unwrap().success());
}

#[tokio::test]
async fn a_second_proxy_leaves_the_first_one_alone() {
    let machine = Machine::refusing("").await;

    let second = proxy(machine.folder.path()).wait_with_output();

    let second = timeout(TOO_LONG, second).await.unwrap().unwrap();
    assert!(!second.status.success());
    let status = machine.command(Command::Status).await;
    assert!(matches!(status, Reply::Status { port, .. } if port == machine.port));
}

#[tokio::test]
async fn it_lists_a_providers_models() {
    let mut provider = PretendProvider::start().await;
    let machine = Machine::refusing("").await;
    let account = Provider {
        address: provider.address.clone(),
        key: KEY.to_owned(),
    };

    let list = async {
        let mut call = provider.call().await;
        assert!(call.head.starts_with("get /api/v1/models http/1.1"));
        let list = r#"{"data":[{"id":"a","name":"A","context_length":9},{"id":"b","display_name":"B"},{"id":"c"}]}"#;
        call.reply("200 OK", list).await;
    };
    let (reply, ()) = tokio::join!(machine.command(Command::ListModels(account.clone())), list);
    let models = [("a", "A", Some(9)), ("b", "B", None), ("c", "c", None)];
    let models = models.map(|(model, name, context_tokens)| OfferedModel {
        model: ModelId::new(model),
        name: name.to_owned(),
        context_tokens,
        input_price: None,
        output_price: None,
        can_use_tools: None,
        efforts: Vec::new(),
        is_unconfirmed: false,
    });
    assert_eq!(reply, Reply::Models(models.into()));

    // A redirect could lead the key to another site.
    let elsewhere = PretendProvider::start().await;
    let redirect = async {
        let mut call = provider.call().await;
        call.send(&format!(
            "HTTP/1.1 302 Found\r\nLocation: {}/models\r\nContent-Length: 0\r\n\r\n",
            elsewhere.address
        ))
        .await;
    };
    let (reply, ()) = tokio::join!(machine.command(Command::ListModels(account)), redirect);
    let reason = "the provider answered with status 302".to_owned();
    assert_eq!(reply, Reply::Failed { reason });
}

const MODELS: &str = r#"{"data":[{"id":"small"}]}"#;

/// Checks a key with a provider that gives these replies, one after another.
async fn checked(replies: &[(&str, &str)]) -> KeyCheck {
    let mut provider = PretendProvider::start().await;
    let machine = Machine::refusing("").await;
    let account = Provider {
        address: provider.address.clone(),
        key: KEY.to_owned(),
    };
    let answers = async {
        for (count, (status, body)) in replies.iter().enumerate() {
            let mut call = provider.call().await;
            assert!(call.head.starts_with("get /api/v1/models http/1.1"));
            assert_eq!(call.head.contains(KEY), count == 0);
            call.reply(status, body).await;
        }
    };
    let check = machine.command(Command::CheckKey(account));
    let (reply, ()) = timeout(TOO_LONG, async { tokio::join!(check, answers) })
        .await
        .unwrap();

    assert!(!provider.was_called());
    assert!(!format!("{reply:?}").contains("made-up"));
    match reply {
        Reply::KeyChecked(check) => check,
        reply => panic!("{reply:?}"),
    }
}

#[tokio::test]
async fn a_key_works_if_the_provider_refuses_another() {
    for refusal in ["400 Bad Request", "401 Unauthorized", "403 Forbidden"] {
        let check = checked(&[("200 OK", MODELS), (refusal, "{}")]).await;

        assert_eq!(check, KeyCheck::Works, "{refusal}");
    }
}

#[tokio::test]
async fn a_key_that_the_provider_refuses_does_not_work() {
    let repeats_the_key = format!("Incorrect API key provided: {KEY}");
    for refusal in ["400 Bad Request", "401 Unauthorized"] {
        let check = checked(&[(refusal, &repeats_the_key)]).await;

        assert!(matches!(check, KeyCheck::Refused { .. }), "{refusal}");
    }
}

#[tokio::test]
async fn a_key_that_cannot_be_checked_is_not_called_good_or_bad() {
    for (replies, reason) in [
        (&[("200 OK", MODELS), ("200 OK", MODELS)][..], "any key"),
        (
            &[("200 OK", MODELS), ("429 Too Many Requests", "")],
            "as expected",
        ),
        (&[("200 OK", "<html></html>")], "such as /v1"),
        (&[("400 Bad Request", "sent to HTTPS port")], "status 400"),
        (&[("404 Not Found", "")], "such as /v1"),
        (&[("403 Forbidden", "")], "allowed to do"),
        (&[("429 Too Many Requests", "")], "later"),
        (&[("500 Internal Server Error", "")], "status 500"),
    ] {
        let KeyCheck::Unknown { reason: said } = checked(replies).await else {
            panic!("{reason}");
        };

        assert!(said.contains(reason), "{said}");
    }
}

#[tokio::test]
async fn a_blank_key_is_refused_without_asking() {
    let mut provider = PretendProvider::start().await;
    let machine = Machine::refusing("").await;
    for key in ["", "  "] {
        let account = Provider {
            address: provider.address.clone(),
            key: key.to_owned(),
        };

        let reply = machine.command(Command::CheckKey(account)).await;

        assert!(
            matches!(reply, Reply::KeyChecked(KeyCheck::Refused { .. })),
            "{reply:?}"
        );
    }

    assert!(!provider.was_called());
}

#[tokio::test]
async fn a_key_is_not_called_bad_when_the_second_request_breaks() {
    let mut provider = PretendProvider::start().await;
    let machine = Machine::refusing("").await;
    let account = Provider {
        address: provider.address.clone(),
        key: KEY.to_owned(),
    };
    let answers = async {
        provider.call().await.reply("200 OK", MODELS).await;
        drop(provider.call().await);
    };

    let (reply, ()) = tokio::join!(machine.command(Command::CheckKey(account)), answers);

    assert!(
        matches!(reply, Reply::KeyChecked(KeyCheck::Unknown { .. })),
        "{reply:?}"
    );
}

#[tokio::test]
async fn a_reply_without_an_end_is_not_kept() {
    let mut provider = PretendProvider::start().await;
    let machine = Machine::refusing("").await;
    let account = Provider {
        address: provider.address.clone(),
        key: KEY.to_owned(),
    };
    let endless = async {
        let mut call = provider.call().await;
        call.begin().await;
        let part = format!("{:x}\r\n{}\r\n", 1 << 20, " ".repeat(1 << 20));
        while call.stream.write_all(part.as_bytes()).await.is_ok() {}
    };

    let check = machine.command(Command::CheckKey(account));
    let both = async { tokio::join!(check, endless) };
    let (reply, ()) = timeout(TOO_LONG, both).await.unwrap();

    let Reply::Failed { reason } = reply else {
        panic!("{reply:?}");
    };
    assert!(reason.contains("too long"), "{reason}");
}

#[tokio::test]
async fn an_address_that_does_not_answer_or_holds_a_key_is_named() {
    let machine = Machine::refusing("").await;
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let place = closed.local_addr().unwrap();
    drop(closed);
    let mut provider = PretendProvider::start().await;
    let host = provider.address.strip_prefix("http://").unwrap();
    for (address, reason) in [
        (format!("http://{place}/v1"), "could not reach"),
        (format!("http://{KEY}@{host}"), "not valid"),
        (format!("http://user:{KEY}@{host}"), "not valid"),
        (format!("http://{host}?key={KEY}"), "not valid"),
        (format!("http://{host}#{KEY}"), "not valid"),
        (KEY.to_owned(), "not valid"),
    ] {
        let account = Provider {
            address,
            key: KEY.to_owned(),
        };
        assert!(!format!("{account:?}").contains(KEY));

        let reply = machine.command(Command::CheckKey(account)).await;

        let Reply::Failed { reason: said } = reply else {
            panic!("{reason}");
        };
        assert!(said.contains(reason) && !said.contains(KEY), "{said}");
    }

    assert!(!provider.was_called());
}

const PRICED: (&str, &str) = (
    "200 OK",
    r#"{"data":[{"id":"small","pricing":{
    "prompt":"0.000001","completion":"0.00001","input_cache_read":"0.0000001"}}]}"#,
);

/// What the proxy says about a key, while the provider answers with this list.
async fn key_state(
    machine: &Machine,
    provider: &mut PretendProvider,
    (account, key): (AccountId, &str),
    (status, list): (&str, &str),
) -> KeyState {
    let read = machine.command(Command::ReadKey {
        account,
        provider: Provider {
            address: provider.address.clone(),
            key: key.to_owned(),
        },
    });
    let answer = async { provider.call().await.reply(status, list).await };
    let (reply, ()) = timeout(TOO_LONG, async { tokio::join!(read, answer) })
        .await
        .unwrap();

    match reply {
        Reply::Key(state) => state,
        reply => panic!("{reply:?}"),
    }
}

fn used(state: &KeyState) -> Option<u64> {
    match state.spending {
        Some(Spending::ThroughRuntime { used, .. }) => Some(used),
        _ => None,
    }
}

#[tokio::test]
async fn what_an_account_spent_is_added_up_and_survives_a_restart() {
    let mut provider = PretendProvider::start().await;
    let mut control_plane = Machine::control_plane(&provider.address).await;
    let own = (control_plane.account, KEY);
    let state = key_state(&control_plane, &mut provider, own, PRICED).await;
    assert_eq!((state.works, used(&state)), (None, Some(0)));

    let worker = Machine::worker(&control_plane).await;
    let mut reply = worker.message().await;
    let mut call = provider.call().await;
    assert!(!call.head.contains("accept-encoding"));
    call.begin().await;
    call.event(r#"data: {"message":{"model":"small-1","usage":{"input_tokens":10,"#)
        .await;
    call.event("\"cache_read_input_tokens\":1000,\"output_tokens\":1}}}\n\n")
        .await;
    call.event("data: {\"usage\":{\"output_tokens\":20}}\n\n")
        .await;
    call.end().await;
    assert!(read_rest(&mut reply).await.contains("small-1"));

    let mut reply = control_plane.message().await;
    let body = "{\n\"model\":\"small\",\n\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":1}}";
    provider.call().await.reply("200 OK", body).await;
    assert!(read_rest(&mut reply).await.ends_with(body));

    let mut reply = control_plane.message().await;
    let body = r#"{"model":"unlisted","usage":{"prompt_tokens":5,"cost":0.002}}"#;
    provider.call().await.reply("200 OK", body).await;
    read_rest(&mut reply).await;

    let expected = (10 + 100 + 200) + (5 + 10) + 2000;
    let state = key_state(&control_plane, &mut provider, own, PRICED).await;
    assert_eq!((state.works, used(&state)), (Some(true), Some(expected)));

    control_plane.restart().await;
    let state = key_state(&control_plane, &mut provider, own, PRICED).await;
    assert_eq!((state.works, used(&state)), (None, Some(expected)));

    let other = (AccountId::generate(), KEY);
    let state = key_state(&control_plane, &mut provider, other, PRICED).await;
    assert_eq!(used(&state), Some(0));
}

#[tokio::test]
async fn a_reply_that_is_cut_off_is_counted_as_far_as_it_came() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let mut reply = control_plane.message().await;
    let mut call = provider.call().await;
    call.begin().await;
    call.event("data: {\"message\":{\"model\":\"small\",\"usage\":{\"input_tokens\":7}}}\n")
        .await;
    read_until(&mut reply, "input_tokens").await;
    drop(call);
    read_rest(&mut reply).await;

    let own = (control_plane.account, KEY);
    let state = key_state(&control_plane, &mut provider, own, PRICED).await;

    assert_eq!(used(&state), Some(7));
}

#[tokio::test]
async fn a_key_that_was_refused_is_reported_until_it_is_replaced() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let account = control_plane.account;
    for (status, works) in [
        ("200 OK", Some(true)),
        ("429 Too Many Requests", Some(true)),
        ("401 Unauthorized", Some(false)),
        ("500 Internal Server Error", Some(false)),
    ] {
        let mut reply = control_plane.message().await;
        provider.call().await.reply(status, "{}").await;
        read_rest(&mut reply).await;

        let state = key_state(
            &control_plane,
            &mut provider,
            (account, KEY),
            ("200 OK", MODELS),
        )
        .await;
        assert_eq!(state.works, works, "{status}");
        assert_eq!(state.spending, None, "the list has no prices");
    }

    let replaced = (account, "sk-another-made-up");
    let state = key_state(&control_plane, &mut provider, replaced, ("200 OK", MODELS)).await;
    assert_eq!(state.works, None);
}

#[tokio::test]
async fn costs_stay_known_when_the_provider_shows_no_prices() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    for body in [
        r#"{"model":"small","usage":{"prompt_tokens":5,"cost":0.002}}"#,
        r#"{"model":"small","usage":{"prompt_tokens":5,"completion_tokens":1}}"#,
    ] {
        let mut reply = control_plane.message().await;
        provider.call().await.reply("200 OK", body).await;
        read_rest(&mut reply).await;
    }

    let own = (control_plane.account, KEY);
    let busy = ("500 Internal Server Error", "{}");
    let state = key_state(&control_plane, &mut provider, own, busy).await;
    assert_eq!((state.works, used(&state)), (Some(true), Some(2000)));

    let refused = ("401 Unauthorized", "{}");
    let state = key_state(&control_plane, &mut provider, own, refused).await;
    assert_eq!((state.works, used(&state)), (Some(false), Some(2000)));
}

#[tokio::test]
async fn requests_whose_cost_is_not_known_do_not_count_as_free() {
    let mut provider = PretendProvider::start().await;
    let control_plane = Machine::control_plane(&provider.address).await;
    let mut reply = control_plane.message().await;
    let body = r#"{"model":"unlisted","usage":{"prompt_tokens":5,"completion_tokens":1}}"#;
    provider.call().await.reply("200 OK", body).await;
    read_rest(&mut reply).await;

    let own = (control_plane.account, KEY);
    let others_have_prices = (
        "200 OK",
        r#"{"data":[{"id":"large","pricing":{"prompt":"0.000001","completion":"0.00001"}}]}"#,
    );
    let state = key_state(&control_plane, &mut provider, own, others_have_prices).await;

    assert_eq!((state.works, state.spending), (Some(true), None));
}

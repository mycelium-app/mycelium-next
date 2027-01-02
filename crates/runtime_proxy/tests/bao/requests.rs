use runtime_protocol::bao::Action;
use runtime_proxy::messages::{
    Caller,
    bao::{Answer, Operation, Request},
    git::Ended,
};
use serde_json::{Value, json};

use crate::support::{BAO, BAO_TOKEN, COLOUR, Machine, OpenBao, PASS};

const HARVEST: &str = "secret/data/harvest";

#[tokio::test]
async fn the_token_is_added_and_the_agents_own_is_removed() {
    let bao = OpenBao::start().await;
    let mut machine = Machine::control_plane(&bao).await;
    let request = machine
        .client()
        .get(format!("{BAO}/v1/{HARVEST}?version=1"))
        .header("X-Vault-Token", "s.of-the-agent")
        .header("Authorization", "Bearer s.of-the-agent")
        .header("X-Vault-Request", "true")
        .header("Cookie", "a=b");
    let answer: Value = request.send().await.unwrap().json().await.unwrap();

    assert_eq!(answer["data"]["data"]["colour"], COLOUR);
    let calls = bao.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].line(), format!("GET /v1/{HARVEST}?version=1"));
    assert_eq!(calls[0].token(), Some(BAO_TOKEN));
    assert_eq!(calls[0].headers["x-vault-request"], "true");
    assert!(!format!("{:?}", calls[0]).contains("of-the-agent"));
    assert!(!calls[0].headers.contains_key("cookie"));
    let question = machine.asked().remove(0);
    assert_eq!(question.caller, Caller::Pass(PASS.to_owned()));
    assert_eq!(question.server, BAO);
    assert_eq!(question.path, HARVEST);
    let read = Request::Use {
        operation: Operation::Read,
        action: Some(Action::Read),
    };
    assert_eq!(question.request, read);
    assert_eq!(machine.ended.recv().await, Some(Ended::Succeeded));
}

#[tokio::test]
async fn a_worker_passes_a_write_on_and_holds_no_token() {
    let bao = OpenBao::start().await;
    let control_plane = Machine::control_plane(&bao).await;
    let worker = Machine::worker(&bao, &control_plane).await;
    let body = json!({ "data": { "colour": COLOUR } }).to_string();
    let (status, answer) = worker.ask("PUT", HARVEST, &body).await;

    assert_eq!(status, 200, "{answer}");
    let calls = bao.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (calls[0].body.as_str(), calls[0].token()),
        (&*body, Some(BAO_TOKEN))
    );
    assert_eq!(worker.asked()[0].number, None);
    assert_eq!(control_plane.asked()[0].number.as_deref(), Some("7"));
    for output in [worker.output().await, control_plane.output().await] {
        assert_eq!(output, "");
    }
}

#[tokio::test]
async fn nothing_is_sent_or_asked_for_what_is_never_passed_on() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    for (method, path) in [
        ("POST", "auth/token/create"),
        ("POST", "auth/userpass/login/sam"),
        ("GET", "sys/policies/acl/root"),
        ("GET", "secret%2Fdata/harvest"),
        ("GET", "secret//harvest"),
    ] {
        let (status, answer) = machine.ask(method, path, "").await;

        assert_eq!(status, 403, "{method} {path}");
        let reason = answer["errors"][0].as_str().unwrap();
        assert!(reason.starts_with("Runtime does not pass on"), "{reason}");
    }

    for header in [
        "X-Vault-Wrap-TTL",
        "X-Vault-Namespace",
        "X-HTTP-Method-Override",
    ] {
        let request = machine
            .client()
            .get(format!("{BAO}/v1/{HARVEST}"))
            .header(header, "60");

        assert_eq!(request.send().await.unwrap().status(), 403, "{header}");
    }

    let (status, _) = machine.ask("GET", HARVEST, "{}").await;
    assert_eq!(status, 400);
    assert!(machine.asked().is_empty());
    assert!(bao.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn nothing_is_sent_after_a_refusal() {
    let bao = OpenBao::start().await;
    let machine = Machine::deciding(&bao, |_| Answer::Refuse {
        reason: "A person said no".to_owned(),
    })
    .await;
    let (status, answer) = machine.ask("DELETE", HARVEST, "").await;

    assert_eq!(
        (status, answer),
        (403, json!({ "errors": ["A person said no"] }))
    );
    assert!(bao.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_with_a_token_in_it_is_withheld() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let path = "database/creds/harbour";
    let line = format!("GET /v1/{path}");
    for body in [
        json!({ "auth": { "client_token": "s.another" } }).to_string(),
        json!({ "data": null, "wrap_info": { "token": "s.another" } }).to_string(),
        json!({ "access_token": "s.another", "token_type": "Bearer" }).to_string(),
        json!({ "Wrap_Info": { "token": "s.another" } }).to_string(),
        r#"{ "auth": { "client_token": "s.another" }, "auth": null }"#.to_owned(),
        json!({ "data": { "mine": BAO_TOKEN } }).to_string(),
        format!("plain {BAO_TOKEN} s.another"),
        r#"{ "data": "s.another""#.to_owned(),
    ] {
        bao.say(&line, 200, &[], &body);
        let (status, answer) = machine.ask("GET", path, "").await;

        assert_eq!(status, 403, "{answer}");
        let answer = answer.to_string();
        assert!(!answer.contains("s.another") && !answer.contains(BAO_TOKEN));
    }

    bao.say(&line, 200, &[("content-encoding", "gzip")], "s.another");
    assert_eq!(machine.ask("GET", path, "").await.0, 403);
    bao.say(
        &line,
        400,
        &[],
        &format!("{{\"errors\":[\"{BAO_TOKEN}\"]}}"),
    );
    assert_eq!(machine.ask("GET", path, "").await, (400, json!("")));
    bao.say(
        &line,
        200,
        &[("content-type", "application/pem-file")],
        "made-up",
    );
    assert_eq!(machine.ask("GET", path, "").await, (200, json!("made-up")));
}

#[tokio::test]
async fn a_token_says_what_it_is_without_itself() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let (status, answer) = machine.ask("GET", "auth/token/lookup-self", "").await;

    assert_eq!(status, 200);
    assert_eq!(answer["data"]["policies"], json!(["default", "harvest"]));
    assert!(answer["data"].get("id").is_none());
    assert!(answer["data"].get("accessor").is_none());
    assert_eq!(machine.asked()[0].request, Request::LookUpToken);
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let bao = OpenBao::start().await;
    let mut machine = Machine::control_plane(&bao).await;
    for to in [
        "https://other.example.com/v1/secret/data/harvest",
        "/v1/secret/data/other",
    ] {
        let line = format!("GET /v1/{HARVEST}");
        bao.say(&line, 307, &[("location", to)], "");
        let (status, answer) = machine.ask("GET", HARVEST, "").await;

        assert_eq!(status, 424);
        assert!(!answer.to_string().contains(to), "{answer}");
        assert_eq!(
            machine.ended.recv().await,
            Some(Ended::Refused { status: 307 })
        );
    }

    assert_eq!(bao.calls.lock().unwrap().len(), 2);
}

/// `bao` sends a request again after a 412, a 429 and a 5xx.
#[tokio::test]
async fn bao_gets_no_answer_that_makes_it_write_again() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    for status in [412, 429, 500, 502, 503] {
        let body = json!({ "errors": ["it is sealed"] }).to_string();
        bao.say(&format!("PUT /v1/{HARVEST}"), status, &[], &body);
        let (told, answer) = machine.ask("PUT", HARVEST, "{}").await;

        assert_eq!(told, 424);
        let reason = answer["errors"][0].as_str().unwrap();
        let expected = format!("OpenBao answered with status {status}. it is sealed");
        assert_eq!(reason, expected);
    }

    assert_eq!(bao.calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn only_openbao_of_the_network_gets_a_tunnel() {
    let bao = OpenBao::start().await;
    let machine = Machine::control_plane(&bao).await;
    let other = machine
        .client()
        .get("https://other.example.com/v1/secret/data/a");
    assert!(other.send().await.is_err());
    let as_git = machine
        .client_named("chat")
        .get(format!("{BAO}/v1/secret/data/a"));
    assert!(as_git.send().await.is_err());

    assert!(machine.asked().is_empty());
    assert!(bao.calls.lock().unwrap().is_empty());
}

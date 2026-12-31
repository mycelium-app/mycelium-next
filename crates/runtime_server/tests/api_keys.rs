#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process,
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread,
};

use runtime_protocol::{
    account::{AccountModels, ChoiceState, MonthSpending, Spending},
    command::{Command, CommandError, ErrorReason, Reply, SecretChange},
    id::{AccountId, ChatId, HarnessId, ModelId, RouteId},
    log::Event,
    mcp::Secret,
    release_version,
    settings::{
        Account, AccountKind, ApiFormat, Group, Role, Route, RouteChoice, RouteStep, SettingId,
    },
};
use runtime_server::proxy::Proxy;
use serde_json::{Value, json};
use tokio::io::AsyncBufReadExt;

use crate::server::{
    Client, Folders, Server,
    agent::agent,
    network::{
        WITHIN, change, create_network, finished_turns, join, machine_settings, no_group, prompt,
        reason, settings, wait_until,
    },
    policy::{isolated, limit_throwaway_chats},
};

const KEY: &str = "sk-0123456789-made-up";
/// How the head of a request for the models of a provider begins, in lower case.
const ASKS_FOR_MODELS: &str = "get /api/v1/models ";

/// Shows the test what it was given, and works until it is stopped.
const SHOWS_ITS_PROVIDER: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '%s' "$MYCELIUM_RUNTIME_KEY" > "$HOME/pass"
      printf '%s' "$CODEX_CONFIG" > "$HOME/config"
      say "ready" ;;
    *'"session/cancel"'*)
      state '"idle","stopReason":"cancelled"'"#;

/// Asks its provider itself and says the status of the reply.
const ASKS_ITS_PROVIDER: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      address=${CODEX_CONFIG#*'"base_url":"'}
      address=${address%%'"'*}
      say "$(/usr/bin/curl -s -o /dev/null --max-time 60 -w '%{http_code}' \
        -H "Authorization: Bearer $MYCELIUM_RUNTIME_KEY" -H 'content-type: application/json' \
        -d '{"model":"large","input":"Hello"}' "$address/responses");"
      state '"idle","stopReason":"end_turn"'"#;

/// Folders of a server whose agent takes a provider as Codex does.
fn folders() -> Folders {
    let folders = Folders::with_proxy();
    folders.install("codex-acp", &agent(SHOWS_ITS_PROVIDER));
    folders
}

/// A provider that shows its models to [`KEY`] alone. It answers every other
/// request, and gives the test what it was sent.
fn provider() -> (String, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let (sender, requests) = channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let request = read_request(&mut stream);
            stream.write_all(reply_to(&request).as_bytes()).unwrap();
            if request.starts_with(ASKS_FOR_MODELS) {
                continue;
            }

            if sender.send(request).is_err() {
                return;
            }
        }
    });
    (address, requests)
}

/// What a provider that shows its models to [`KEY`] alone answers to a request.
fn reply_to(request: &str) -> String {
    let asks_for_models = request.starts_with(ASKS_FOR_MODELS);
    let (status, answer) = match (asks_for_models, request.contains(KEY)) {
        (true, true) => (
            "200 OK",
            r#"{"data":[{"id":"large","pricing":{"prompt":"0.000001","completion":"0.00001"}}]}"#,
        ),
        (true, false) => ("401 Unauthorized", "{}"),
        (false, _) => (
            "200 OK",
            r#"{"id":"made-up-reply","model":"large","usage":{"prompt_tokens":100,"completion_tokens":10}}"#,
        ),
    };
    format!(
        "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
        answer.len()
    )
}

/// A provider that sends only a part of its reply to the first request for a
/// model, tells the test, and sends the rest when the test releases it.
fn holding_provider() -> (String, Receiver<()>, Sender<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let (holding, held) = channel();
    let (release, released) = channel();
    let first = Arc::new(Mutex::new(Some((holding, released))));
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let first = first.clone();
            thread::spawn(move || {
                let request = read_request(&mut stream);
                let reply = reply_to(&request);
                let asks_model = request.starts_with("post ");
                let hold = asks_model.then(|| first.lock().unwrap().take());
                let Some((holding, released)) = hold.flatten() else {
                    stream.write_all(reply.as_bytes()).unwrap();
                    return;
                };
                let (start, rest) = reply.split_at(reply.len() - 40);
                stream.write_all(start.as_bytes()).unwrap();
                holding.send(()).unwrap();
                released.recv().unwrap();
                stream.write_all(rest.as_bytes()).unwrap();
            });
        }
    });
    (address, held, release)
}

fn read_request(stream: &mut TcpStream) -> String {
    let mut request = Vec::new();
    loop {
        let mut some = [0; 4096];
        let count = stream.read(&mut some).unwrap();
        assert_ne!(count, 0, "the request was cut off");
        request.extend_from_slice(&some[..count]);
        let text = String::from_utf8_lossy(&request).to_lowercase();
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            continue;
        };
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "));
        let length: usize = length.map_or(0, |length| length.parse().unwrap());
        if body.len() == length {
            return text;
        }
    }
}

fn api_account(address: &str) -> Account {
    Account {
        name: "Provider".to_owned(),
        kind: AccountKind::ApiKey {
            address: address.to_owned(),
            formats: BTreeSet::from([ApiFormat::OpenaiResponses]),
        },
        monthly_limit: None,
    }
}

/// Gives No Group a route to an account of this provider, without its key.
fn account_at(client: &mut Client, address: &str) -> AccountId {
    let account = AccountId::generate();
    change(client, SettingId::Account(account), &api_account(address)).unwrap();
    route_to(client, account, "codex", "Everyday");
    account
}

fn route_to(client: &mut Client, account: AccountId, harness: &str, name: &str) -> RouteId {
    let route = Route {
        name: name.to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness: HarnessId::new(harness),
                model: ModelId::new("large"),
                account,
                effort: None,
            }],
        }],
    };
    let id = RouteId::generate();
    change(client, SettingId::Route(id), &route).unwrap();
    let mut group = no_group(client);
    group.routes.insert(id);
    group.default_route = Some(id);
    change(client, SettingId::Group(None), &group).unwrap();
    id
}

/// An account with a key at the same provider, for when the first one of the route cannot
/// be used.
fn add_spare(client: &mut Client, address: &str) -> AccountId {
    let spare = AccountId::generate();
    change(client, SettingId::Account(spare), &api_account(address)).unwrap();
    let id = SettingId::Route(no_group(client).default_route.unwrap());
    let all = settings(client);
    let (_, route) = all.iter().find(|(it, _)| *it == id).unwrap();
    let mut route: Route = route.read().unwrap();
    let mut next = route.steps[0].clone();
    next.choices[0].account = spare;
    route.steps.push(next);
    change(client, id, &route).unwrap();
    client.ask(set_key(spare, Some(KEY))).unwrap();
    spare
}

/// The accounts that a new chat on the route starts its agent with.
fn runs_on(client: &mut Client) -> Vec<AccountId> {
    let chat = client.start_chat_on_route();
    prompt(client, chat, "work");
    let transcript = client.follow_until(chat, |it| it.spoken() == "ready");
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => starting.account,
        _ => None,
    })
}

fn set_key(account: AccountId, key: Option<&str>) -> Command {
    Command::SetSecret(SecretChange::Account {
        account,
        key: key.map(Secret::new),
    })
}

/// Returns once the server has the proxy that it wants and the provider at
/// `address` took [`KEY`].
fn check_through_proxy(client: &mut Client, address: &str) {
    let kind = api_account(address).kind;
    let key = Secret::new(KEY);
    let checked = client.ask(Command::CheckAccount { kind, key });
    assert_eq!(checked, Ok(Reply::Done));
}

/// Puts a copy in place of what is there. Another program writes it, because a file that
/// a parallel test inherits open cannot be run.
fn copy_program(program: &Path, to: &Path) {
    let copied = process::Command::new("cp")
        .arg("--remove-destination")
        .args([program, to])
        .status()
        .unwrap();
    assert!(copied.success());
}

/// What an agent was given, for the test to use in its place.
struct Provided {
    pass: String,
    port: u16,
}

impl Provided {
    fn to(client: &mut Client, chat: ChatId, folders: &Folders) -> Self {
        prompt(client, chat, "work");
        client.follow_until(chat, |it| it.spoken() == "ready");
        let read = |name| fs::read_to_string(folders.home().join(name)).unwrap();
        let config: Value = serde_json::from_str(&read("config")).unwrap();
        let address = config["model_providers"]["runtime"]["base_url"].as_str();
        let port = address
            .unwrap()
            .trim_start_matches("http://127.0.0.1:")
            .trim_end_matches("/v1");
        Self {
            pass: read("pass"),
            port: port.parse().unwrap(),
        }
    }

    /// The status and body of the reply to a request for `model`.
    fn ask(&self, model: &str) -> (u16, String) {
        let body = json!({ "model": model, "input": "Hello" }).to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(WITHIN)).unwrap();
        write!(
            stream,
            "POST /v1/responses HTTP/1.1\r\nhost: 127.0.0.1\r\nauthorization: Bearer {}\r\n\
             connection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            self.pass,
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        let status = head.split(' ').nth(1).unwrap().parse().unwrap();
        (status, body.to_owned())
    }
}

fn is_answered(reply: &(u16, String)) -> bool {
    reply.0 == 200 && reply.1.contains("made-up-reply")
}

fn is_refused(reply: &(u16, String), because: &str) -> bool {
    reply.0 != 200 && reply.1.contains(because)
}

fn holds(folder: &Path, text: &str) -> bool {
    fs::read_dir(folder).unwrap().any(|entry| {
        let entry = entry.unwrap();
        let kind = entry.file_type().unwrap();
        if kind.is_dir() {
            return holds(&entry.path(), text);
        }

        let content = if kind.is_file() {
            fs::read(entry.path()).unwrap_or_default()
        } else {
            Vec::new()
        };
        String::from_utf8_lossy(&content).contains(text)
    })
}

#[test]
fn an_agent_uses_an_api_key_that_it_does_not_have() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, requests) = provider();
    let account = account_at(&mut client, &address);
    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);
    let reply = agent.ask("large");
    assert!(is_refused(&reply, "no API key"), "{reply:?}");

    client.ask(set_key(account, Some(KEY))).unwrap();
    let reply = agent.ask("large");
    assert!(is_answered(&reply), "{reply:?}");
    let request = requests.recv_timeout(WITHIN).unwrap();
    assert!(request.starts_with("post /api/v1/responses "), "{request}");
    assert!(request.contains(&format!("authorization: bearer {KEY}")));
    assert!(!request.contains(&agent.pass));
    assert_ne!(agent.pass, KEY);

    let reply = agent.ask("huge");
    assert!(reply.0 != 200, "no route has this model: {reply:?}");
    let made_up = Provided {
        pass: format!("{chat}.0123456789"),
        port: agent.port,
    };
    let reply = made_up.ask("large");
    assert!(is_refused(&reply, "may not use"), "{reply:?}");

    client.ask(set_key(account, None)).unwrap();
    let reply = agent.ask("large");
    assert!(is_refused(&reply, "no API key"), "{reply:?}");
    assert!(requests.try_recv().is_err(), "a refused request was sent");
}

#[test]
fn an_agent_keeps_its_provider_when_the_server_and_the_proxy_start_again() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);
    let proxies = folders.proxies();
    assert_eq!(proxies.len(), 1);

    drop(client);
    server.kill();
    assert_eq!(folders.proxies(), proxies, "the proxy outlives its server");
    let server = Server::start(&folders);
    wait_until(|| agent.ask("large"), is_answered);
    check_through_proxy(&mut server.connect(), &address);
    assert_eq!(folders.proxies(), proxies);

    server.kill();
    folders.kill_proxies();
    let _server = Server::start(&folders);
    let has_proxy = |proxies: &Vec<u32>| !proxies.is_empty();
    wait_until(|| folders.proxies(), has_proxy);
    wait_until(
        || TcpStream::connect(("127.0.0.1", agent.port)).is_ok(),
        |is_open| *is_open,
    );
    wait_until(|| agent.ask("large"), is_answered);
}

#[test]
fn a_proxy_from_another_file_is_replaced_once_and_finishes_its_reply() {
    let mut folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, held, release) = holding_provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);
    let old = folders.proxies();
    assert_eq!(old.len(), 1);

    thread::scope(|scope| {
        let waiting = scope.spawn(|| agent.ask("large"));
        held.recv_timeout(WITHIN).unwrap();
        drop(client);
        server.kill();
        let other = folders.home().join("other");
        fs::create_dir(&other).unwrap();
        let other = other.join("runtime_proxy");
        copy_program(folders.proxy(), &other);
        folders.set_proxy(other);
        let server = Server::start(&folders);
        let mut client = server.connect();
        client.wait_at_most(WITHIN);

        check_through_proxy(&mut client, &address);

        let both = wait_until(|| folders.proxies(), |proxies| proxies.len() == 2);
        assert!(both.contains(&old[0]));
        wait_until(|| agent.ask("large"), is_answered);

        release.send(()).unwrap();
        let reply = waiting.join().unwrap();
        assert!(is_answered(&reply), "{reply:?}");
        assert!(reply.1.contains(r#""completion_tokens":10}}"#), "{reply:?}");
        let new = wait_until(|| folders.proxies(), |proxies| proxies.len() == 1);
        assert_ne!(new, old);
        check_through_proxy(&mut client, &address);
        assert_eq!(folders.proxies(), new);
    });
}

#[test]
fn a_proxy_whose_program_was_replaced_in_its_place_is_replaced_too() {
    let mut folders = Folders::with_proxy();
    let built = folders.proxy().to_owned();
    let program = folders.home().join("bin/runtime_proxy");
    copy_program(&built, &program);
    folders.set_proxy(program.clone());
    let (address, _requests) = provider();
    let server = Server::start(&folders);
    check_through_proxy(&mut server.connect(), &address);
    let old = folders.proxies();
    assert_eq!(old.len(), 1);

    server.kill();
    copy_program(&built, &program);
    let server = Server::start(&folders);
    check_through_proxy(&mut server.connect(), &address);

    let left = wait_until(|| folders.proxies(), |proxies| proxies.len() == 1);
    assert_ne!(left, old);
}

#[test]
fn a_proxy_whose_file_cannot_be_compared_is_replaced_if_its_version_differs() {
    let folders = Folders::with_proxy();
    let folder = tempfile::tempdir().unwrap();
    let at = |name| folder.path().join(name);
    let of_version = |version| {
        let missing = "/nowhere/runtime_proxy".into();
        Proxy::new(missing, folder.path().to_owned(), at("spending"), version)
    };
    let running = tokio::runtime::Runtime::new().unwrap();
    running.block_on(async {
        let mut old = tokio::process::Command::new(folders.proxy())
            .arg("--server")
            .arg(at("proxy-questions.sock"))
            .arg("--listen")
            .arg(at("proxy.sock"))
            .arg("--spending")
            .arg(at("spending"))
            .stdout(process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut port = String::new();
        let mut output = tokio::io::BufReader::new(old.stdout.take().unwrap());
        output.read_line(&mut port).await.unwrap();

        let kept = of_version(release_version!()).port().await.unwrap();

        assert_eq!(kept.to_string(), port.trim());
        let newer = of_version("999.0.0");
        tokio::select! {
            started = newer.port() => panic!("{started:?}"),
            ended = old.wait() => assert!(ended.unwrap().success()),
        }
    });
}

#[test]
fn a_server_keeps_the_proxy_that_it_started_through_a_script() {
    let mut folders = Folders::with_proxy();
    let script = format!("#!/bin/sh\n'{}' \"$@\"\nexit\n", folders.proxy().display());
    folders.install("proxy_script", &script);
    folders.set_proxy(folders.home().join("bin/proxy_script"));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (address, _requests) = provider();
    check_through_proxy(&mut client, &address);
    let proxies = folders.proxies();
    assert_eq!(proxies.len(), 1);

    check_through_proxy(&mut client, &address);

    assert_eq!(folders.proxies(), proxies);
}

#[test]
fn a_chat_on_an_api_key_finds_its_session_in_the_folder_of_an_earlier_version() {
    let folders = Folders::with_proxy();
    let counts_turns = r#"answer '"messageId":"m1"'
      state '"running"'
      sessions="$CODEX_HOME/sessions/2026/12/28"
      /bin/mkdir -p "$sessions"
      file="$sessions/rollout-2026-12-28T09-00-00-s1.jsonl"
      echo turn >> "$file"
      say "${CODEX_HOME##*/}:$(/usr/bin/wc -l < "$file");"
      state '"idle","stopReason":"end_turn"'"#;
    folders.install("codex-acp", &agent(counts_turns));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    let chat = client.start_chat_on_route();
    prompt(&mut client, chat, "work");
    finished_turns(&mut client, chat, 1);
    server.kill();
    folders.kill_agents();
    let of_chat = folders.data().join("harnesses").join(chat.to_string());
    let earlier = folders.data().join("logins");
    let earlier = earlier.join(format!("{account}-sandboxed"));
    fs::create_dir_all(earlier.parent().unwrap()).unwrap();
    fs::rename(of_chat.join("codex-sandboxed"), &earlier).unwrap();
    let agent_folder = folders.data().join("agents").join(chat.to_string());
    fs::write(agent_folder.join("login-codex"), earlier.to_str().unwrap()).unwrap();

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    prompt(&mut client, chat, "go on");

    let transcript = finished_turns(&mut client, chat, 2);
    assert_eq!(transcript.spoken(), "codex-sandboxed:1;codex-sandboxed:2;");
}

#[test]
fn an_agent_on_a_worker_uses_a_key_that_stays_on_the_control_plane() {
    let (atlas, orion) = (Folders::with_proxy(), folders());
    let (server_atlas, server_orion) = (Server::start(&atlas), Server::start(&orion));
    let (mut on_atlas, mut on_orion) = (server_atlas.connect(), server_orion.connect());
    on_atlas.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let machine = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let (address, requests) = provider();
    let account = account_at(&mut on_atlas, &address);
    let mut group = no_group(&mut on_atlas);
    group.machines.insert(machine.clone());
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    let may_run = |group: &Group| group.machines.contains(&machine) && !group.routes.is_empty();
    wait_until(|| no_group(&mut on_orion), may_run);

    let refused = on_orion.ask(set_key(account, Some(KEY)));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    let mut settings = machine_settings(&mut on_atlas, &machine);
    settings.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(machine), &settings).unwrap();
    assert_eq!(on_orion.ask(set_key(account, Some(KEY))), Ok(Reply::Done));

    let chat = on_orion.start_chat_on_route();
    let agent = Provided::to(&mut on_orion, chat, &orion);
    let reply = agent.ask("large");
    assert!(is_answered(&reply), "{reply:?}");
    let request = requests.recv_timeout(WITHIN).unwrap();
    assert!(request.contains(&format!("authorization: bearer {KEY}")));
    assert!(!holds(orion.home(), KEY), "the worker has the key");

    let reply = agent.ask("huge");
    assert!(reply.0 != 200, "no route has this model: {reply:?}");
    let mut group = no_group(&mut on_atlas);
    group.default_route = None;
    group.routes.clear();
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    let reply = agent.ask("large");
    assert!(reply.0 != 200, "its group has no route now: {reply:?}");
}

#[test]
fn an_agent_without_internet_still_reaches_its_provider() {
    let folders = Folders::with_proxy().with_sandbox();
    folders.install("codex-acp", &agent(ASKS_ITS_PROVIDER));
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    limit_throwaway_chats(&mut client, &isolated());
    let chat = client.start_chat_on_route();

    prompt(&mut client, chat, "work");

    let transcript = client.follow_until(chat, |it| it.spoken().contains(';'));
    assert_eq!(transcript.spoken(), "200;");
}

#[test]
fn a_key_is_checked_with_its_provider_before_it_is_saved() {
    let folders = Folders::with_proxy();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let (address, _requests) = provider();
    let mut check = |kind, key: &str| {
        let key = Secret::new(key);
        client.ask(Command::CheckAccount { kind, key })
    };

    let kind = api_account(&address).kind;
    assert_eq!(check(kind.clone(), KEY), Ok(Reply::Done));
    let refused = check(kind, "sk-of-somebody-else");
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    let nobody = api_account("http://127.0.0.1:1/v1").kind;
    assert_eq!(reason(check(nobody, KEY)), ErrorReason::Unavailable);
    let harness = HarnessId::new("codex");
    let login = check(AccountKind::Subscription { harness }, KEY);
    assert_eq!(reason(login), ErrorReason::InvalidRequest);
}

#[test]
fn every_machine_hears_whether_the_key_of_an_account_works() {
    let (at_atlas, at_orion) = (folders(), folders());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let (address, _requests) = provider();
    let account = account_at(&mut on_atlas, &address);
    assert_eq!(key_works(&mut on_atlas, account), None);

    on_atlas.ask(set_key(account, Some("sk-wrong"))).unwrap();
    for client in [&mut on_atlas, &mut on_orion] {
        wait_until(|| key_works(client, account), |it| *it == Some(false));
        wait_until(
            || state_of_route(client),
            |it| *it == ChoiceState::SignedOut,
        );
    }

    on_atlas.ask(set_key(account, Some(KEY))).unwrap();
    for client in [&mut on_atlas, &mut on_orion] {
        wait_until(|| key_works(client, account), |it| *it == Some(true));
        wait_until(
            || state_of_route(client),
            |it| *it == ChoiceState::Available,
        );
    }

    on_atlas.ask(set_key(account, None)).unwrap();
    assert_eq!(key_works(&mut on_atlas, account), None);
}

#[test]
fn a_chat_skips_an_account_whose_key_was_refused_until_its_key_works() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    let spare = add_spare(&mut client, &address);
    client.ask(set_key(account, Some("sk-wrong"))).unwrap();
    wait_until(|| key_works(&mut client, account), |it| *it == Some(false));
    assert_eq!(state_of_route(&mut client), ChoiceState::SignedOut);
    assert_eq!(runs_on(&mut client), [spare]);

    client.ask(set_key(account, Some(KEY))).unwrap();
    wait_until(|| key_works(&mut client, account), |it| *it == Some(true));
    assert_eq!(runs_on(&mut client), [account]);
}

#[test]
fn every_machine_hears_what_the_requests_with_a_key_cost() {
    let (at_atlas, at_orion) = (folders(), folders());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    on_orion.wait_at_most(WITHIN);
    create_network(&mut on_atlas, "atlas");
    let machine = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let (address, _requests) = provider();
    let account = account_at(&mut on_atlas, &address);
    let mut group = no_group(&mut on_atlas);
    group.machines.insert(machine.clone());
    change(&mut on_atlas, SettingId::Group(None), &group).unwrap();
    let may_run = |group: &Group| group.machines.contains(&machine) && !group.routes.is_empty();
    wait_until(|| no_group(&mut on_orion), may_run);
    assert_eq!(spent(&mut on_atlas, account), None);
    on_atlas.ask(set_key(account, Some(KEY))).unwrap();
    for client in [&mut on_atlas, &mut on_orion] {
        wait_until(|| spent(client, account), |it| *it == Some(0));
    }

    let chat = on_orion.start_chat_on_route();
    let agent = Provided::to(&mut on_orion, chat, &at_orion);
    for _ in 0..2 {
        let reply = agent.ask("large");
        assert!(is_answered(&reply), "{reply:?}");
    }

    drop(on_atlas);
    atlas.kill();
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = atlas.connect();
    for client in [&mut on_atlas, &mut on_orion] {
        wait_until(|| spent(client, account), |it| *it == Some(400));
    }
}

#[test]
fn an_account_that_reached_its_spending_limit_is_left_for_the_next_step_of_the_route() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    let spare = add_spare(&mut client, &address);
    let set_limit = |client: &mut Client, limit: u64| {
        let limited = Account {
            monthly_limit: Some(limit),
            ..api_account(&address)
        };
        change(client, SettingId::Account(account), &limited)
    };
    let without_prices = set_limit(&mut client, 300);
    assert_eq!(reason(without_prices), ErrorReason::InvalidRequest);
    client.ask(set_key(account, Some(KEY))).unwrap();
    wait_until(|| month(&mut client, account), Option::is_some);
    assert_eq!(
        reason(set_limit(&mut client, 0)),
        ErrorReason::InvalidRequest
    );
    set_limit(&mut client, 300).unwrap();
    assert_eq!(runs_on(&mut client), [account]);

    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);
    for _ in 0..2 {
        assert!(is_answered(&agent.ask("large")));
    }

    for chat in client.list(Default::default()) {
        let transcript = client.follow_until(chat, |it| it.spoken() == "ready");
        let accepted = transcript.pick(|event| match event {
            Event::PromptAccepted(accepted) => Some(accepted.prompt),
            _ => None,
        });
        let prompt = accepted[0];
        client.ask(Command::StopTurn { chat, prompt }).unwrap();
        finished_turns(&mut client, chat, 1);
    }

    drop(client);
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    let spent = |month: &Option<MonthSpending>| month.is_some_and(|month| month.used == 400);
    wait_until(|| month(&mut client, account), spent);
    assert_eq!(state_of_route(&mut client), ChoiceState::UsedUp);
    assert_eq!(runs_on(&mut client), [spare]);

    set_limit(&mut client, 500).unwrap();
    assert_eq!(state_of_route(&mut client), ChoiceState::Available);
    assert_eq!(runs_on(&mut client), [account]);
}

#[test]
fn the_models_of_an_api_key_are_kept_for_every_machine_until_the_account_is_removed() {
    let (at_atlas, at_orion) = (folders(), folders());
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    let machine = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let (address, _requests) = provider();
    let account = account_at(&mut on_atlas, &address);
    let unread = models(&mut on_atlas, account, false).unwrap();
    assert_eq!((unread.models, unread.read_at), (None, None));
    assert!(unread.harnesses.contains(&HarnessId::new("codex")));

    on_atlas.ask(set_key(account, Some(KEY))).unwrap();

    let names = |list: AccountModels| {
        let models = list.models.into_iter().flatten();
        models.map(|it| it.model.to_string()).collect::<Vec<_>>()
    };
    let kept = wait_until(
        || models(&mut on_orion, account, false).unwrap(),
        |list| list.models.is_some(),
    );
    assert_eq!(names(kept), ["large"]);
    let refused = models(&mut on_orion, account, true);
    assert_eq!(reason(refused.map(Reply::Models)), ErrorReason::NotAllowed);
    let mut worker = machine_settings(&mut on_atlas, &machine);
    worker.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(machine), &worker).unwrap();
    let read_again = models(&mut on_orion, account, true).unwrap();
    assert_eq!(names(read_again), ["large"]);

    let id = SettingId::Models(account);
    let by_hand = on_atlas.ask(Command::ChangeSettings {
        changes: vec![(id.clone(), None)],
        based_on: Vec::new(),
    });
    assert_eq!(reason(by_hand), ErrorReason::InvalidRequest);
    let shown = settings(&mut on_atlas);
    assert!(shown.iter().all(|(shown, _)| *shown != id));

    let changes = vec![(SettingId::Account(account), None)];
    on_atlas
        .ask(Command::ChangeSettings {
            changes,
            based_on: Vec::new(),
        })
        .unwrap();
    let removed = models(&mut on_atlas, account, false);
    assert_eq!(
        reason(removed.map(Reply::Models)),
        ErrorReason::InvalidRequest
    );
}

fn models(
    client: &mut Client,
    account: AccountId,
    refresh: bool,
) -> Result<AccountModels, CommandError> {
    match client.ask(Command::ListModels { account, refresh })? {
        Reply::Models(models) => Ok(models),
        reply => panic!("expected models, got {reply:?}"),
    }
}

fn key_works(client: &mut Client, account: AccountId) -> Option<bool> {
    match client.ask(Command::ListAccounts).unwrap() {
        Reply::Accounts(accounts) => {
            let found = accounts.iter().find(|it| it.account == account);
            found.and_then(|account| account.key_works)
        }
        reply => panic!("expected accounts, got {reply:?}"),
    }
}

fn spent(client: &mut Client, account: AccountId) -> Option<u64> {
    let Reply::Accounts(accounts) = client.ask(Command::ListAccounts).unwrap() else {
        panic!("expected accounts");
    };
    let found = accounts.into_iter().find(|it| it.account == account)?;
    match found.spending? {
        Spending::ThroughRuntime { used, .. } => Some(used),
        limit => panic!("the provider named no limit, but got {limit:?}"),
    }
}

fn month(client: &mut Client, account: AccountId) -> Option<MonthSpending> {
    let Reply::Accounts(accounts) = client.ask(Command::ListAccounts).unwrap() else {
        panic!("expected accounts");
    };
    let mut accounts = accounts.into_iter();
    accounts.find(|it| it.account == account)?.through_runtime
}

fn state_of_route(client: &mut Client) -> ChoiceState {
    match client.ask(Command::ListRoutes).unwrap() {
        Reply::Routes(routes) => routes[0].choices[0].state,
        reply => panic!("expected routes, got {reply:?}"),
    }
}

#[test]
fn a_key_goes_only_to_the_address_it_was_entered_for() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, at_address) = provider();
    let (elsewhere, at_elsewhere) = provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);

    let id = SettingId::Account(account);
    change(&mut client, id.clone(), &api_account(&elsewhere)).unwrap();
    let reply = agent.ask("large");
    assert!(is_refused(&reply, "Enter the key again"), "{reply:?}");

    change(&mut client, id.clone(), &api_account(&address)).unwrap();
    let reply = agent.ask("large");
    assert!(is_answered(&reply), "{reply:?}");
    at_address.recv_timeout(WITHIN).unwrap();

    change(&mut client, id, &api_account(&elsewhere)).unwrap();
    client.ask(set_key(account, Some(KEY))).unwrap();
    assert!(
        at_elsewhere.try_recv().is_err(),
        "the key went there before"
    );
    let reply = agent.ask("large");
    assert!(is_answered(&reply), "{reply:?}");
    at_elsewhere.recv_timeout(WITHIN).unwrap();
}

#[test]
fn an_account_that_is_removed_takes_its_key_with_it() {
    let folders = folders();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let (address, _requests) = provider();
    let account = account_at(&mut client, &address);
    client.ask(set_key(account, Some(KEY))).unwrap();
    let chat = client.start_chat_on_route();
    let agent = Provided::to(&mut client, chat, &folders);
    let id = SettingId::Account(account);
    let remove = Command::ChangeSettings {
        changes: vec![(id.clone(), None)],
        based_on: Vec::new(),
    };
    client.ask(remove).unwrap();
    let set_again = client.ask(set_key(account, Some(KEY)));
    assert_eq!(reason(set_again), ErrorReason::InvalidRequest);

    change(&mut client, id, &api_account(&address)).unwrap();

    let reply = agent.ask("large");
    assert!(is_refused(&reply, "no API key"), "{reply:?}");
}

#[test]
#[ignore = "run with nix/trials/shortening.py"]
fn packaged_agents_shorten_a_chat() {
    use runtime_protocol::harness::HarnessSettings;
    use runtime_protocol::{id::PromptId, log::MoveReason, raw::RawJson};

    let address = std::env::var("CENSUS_PROVIDER").unwrap();
    assert!(address.starts_with("http://127.0.0.1:"));
    let folders = Folders::with_proxy();

    for name in ["claude-agent-acp", "claude", "codex-acp", "codex"] {
        folders.link(name);
    }

    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(std::time::Duration::from_secs(45));
    create_network(&mut client, "atlas");
    let mut instructions = HarnessSettings::default();
    instructions.main.extra_instructions = Some("Use UTC dates".to_owned());
    change(&mut client, SettingId::Harness(None), &instructions).unwrap();

    let contexts = |transcript: &crate::server::Transcript| {
        transcript.pick(|event| {
            let Event::AcpMessage(acp) = event else {
                return None;
            };
            assert!(!acp.message.as_str().contains("takes over this chat"));
            let payload: Value = acp.message.read().unwrap();
            let update = &payload["params"]["update"];
            if update["sessionUpdate"] != "usage_update" {
                return None;
            }
            Some((update["used"].as_u64()?, update["size"].as_u64()?))
        })
    };

    let mut routes = Vec::new();
    for (name, format) in [
        ("claude", ApiFormat::AnthropicMessages),
        ("codex", ApiFormat::OpenaiResponses),
    ] {
        let account = AccountId::generate();
        let mut provider = api_account(&address);
        provider.kind = AccountKind::ApiKey {
            address: address.clone(),
            formats: BTreeSet::from([format]),
        };
        change(&mut client, SettingId::Account(account), &provider).unwrap();
        client.ask(set_key(account, Some(KEY))).unwrap();
        routes.push(route_to(&mut client, account, name, name));
        let chat = client.start_chat_on_route();
        prompt(&mut client, chat, "Count the birds");
        let first = finished_turns(&mut client, chat, 1);
        assert_eq!(first.spoken(), "heron");
        let (used, size) = *contexts(&first).last().unwrap();
        assert_eq!(used * 5, size * 4, "{name} context {used} / {size}");
        client.follow_until(chat, |seen| {
            seen.events()
                .iter()
                .any(|event| matches!(event, Event::SummaryWritten(_)))
        });
        prompt(&mut client, chat, "Carry on counting");
        let transcript = finished_turns(&mut client, chat, 2);
        assert!(!contexts(&transcript).is_empty());
        assert_eq!(transcript.spoken(), "heronheron");
    }

    let chat = client.start_chat_on_route();
    let change_route = |chat, route| Command::SetRoute {
        chat,
        route: Some(route),
        agent: None,
    };
    client.ask(change_route(chat, routes[0])).unwrap();
    let content = json!([
        {"type":"text","text":"Remember this bird"},
        {"type":"image","mimeType":"image/png","data":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="}
    ]);
    client
        .ask(Command::SendPrompt {
            chat,
            prompt: PromptId::generate(),
            content: RawJson::of(&content).unwrap(),
        })
        .unwrap();
    finished_turns(&mut client, chat, 1);

    for (turns, route) in [(2, routes[1]), (3, routes[0])] {
        client.ask(change_route(chat, route)).unwrap();
        prompt(&mut client, chat, "Carry on counting with the image");
        let transcript = finished_turns(&mut client, chat, turns);
        let summaries = transcript.pick(|event| match event {
            Event::SummaryWritten(summary) => Some(summary.reason),
            _ => None,
        });
        assert_eq!(summaries, vec![Some(MoveReason::Requested); turns - 1]);
        assert!(!contexts(&transcript).is_empty());
        assert_eq!(transcript.spoken(), "heron".repeat(turns));
    }

    let chat = client.start_chat_on_route();
    client.ask(change_route(chat, routes[0])).unwrap();
    prompt(&mut client, chat, "Find the census file");
    let transcript = finished_turns(&mut client, chat, 1);
    assert!(contexts(&transcript).contains(&(950_000, 1_000_000)));
    let accepted = transcript.pick(|event| match event {
        Event::PromptAccepted(prompt) => Some(prompt.prompt),
        _ => None,
    });
    assert_eq!(accepted.len(), 2);
    assert_eq!(accepted[0], accepted[1]);
    assert!(transcript.events().iter().any(|event| matches!(event, Event::SummaryWritten(summary) if summary.reason == Some(MoveReason::Compaction))));
    assert_eq!(transcript.spoken(), "heron");
}

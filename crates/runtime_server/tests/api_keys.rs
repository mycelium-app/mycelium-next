#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeSet,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::mpsc::{Receiver, channel},
    thread,
};

use runtime_protocol::{
    account::{AccountModels, ChoiceState, Spending},
    command::{Command, CommandError, ErrorReason, Reply, SecretChange},
    id::{AccountId, ChatId, HarnessId, ModelId, RouteId},
    log::Event,
    mcp::Secret,
    settings::{
        Account, AccountKind, ApiFormat, Group, Role, Route, RouteChoice, RouteStep, SettingId,
    },
};
use serde_json::{Value, json};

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

/// Shows the test what it was given, and would work for ever.
const SHOWS_ITS_PROVIDER: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      printf '%s' "$MYCELIUM_RUNTIME_KEY" > "$HOME/pass"
      printf '%s' "$CODEX_CONFIG" > "$HOME/config"
      say "ready""#;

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
            let asks_for_models = request.starts_with("get /api/v1/models ");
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
            write!(
                stream,
                "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
            if asks_for_models {
                continue;
            }

            if sender.send(request).is_err() {
                return;
            }
        }
    });
    (address, requests)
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
    }
}

/// Gives No Group a route to an account of this provider, without its key.
fn account_at(client: &mut Client, address: &str) -> AccountId {
    let account = AccountId::generate();
    change(client, SettingId::Account(account), &api_account(address)).unwrap();
    let route = Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness: HarnessId::new("codex"),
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
    account
}

fn set_key(account: AccountId, key: Option<&str>) -> Command {
    Command::SetSecret(SecretChange::Account {
        account,
        key: key.map(Secret::new),
    })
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
    let spare = AccountId::generate();
    change(
        &mut client,
        SettingId::Account(spare),
        &api_account(&address),
    )
    .unwrap();
    let id = SettingId::Route(no_group(&mut client).default_route.unwrap());
    let all = settings(&mut client);
    let (_, route) = all.iter().find(|(it, _)| *it == id).unwrap();
    let mut route: Route = route.read().unwrap();
    let mut next = route.steps[0].clone();
    next.choices[0].account = spare;
    route.steps.push(next);
    change(&mut client, id, &route).unwrap();
    client.ask(set_key(spare, Some(KEY))).unwrap();
    client.ask(set_key(account, Some("sk-wrong"))).unwrap();
    wait_until(|| key_works(&mut client, account), |it| *it == Some(false));
    assert_eq!(state_of_route(&mut client), ChoiceState::SignedOut);
    let runs_on = |client: &mut Client| {
        let chat = client.start_chat_on_route();
        prompt(client, chat, "work");
        let transcript = client.follow_until(chat, |it| it.spoken() == "ready");
        transcript.pick(|event| match event {
            Event::AgentStarting(starting) => starting.account,
            _ => None,
        })
    };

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

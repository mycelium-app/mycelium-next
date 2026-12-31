#![allow(clippy::unwrap_used)]

mod server;

use std::{collections::BTreeSet, env, path::PathBuf, time::Duration};

use runtime_harness::{
    harness::Harness,
    spec::{Spec, Start},
};
use runtime_log::Log;
use runtime_protocol::{
    command::{FollowFrom, FromServer, Reply, StartChat},
    harness::{HarnessSettings, MainSettings},
    id::{ChatId, HarnessId, PromptId, SessionId, Term, Timestamp},
    log::{
        AcpMessage, AcpSide, AgentExited, AgentStarting, ChatCreated, ChatFolder, Entry, Event,
        ExitCause, PromptAccepted, PromptQueued, SessionOrigin, SessionReady, Status,
        StopRequested, TurnOutcome, WithdrawnBy,
    },
    raw::RawJson,
};
use runtime_server::{
    chat::Change, chats::Chats, network::Network, proxy::Proxy, reader::Reader, sandbox::Sandbox,
    setup::Setup,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time};

use crate::server::{
    DATA_OF_TEST, Folders, KEEPER_OF_TEST, OPEN_SANDBOX, agent::agent, mock_agent,
};

const MINUTE: Duration = Duration::from_secs(60);
/// An agent with two models to choose from. `acp_mock` has no options.
const AGENT_WITH_MODELS: &str = r#"#!/bin/sh
options() { printf '"configOptions":[{"configId":"model","name":"Model","category":"model","type":"select","currentValue":"%s","options":[{"value":"small","name":"Small"},{"value":"large","name":"Large"}]}]' "$1"; }
answer() { printf '{"jsonrpc":"2.0","id":"%s","result":{%s}}\n' "$id" "$1"; }
while read -r line; do
  id=${line#*'"id":"'}
  id=${id%%'"'*}
  case $line in
    *'"initialize"'*) answer '"protocolVersion":2,"info":{"name":"agent","version":"1"},"capabilities":{"session":{}}' ;;
    *'"session/new"'* | *'"session/resume"'*) answer '"sessionId":"s1",'"$(options small)" ;;
    *'"session/set_config_option"'*'"large"'*) answer "$(options large)" ;;
    *'"session/prompt"'*)
      answer '"messageId":"m1"'
      for state in '"running"' '"idle","stopReason":"end_turn"'; do
        printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"state_update","state":%s}}}\n' "$state"
      done ;;
  esac
done
"#;

#[test]
fn an_agent_is_stopped_after_thirty_idle_minutes_and_resumed_when_needed() {
    Folders::new().run_test("idle_agent");
}

#[test]
fn an_agent_that_waits_for_a_person_is_not_idle() {
    let turns = json!([[{ "question": { "message": "Which branch?" } }]]);
    Folders::with_script(json!({ "turns": turns })).run_test("waiting_agent");
}

#[test]
fn a_changed_model_is_kept_when_the_agent_starts_again() {
    let folders = Folders::new();
    folders.install("acp_mock", AGENT_WITH_MODELS);
    folders.run_test("changed_model");
}

#[test]
fn a_chat_starts_again_after_an_agent_nobody_read() {
    Folders::new().run_test("unread_agent");
}

#[test]
fn a_prompt_behind_a_stopped_turn_runs_after_a_crash() {
    Folders::new().run_test("stopped_turn");
}

#[test]
fn a_prompt_that_was_stopped_before_a_crash_is_not_given_again() {
    Folders::new().run_test("stopped_prompt");
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn unread_agent() {
    let one = OneChat::start().await;
    one.send("hello").await;
    one.wait_until(|events| events.iter().any(is_finished))
        .await;
    one.pass(31 * MINUTE).await;
    one.wait_until(|events| events.iter().any(is_stopped)).await;
    let setup = setup();
    let spec = Spec {
        harness: Harness::from_id(&setup.default_harness).unwrap(),
        program: None,
        wrapper: Vec::new(),
        port: None,
        login: None,
        hidden_login: None,
        shared_login: None,
        only_free_models: false,
        provider: None,
        web_search: true,
        model: None,
        effort: None,
        options: Vec::new(),
        instructions: None,
        environment: Default::default(),
        git: Default::default(),
        shared_settings: MainSettings::default(),
        settings: HarnessSettings::default(),
        folder: setup.data_folder.to_str().unwrap().to_owned(),
        start: Start::New,
        mcp_servers: Vec::new(),
        moved: None,
    };
    let mut unread = setup.agents.start(one.chat, spec, None).await.unwrap();
    unread.close();
    while unread.next().await.unwrap().ended.is_none() {}
    drop(unread);

    one.send("again").await;

    one.wait_until(|events| events.iter().filter(|it| is_finished(it)).count() == 2)
        .await;
    one.delete().await;
}

/// Opens a chat whose first prompt a person stopped just before the machine did. A second
/// prompt waits. `taken` is what the agent did with the first one.
async fn stopped_before_a_crash(taken: impl FnOnce(PromptId) -> Vec<Event>) -> (OneChat, PromptId) {
    let setup = setup();
    let chat = ChatId::generate();
    let log = Log::open(setup.log_file()).unwrap();
    let created = ChatCreated {
        group: None,
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        limits: Default::default(),
        agent: Some(mock_agent()),
    };
    let (term, at) = (Term::FIRST, Timestamp(0));
    log.create_chat(chat, term, at, &created).unwrap();
    let (stopped, waiting) = (prompt("stop this"), prompt("then this"));
    log.queue_prompt(chat, term, at, &stopped).unwrap();
    let mut turn: Vec<Event> = vec![
        AgentStarting {
            machine: None,
            account: None,
            moved: None,
            harness: setup.default_harness.clone(),
            model: None,
            folder: setup.throwaway_folder(chat).to_str().unwrap().to_owned(),
            sandboxed: true,
        }
        .into(),
        SessionReady {
            session: SessionId::new("lost"),
            origin: SessionOrigin::New,
            setup: RawJson::of(&json!({})).unwrap(),
        }
        .into(),
    ];
    turn.extend(taken(stopped.prompt));
    log.append(chat, term, at, &turn, None).unwrap();
    log.queue_prompt(chat, term, at, &waiting).unwrap();
    let crash = [
        StopRequested {}.into(),
        AgentExited {
            cause: ExitCause::Interrupted,
            detail: "The machine stopped".to_owned(),
        }
        .into(),
    ];
    log.append(chat, term, at, &crash, None).unwrap();
    drop(log);

    let chats = open(setup).await.unwrap();
    (OneChat { chats, chat }, stopped.prompt)
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn stopped_turn() {
    let large = json!({ "method": "session/update", "text": "a".repeat(3 << 20) });
    let large = Event::from(AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(&large).unwrap(),
    });
    let accepts = |prompt| {
        let message_id = "1".to_owned();
        let accepted = PromptAccepted { prompt, message_id };
        vec![accepted.into(), large.clone(), large.clone(), large]
    };
    let (one, _) = stopped_before_a_crash(accepts).await;

    let events = one
        .wait_until(|events| events.iter().any(is_finished))
        .await;
    let outcomes = events.iter().filter_map(|event| match event {
        Event::TurnEnded(ended) => Some(ended.outcome.clone()),
        _ => None,
    });
    assert!(outcomes.eq([TurnOutcome::Stopped, TurnOutcome::Finished]));
    one.delete().await;
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn stopped_prompt() {
    let (one, stopped) = stopped_before_a_crash(|_| Vec::new()).await;

    let events = one
        .wait_until(|events| events.iter().any(is_finished))
        .await;
    let withdrawn = events.iter().filter_map(|event| match event {
        Event::PromptWithdrawn(withdrawn) => Some((withdrawn.prompt, withdrawn.by)),
        _ => None,
    });
    assert!(withdrawn.eq([(stopped, WithdrawnBy::Person)]));
    let is_accepted = |event: &&Event| matches!(event, Event::PromptAccepted(_));
    assert_eq!(events.iter().filter(is_accepted).count(), 1);
    one.delete().await;
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn idle_agent() {
    let one = OneChat::start().await;
    one.send("hello").await;
    one.wait_until(|events| events.iter().any(is_finished))
        .await;

    one.pass(29 * MINUTE).await;
    one.send("still there?").await;
    let is_answered = |events: &[Event]| events.iter().filter(|it| is_finished(it)).count() == 2;
    let events = one.wait_until(is_answered).await;
    assert!(!events.iter().any(is_stopped));

    one.pass(31 * MINUTE).await;
    one.wait_until(|events| events.iter().any(is_stopped)).await;
    assert_eq!(one.status().await, Status::Idle);

    one.send("again").await;
    let is_answered = |events: &[Event]| events.iter().filter(|it| is_finished(it)).count() == 3;
    let events = one.wait_until(is_answered).await;
    let origins = events.iter().filter_map(|event| match event {
        Event::SessionReady(ready) => Some(ready.origin),
        _ => None,
    });
    assert!(origins.eq([SessionOrigin::New, SessionOrigin::Resumed]));
    one.delete().await;
}

/// An agent whose context is half full after every turn.
fn half_full_agent() -> String {
    agent(
        r#"case $line in *'takes over this chat'*) set -- "We counted sheep." ;; *) set -- "done" ;; esac
      answer '"messageId":"m1"'
      state '"running"'
      update '"sessionUpdate":"usage_update","used":50000,"size":100000'
      say "$1"
      state '"idle","stopReason":"end_turn"'"#,
    )
}

#[test]
fn a_half_full_chat_is_shortened_once_it_is_left_idle() {
    let folders = Folders::new();
    folders.install("acp_mock", &half_full_agent());
    folders.run_test("half_full_chat");
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn half_full_chat() {
    let one = OneChat::start().await;
    one.send("hello").await;
    one.wait_until(|events| events.iter().any(is_finished))
        .await;
    one.pass(29 * MINUTE).await;
    let is_shortened = |event: &Event| matches!(event, Event::SummaryWritten(_));
    let events = one.wait_until(|_| true).await;
    assert!(!events.iter().any(is_shortened));

    one.pass(31 * MINUTE).await;
    one.wait_until(|events| events.iter().any(is_shortened))
        .await;
    one.send("again").await;

    let is_answered = |events: &[Event]| events.iter().filter(|it| is_finished(it)).count() == 2;
    let events = one.wait_until(is_answered).await;
    let origins = events.iter().filter_map(|event| match event {
        Event::SessionReady(ready) => Some(ready.origin),
        _ => None,
    });
    assert!(origins.eq([SessionOrigin::New, SessionOrigin::Summarised]));
    one.delete().await;
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn waiting_agent() {
    let one = OneChat::start().await;
    one.send("ask me").await;
    let is_question = |entry: &Entry| entry.data.as_str().contains("elicitation/create");
    let is_asked = |entries: &[Entry]| entries.iter().any(is_question);
    let entries = one.entries_until(is_asked).await;
    let question = entries.iter().find(|entry| is_question(entry));
    assert_eq!(one.status().await, Status::Waiting);

    one.pass(120 * MINUTE).await;

    let result = json!({ "action": "accept", "content": { "answer": "main" } });
    one.change(Change::AnswerAgent {
        request: question.unwrap().mark(),
        result: RawJson::of(&result).unwrap(),
    })
    .await;
    let events = one
        .wait_until(|events| events.iter().any(is_finished))
        .await;
    assert!(!events.iter().any(is_stopped));
    one.delete().await;
}

#[tokio::test]
#[ignore = "another test starts it"]
async fn changed_model() {
    let one = OneChat::start().await;
    one.send("hello").await;
    one.wait_until(|events| events.iter().any(is_finished))
        .await;
    one.change(Change::SetOption {
        option: "model".to_owned(),
        value: RawJson::of(&"large").unwrap(),
    })
    .await;
    one.wait_until(|events| events.iter().any(is_option_answered))
        .await;

    one.pass(31 * MINUTE).await;
    one.wait_until(|events| events.iter().any(is_stopped)).await;
    one.send("again").await;

    let is_answered = |events: &[Event]| events.iter().filter(|it| is_finished(it)).count() == 2;
    let events = one.wait_until(is_answered).await;
    let restarted = events.iter().rposition(is_starting).unwrap();
    let models = events[restarted..].iter().filter_map(model_asked_for);
    assert!(models.eq(["large"]));
    one.delete().await;
}

fn is_starting(event: &Event) -> bool {
    matches!(event, Event::AgentStarting(_))
}

fn is_option_answered(event: &Event) -> bool {
    let Event::AcpMessage(message) = event else {
        return false;
    };
    let text = message.message.as_str();
    message.from == AcpSide::Agent && text.contains(r#""id":"option""#)
}

fn model_asked_for(event: &Event) -> Option<String> {
    let Event::AcpMessage(sent) = event else {
        return None;
    };
    let message: Value = sent.message.read().unwrap();
    let is_change = message["method"] == "session/set_config_option";
    is_change.then(|| message["params"]["value"].as_str().unwrap().to_owned())
}

fn is_finished(event: &Event) -> bool {
    matches!(event, Event::TurnEnded(ended) if ended.outcome == TurnOutcome::Finished)
}

fn is_stopped(event: &Event) -> bool {
    matches!(event, Event::AgentExited(exited) if exited.cause == ExitCause::Stopped)
}

fn setup() -> Setup {
    let data = env::var_os(DATA_OF_TEST).unwrap();
    let keeper = env::var_os(KEEPER_OF_TEST).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let data = PathBuf::from(data);
    let proxy = Proxy::new(
        "no_proxy".into(),
        data.clone(),
        data.join("spending"),
        "1.0.0",
    );
    let open_sandbox = PathBuf::from(env::var_os("PATH").unwrap()).join(OPEN_SANDBOX);
    let sandbox = Sandbox {
        nono: Some(open_sandbox.clone()),
        bubblewrap: None,
        checked: Default::default(),
        program: open_sandbox,
        programs: Vec::new(),
        own_version: None,
        data_folder: data.clone(),
        runtime_folder: data.join("run"),
    };
    Setup::new(
        data,
        keeper.into(),
        proxy,
        sandbox,
        "".into(),
        PathBuf::from("missing"),
        HarnessId::new("mock"),
    )
}

fn prompt(text: &str) -> PromptQueued {
    PromptQueued {
        prompt: PromptId::generate(),
        content: RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap(),
    }
}

/// A chat whose task runs in this process, so that its clock can be moved.
async fn open(setup: Setup) -> runtime_log::Result<Chats> {
    let (network, arriving) = Network::open(&setup.data_folder, "".into(), false, "1.0.0")
        .await
        .unwrap();
    Chats::open(setup, network, arriving).await
}

struct OneChat {
    chats: Chats,
    chat: ChatId,
}

impl OneChat {
    async fn start() -> Self {
        let chats = open(setup()).await.unwrap();
        let chat = ChatId::generate();
        let start = StartChat {
            chat,
            group: None,
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            place: Default::default(),
            inputs: Default::default(),
            agent: Some(mock_agent()),
            repository: None,
        };
        chats.start(start, None, false).await.unwrap();
        Self { chats, chat }
    }

    async fn change(&self, change: Change) {
        let requested = self.chats.request(self.chat, change).await;
        self.chats.finish(requested).await.unwrap();
    }

    async fn send(&self, text: &str) {
        self.change(Change::SendPrompt(prompt(text))).await;
    }

    async fn delete(&self) {
        self.change(Change::Delete).await;
    }

    /// Moves the clock, and lets the chat's task notice.
    async fn pass(&self, duration: Duration) {
        self.change(Change::SetTags(BTreeSet::new())).await;
        time::pause();
        time::advance(duration).await;
        time::resume();
        self.change(Change::SetTags(BTreeSet::new())).await;
    }

    fn reader(&self) -> Reader {
        Reader::here(self.chats.network().clone())
    }

    async fn status(&self) -> Status {
        let Reply::Chats(chats) = self
            .chats
            .list(&self.reader(), BTreeSet::new())
            .await
            .unwrap()
        else {
            panic!("expected chats");
        };
        chats[0].status
    }

    async fn wait_until(&self, is_enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
        let read = |entries: &[Entry]| -> Vec<Event> {
            let events = entries.iter().filter_map(|entry| entry.read().unwrap());
            events.collect()
        };
        let entries = self.entries_until(|entries| is_enough(&read(entries)));
        read(&entries.await)
    }

    async fn entries_until(&self, is_enough: impl Fn(&[Entry]) -> bool) -> Vec<Entry> {
        let (to_client, mut messages) = mpsc::channel(16);
        let from = FollowFrom::Start;
        let following = self
            .chats
            .follow(self.reader(), self.chat, from, to_client)
            .await;
        let (_, following) = following.unwrap();
        let task = tokio::spawn(following.run());
        let mut seen = Vec::new();
        while seen.is_empty() || !is_enough(&seen) {
            if let FromServer::Entries { entries, .. } = messages.recv().await.unwrap() {
                seen.extend(entries);
            }
        }

        task.abort();
        seen
    }
}

//! Agents behind a real keeper.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

mod common;

use std::{fs, path::Path, time::Duration};

use common::{
    Log, close, is_accepted, is_cancel, is_ready, is_turn_end, is_withdrawn, keeper, program, text,
};
use runtime_harness::{
    agent::{Agent, Agents, Deadline, Moment, StartError},
    harness::Harness,
    spec::{Key, Moved, Provider, Spec, Start},
    summary::NoSummary,
};
use runtime_protocol::{
    id::{ChatId, ModelId, Position, PromptId, Term, Timestamp},
    log::{AcpMessage, AcpSide, Entry, Event, ExitCause, MoveReason, TurnOutcome},
    raw::RawJson,
    settings::ApiFormat,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct Place {
    root: TempDir,
    agents: Agents,
    chat: ChatId,
}

impl Place {
    fn new(script: &Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        fs::create_dir(path.join("sessions")).unwrap();
        fs::write(path.join("script.json"), script.to_string()).unwrap();
        fs::create_dir(path.join("kept")).unwrap();
        let agents = Agents::new(keeper(), path.join("kept"));
        Self {
            root,
            agents,
            chat: ChatId::generate(),
        }
    }

    fn spec(&self, start: Start) -> Spec {
        let command = format!(
            "printf '%s' \"$FROM_APP$GIT_CONFIG_COUNT\" > agent_saw; exec '{}' --script script.json --sessions sessions",
            acp_mock::binary().display(),
        );
        Spec {
            harness: Harness::Mock,
            program: Some(program("agent", &command).to_owned()),
            wrapper: Vec::new(),
            port: None,
            login: None,
            hidden_login: None,
            shared_login: None,
            only_free_models: false,
            model: None,
            effort: None,
            options: Vec::new(),
            instructions: None,
            environment: Default::default(),
            git: Default::default(),
            shared_settings: Default::default(),
            settings: Default::default(),
            provider: None,
            web_search: true,
            folder: self.root.path().to_str().unwrap().to_owned(),
            start,
            moved: None,
            mcp_servers: Vec::new(),
        }
    }

    async fn start(&self, start: Start) -> Agent {
        let started = self.agents.start(self.chat, self.spec(start), None).await;
        started.unwrap()
    }

    /// The mock keeps what it was told in the files of its sessions.
    fn has_told_agent(&self, words: &str) -> bool {
        let files = fs::read_dir(self.root.path().join("sessions")).unwrap();
        files.into_iter().any(|file| {
            let text = fs::read_to_string(file.unwrap().path());
            text.is_ok_and(|text| text.contains(words))
        })
    }

    /// The request is no news for the chat. What the agent said before it can be.
    async fn until_asked_for_summary(&self, agent: &mut Agent, log: &mut Log) {
        let request = "takes over this chat";
        while !self.has_told_agent(request) {
            let news = tokio::time::timeout(Duration::from_millis(10), agent.next()).await;
            if let Ok(batch) = news {
                log.store(batch.unwrap());
            }
        }

        assert!(!log.contains(request));
        assert_eq!(log.summary, None);
    }

    async fn reconnect(&self, bookmark: Option<&RawJson>) -> Option<Agent> {
        let spec = self.spec(Start::New);
        self.agents
            .reconnect(self.chat, spec, bookmark)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_turn_carries_on_while_nobody_is_connected() {
    let place = Place::new(&json!({ "turns": [[
        { "say": { "text": "one two three four", "pause_ms": 100 } },
        { "ask": { "title": "Go" } },
    ]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    let prompt = PromptId::generate();
    agent.prompt(prompt, &text("count"));
    log.until(&mut agent, is_accepted).await;
    drop(agent);

    let mut agent = place.reconnect(log.bookmark.as_ref()).await.unwrap();
    agent.prompt(prompt, &text("count"));
    log.until(&mut agent, is_turn_end).await;

    assert_eq!(log.last_outcome(), &TurnOutcome::Finished);
    assert_eq!(log.count(is_accepted), 1);
    assert!(log.contains("Chosen: allow"));
    close(agent, &mut log).await;
    assert_eq!(log.count(is_turn_end), 1);
}

#[tokio::test]
async fn batches_that_were_never_stored_come_again() {
    let place = Place::new(&json!({}));
    let mut agent = place.start(Start::New).await;
    let mut lost = Log::default();
    while lost.count(is_ready) == 0 {
        lost.store(agent.next().await.unwrap());
    }

    agent.prompt(PromptId::generate(), &text("hello"));
    while lost.count(is_turn_end) == 0 {
        lost.store(agent.next().await.unwrap());
    }

    drop(agent);
    let mut log = Log::default();
    let mut agent = place.reconnect(None).await.unwrap();
    log.until(&mut agent, is_turn_end).await;

    assert_eq!(log.events, lost.events);
    close(agent, &mut log).await;
}

#[tokio::test]
async fn an_agent_that_ignores_a_stop_is_ended_after_the_deadline() {
    let place = Place::new(&json!({ "turns": [[{ "hang": { "ignore_cancel": true } }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;

    agent.stop();
    log.until_ended(&mut agent).await;

    assert_eq!(log.last_outcome(), &TurnOutcome::Stopped);
    assert_eq!(log.ended, Some(ExitCause::Stopped));
}

#[tokio::test]
async fn nothing_is_left_to_pick_up_once_the_end_is_stored() {
    let place = Place::new(&json!({}));
    assert!(place.reconnect(None).await.is_none());

    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    close(agent, &mut log).await;

    assert!(place.reconnect(log.bookmark.as_ref()).await.is_none());
}

#[tokio::test]
async fn an_interrupted_turn_is_carried_on_in_the_same_session() {
    let place = Place::new(&json!({ "turns": [[{ "crash": { "code": 9 } }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    let prompt = PromptId::generate();
    agent.prompt(prompt, &text("work"));
    log.until_ended(&mut agent).await;
    assert_eq!(log.ended, Some(ExitCause::Crashed));
    drop(agent);

    let mut second = Log::default();
    let mut agent = place.start(Start::Resume(log.session())).await;
    second.until(&mut agent, is_ready).await;
    assert_eq!(second.session(), log.session());
    let call = json!({ "method": "session/update", "params": { "update": {
        "sessionUpdate": "tool_call_update", "toolCallId": "t1", "title": "Delete the branch",
    }}});
    let call = Event::from(AcpMessage {
        from: AcpSide::Agent,
        message: RawJson::of(&call).unwrap(),
    });
    let unfinished = Entry {
        position: Position::FIRST,
        term: Term::FIRST,
        at: Timestamp(0),
        kind: call.kind().to_owned(),
        data: call.data().unwrap(),
    };
    agent.continue_prompt(prompt, &[unfinished]);
    second.until(&mut agent, is_turn_end).await;

    assert_eq!(second.count(is_accepted), 1);
    assert!(second.contains("Delete the branch"));
    close(agent, &mut second).await;
}

#[tokio::test]
async fn a_wrapper_starts_the_agent() {
    let place = Place::new(&json!({}));
    let script = "echo \"$1\" > wrapped; shift; exec \"$@\"";
    let spec = Spec {
        wrapper: ["/bin/sh", "-c", script, "sh", "settings"]
            .map(Into::into)
            .to_vec(),
        ..place.spec(Start::New)
    };
    let mut log = Log::default();
    let mut agent = place.agents.start(place.chat, spec, None).await.unwrap();
    log.until(&mut agent, is_ready).await;
    close(agent, &mut log).await;

    let wrapped = std::fs::read_to_string(place.root.path().join("wrapped"));
    assert_eq!(wrapped.unwrap(), "settings\n");
}

#[tokio::test]
async fn the_variables_of_an_app_and_of_git_go_to_the_agent_and_not_to_a_wrapper() {
    let script = "printf '%s' \"$FROM_APP\" > wrapper_saw; \
        FROM_APP=\"$MYCELIUM_RUNTIME_GIVEN_FROM_APP\" \
        GIT_CONFIG_COUNT=\"$MYCELIUM_RUNTIME_GIVEN_GIT_CONFIG_COUNT\" exec \"$@\"";
    let wrapper = ["/bin/sh", "-c", script, "sh"].map(Into::into).to_vec();
    for (wrapper, wrapper_saw) in [(Vec::new(), None), (wrapper, Some(""))] {
        let place = Place::new(&json!({}));
        let spec = Spec {
            wrapper,
            environment: [("FROM_APP".to_owned(), "harbour".to_owned())].into(),
            git: [("GIT_CONFIG_COUNT".to_owned(), "7".to_owned())].into(),
            ..place.spec(Start::New)
        };
        let mut log = Log::default();
        let mut agent = place.agents.start(place.chat, spec, None).await.unwrap();
        log.until(&mut agent, is_ready).await;
        close(agent, &mut log).await;

        let saw = |file: &str| fs::read_to_string(place.root.path().join(file)).ok();
        assert_eq!(saw("agent_saw").as_deref(), Some("harbour7"));
        assert_eq!(saw("wrapper_saw").as_deref(), wrapper_saw);
    }
}

#[tokio::test]
async fn an_app_cannot_replace_what_runtime_or_a_login_decides() {
    let place = Place::new(&json!({}));
    let agent = place.spec(Start::New).program;
    let refused = [
        (Harness::ClaudeCode, "ANTHROPIC_BASE_URL"),
        (Harness::ClaudeCode, "CLAUDE_CONFIG_DIR"),
        (Harness::Codex, "CODEX_CONFIG"),
        (Harness::Codex, "OPENAI_API_KEY"),
        (Harness::OpenCode, "XDG_DATA_HOME"),
        (Harness::OpenCode, "BUN_INSPECT_PRELOAD"),
        (Harness::Vibe, "VIBE_PROVIDERS"),
        (Harness::Vibe, "PYTHON_KEYRING_BACKEND"),
        (Harness::Mock, "HOME"),
        (Harness::Mock, "MYCELIUM_RUNTIME_KEY"),
        (Harness::ClaudeCode, "BASH_MAX_TIMEOUT_MS"),
        (Harness::Codex, "DEFAULT_AUTH_REQUEST"),
        (Harness::Codex, "INITIAL_AGENT_MODE"),
        (Harness::OpenCode, "GROQ_BASE_URL"),
        (Harness::Vibe, "vibe_providers"),
        (Harness::Mock, "https_proxy"),
        (Harness::Mock, "NODE_EXTRA_CA_CERTS"),
        (Harness::Mock, "NODE_OPTIONS"),
        (Harness::Mock, "LD_PRELOAD"),
        (Harness::Mock, "PATH"),
        (Harness::Mock, "XDG_CONFIG_HOME"),
        (Harness::Mock, "RUNTIME_KEEPER_FOLDER"),
        (Harness::Mock, "GIT_SSH_COMMAND"),
        (Harness::Mock, "TMPDIR"),
        (Harness::Mock, "A=B"),
        (Harness::Mock, ""),
    ];
    for (harness, name) in refused {
        let spec = Spec {
            harness,
            program: agent.clone(),
            environment: [(name.to_owned(), "harbour".to_owned())].into(),
            ..place.spec(Start::New)
        };
        let failure = place.agents.start(place.chat, spec, None).await;
        let failure = failure.unwrap_err();
        assert!(matches!(failure, StartError::Variable(_)), "{name}");
        let message = failure.to_string();
        assert!(message.contains(name) && !message.contains("harbour"));
    }
}

#[tokio::test]
async fn a_missing_program_is_named_with_what_to_do() {
    let place = Place::new(&json!({}));
    let spec = Spec {
        harness: Harness::ClaudeCode,
        program: Some(Path::new("/nowhere/claude-agent-acp").to_owned()),
        ..place.spec(Start::New)
    };

    let failure = place
        .agents
        .start(place.chat, spec, None)
        .await
        .unwrap_err();

    assert!(matches!(failure, StartError::ProgramMissing(_)));
    let message = failure.to_string();
    assert!(message.contains("Claude Code") && message.contains("/nowhere/claude-agent-acp"));
    assert!(message.contains("Install"));
}

#[tokio::test]
async fn a_provider_the_agent_cannot_use_is_refused() {
    let place = Place::new(&json!({}));
    let spec = |model: Option<&str>, format| Spec {
        harness: Harness::ClaudeCode,
        provider: Some(Provider {
            format,
            address: "http://127.0.0.1:4100".to_owned(),
            key: Key("chat-pass".to_owned()),
        }),
        model: model.map(ModelId::new),
        ..place.spec(Start::New)
    };

    let no_model = spec(None, ApiFormat::AnthropicMessages);
    let failure = place
        .agents
        .start(place.chat, no_model, None)
        .await
        .unwrap_err();
    assert!(matches!(failure, StartError::NoModel));

    let wrong = spec(Some("acme-large"), ApiFormat::OpenaiResponses);
    let failure = place
        .agents
        .start(place.chat, wrong, None)
        .await
        .unwrap_err();
    assert!(matches!(failure, StartError::WrongFormat("Claude Code", _)));
}

#[tokio::test]
async fn an_agent_past_its_deadline_is_stopped_or_never_starts() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]] }));
    let passed = Deadline {
        pause_at: Moment::now(),
        stop_at: Moment::now(),
    };
    let hour = Duration::from_secs(3600);
    let later = Deadline {
        pause_at: Moment::now() + hour,
        stop_at: Moment::now() + hour,
    };
    let spec = place.spec(Start::New);
    let refused = place.agents.start(place.chat, spec.clone(), Some(passed));
    assert!(matches!(refused.await, Err(StartError::Keeper(_))));

    let mut log = Log::default();
    let started = place.agents.start(place.chat, spec, Some(later));
    let mut agent = started.await.unwrap();
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;
    drop(agent);

    let reconnected = place.reconnect(log.bookmark.as_ref()).await;
    let mut agent = reconnected.unwrap();
    agent.set_deadline(Some(passed));
    log.until_ended(&mut agent).await;
    assert_eq!(log.ended, Some(ExitCause::Interrupted));
}

#[tokio::test]
async fn a_stop_keeps_its_deadline_after_a_restart() {
    let place = Place::new(&json!({ "turns": [[{ "hang": { "ignore_cancel": true } }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;
    agent.stop();
    log.until(&mut agent, is_cancel).await;
    drop(agent);

    let mut agent = place.reconnect(log.bookmark.as_ref()).await.unwrap();
    log.until_ended(&mut agent).await;

    assert_eq!(log.last_outcome(), &TurnOutcome::Stopped);
}

#[tokio::test]
async fn an_agent_says_what_it_used_for_a_turn_that_goes_on_elsewhere() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]], "tokens": 70 }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;

    agent.close_mid_turn(true);
    agent.prompt(PromptId::generate(), &text("for the next agent"));
    log.until_ended(&mut agent).await;

    assert_eq!(log.unreported_tokens, Some(70));
    assert_eq!(log.count(is_turn_end), 0);
    assert_eq!(log.count(is_withdrawn), 0);
    assert!(!place.has_told_agent("for the next agent"));
}

#[tokio::test]
async fn a_turn_that_goes_on_elsewhere_is_not_stopped_by_a_restart() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]], "tokens": 70 }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;
    agent.close_mid_turn(true);
    log.until(&mut agent, is_cancel).await;
    drop(agent);

    let mut agent = place.reconnect(log.bookmark.as_ref()).await.unwrap();
    log.until_ended(&mut agent).await;

    assert_eq!(log.unreported_tokens, Some(70));
    assert_eq!(log.count(is_turn_end), 0);
    assert_eq!(log.count(is_withdrawn), 0);
}

#[tokio::test]
async fn an_agent_that_does_not_leave_its_turn_is_ended_after_the_deadline() {
    let place = Place::new(&json!({ "turns": [[{ "hang": { "ignore_cancel": true } }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("wait"));
    log.until(&mut agent, is_accepted).await;

    agent.close_mid_turn(true);
    log.until_ended(&mut agent).await;

    assert_eq!(log.ended, Some(ExitCause::Stopped));
    assert_eq!(log.unreported_tokens, None);
    assert_eq!(log.count(is_turn_end), 0);
    assert_eq!(log.count(is_withdrawn), 0);
}

#[tokio::test]
async fn an_agent_without_a_turn_is_closed_without_a_cancel() {
    let place = Place::new(&json!({}));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;

    agent.close_mid_turn(true);
    log.until_ended(&mut agent).await;

    assert_eq!(log.ended, Some(ExitCause::Stopped));
    assert_eq!(log.count(is_cancel), 0);
}

#[tokio::test]
async fn claude_code_is_only_told_to_stop_if_its_session_is_not_resumed() {
    for is_resumed in [true, false] {
        let place = Place::new(&json!({ "turns": [[{ "hang": {} }]], "tokens": 70 }));
        let mut spec = place.spec(Start::New);
        spec.harness = Harness::ClaudeCode;
        let mut log = Log::default();
        let started = place.agents.start(place.chat, spec, None).await;
        let mut agent = started.unwrap();
        log.until(&mut agent, is_ready).await;
        agent.prompt(PromptId::generate(), &text("wait"));
        log.until(&mut agent, is_accepted).await;

        agent.close_mid_turn(is_resumed);
        log.until_ended(&mut agent).await;

        assert_eq!(log.count(is_cancel) == 0, is_resumed);
        let tokens = (!is_resumed).then_some(70);
        assert_eq!(log.unreported_tokens, tokens);
    }
}

#[tokio::test]
async fn a_stop_before_the_agent_is_ready_takes_the_prompt_back() {
    let place = Place::new(&json!({}));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    agent.prompt(PromptId::generate(), &text("never mind"));
    agent.stop();
    log.until(&mut agent, |event| {
        matches!(event, Event::PromptWithdrawn(_))
    })
    .await;
    if log.count(is_ready) == 0 {
        log.until(&mut agent, is_ready).await;
    }

    assert_eq!(agent.pending_prompt(), None);
    assert_eq!(log.count(is_accepted), 0);
    close(agent, &mut log).await;
}

#[tokio::test]
async fn a_prompt_is_pending_until_a_batch_says_what_became_of_it() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    assert_eq!(agent.pending_prompt(), None);
    let stored = log.bookmark.clone();

    let prompt = PromptId::generate();
    agent.prompt(prompt, &text("wait"));
    let mut lost = Log::default();
    while lost.count(is_accepted) == 0 {
        assert_eq!(agent.pending_prompt(), Some(prompt));
        lost.store(agent.next().await.unwrap());
    }

    assert_eq!(agent.pending_prompt(), None);
    drop(agent);

    let mut agent = place.reconnect(stored.as_ref()).await.unwrap();
    assert_eq!(agent.pending_prompt(), Some(prompt));
    log.until(&mut agent, is_accepted).await;
    assert_eq!(agent.pending_prompt(), None);

    agent.prompt(prompt, &text("wait"));
    agent.stop();
    log.until(&mut agent, is_turn_end).await;
    assert_eq!(agent.pending_prompt(), None);
    assert_eq!(log.count(is_accepted), 1);
    close(agent, &mut log).await;
}

#[tokio::test]
async fn the_first_prompt_after_a_move_says_what_changed() {
    for is_interrupted in [false, true] {
        let place = Place::new(&json!({}));
        let mut log = Log::default();
        let chat = ChatId::generate();
        let spec = Spec {
            moved: Some(Moved {
                missing_files: (0..60).map(|number| format!("a\nheron-{number}")).collect(),
            }),
            ..place.spec(Start::New)
        };
        let folder = spec.folder.clone();
        let mut agent = place.agents.start(chat, spec, None).await.unwrap();
        log.until(&mut agent, is_ready).await;

        if is_interrupted {
            agent.continue_prompt(PromptId::generate(), &[]);
        } else {
            agent.prompt(PromptId::generate(), &text("Go on"));
        }

        log.until(&mut agent, is_turn_end).await;
        agent.prompt(PromptId::generate(), &text("And on"));
        log.until(&mut agent, is_turn_end).await;

        let said = log.said();
        assert_eq!(said.matches("This chat was moved").count(), 1, "{said}");
        assert!(said.contains(&folder) && said.contains("\n- a\\nheron-49\n- and 10 more"));
        close(agent, &mut log).await;
    }
}

#[tokio::test]
async fn an_interrupted_turn_in_a_new_session_starts_with_the_summary() {
    let place = Place::new(&json!({}));
    let mut log = Log::default();
    let start = Start::Summarised {
        text: "We were counting sheep.".to_owned(),
        images: Vec::new(),
    };
    let mut agent = place.start(start).await;
    log.until(&mut agent, is_ready).await;

    agent.continue_prompt(PromptId::generate(), &[]);
    log.until(&mut agent, is_turn_end).await;
    agent.prompt(PromptId::generate(), &text("Go on"));
    log.until(&mut agent, is_turn_end).await;

    let said = log.said();
    assert_eq!(said.matches("counting sheep").count(), 1, "{said}");
    assert!(said.find("counting sheep") < said.find("You were interrupted"));
    close(agent, &mut log).await;
}

#[tokio::test]
async fn a_summary_is_no_part_of_the_chat() {
    let place = Place::new(&json!({ "turns": [
        [{ "say": { "text": "One sheep.", "pause_ms": 200 } }],
        [
            { "use_tool": { "title": "Look around", "finishes": true } },
            { "ask": { "title": "Write a file" } },
            { "question": { "message": "How many?" } },
            { "say": { "text": "We counted sheep." } },
        ],
        [{ "say": { "text": "Two sheep." } }],
    ] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.prompt(PromptId::generate(), &text("Count"));
    log.until(&mut agent, is_accepted).await;
    assert_eq!(log.count(is_turn_end), 0);
    agent.summarise(MoveReason::Requested);
    agent.summarise(MoveReason::Requested);
    let summary = log.until_summary(&mut agent).await.unwrap();

    assert!(summary.ends_with("We counted sheep."), "{summary}");
    assert!(summary.contains("Chosen: reject") && summary.contains("Not answered"));
    assert!(!summary.contains("One sheep") && !summary.contains("Look around"));

    agent.prompt(PromptId::generate(), &text("Count on"));
    log.until(&mut agent, is_turn_end).await;
    assert_eq!(log.said(), "One sheep.Two sheep.");
    assert_eq!(log.summary, None);
    assert_eq!((log.count(is_accepted), log.count(is_turn_end)), (2, 2));
    for of_the_summary in [
        "takes over this chat",
        "Look around",
        "Write a file",
        "How many",
    ] {
        assert!(!log.contains(of_the_summary), "{of_the_summary}");
    }

    close(agent, &mut log).await;
}

#[tokio::test]
async fn a_summary_that_was_asked_for_comes_after_a_restart() {
    let place = Place::new(&json!({ "turns": [
        [{ "say": { "text": "We counted many sheep today.", "pause_ms": 500 } }],
    ] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.summarise(MoveReason::Requested);
    place.until_asked_for_summary(&mut agent, &mut log).await;

    drop(agent);

    let mut agent = place.reconnect(log.bookmark.as_ref()).await.unwrap();
    assert_eq!(agent.pending_prompt(), None);
    agent.summarise(MoveReason::Requested);
    let summary = log.until_summary(&mut agent).await.unwrap();
    assert!(
        summary.ends_with("We counted many sheep today."),
        "{summary}"
    );
    assert_eq!(log.count(is_turn_end), 0);
    close(agent, &mut log).await;
    assert_eq!(log.summary, None);
}

#[tokio::test]
async fn each_agent_of_a_chat_writes_its_own_summary() {
    let place = Place::new(&json!({ "turns": [[{ "say": { "text": "Counted." } }]] }));
    for _ in 0..2 {
        let mut log = Log::default();
        let mut agent = place.start(Start::New).await;
        log.until(&mut agent, is_ready).await;
        agent.summarise(MoveReason::Requested);
        assert!(log.until_summary(&mut agent).await.is_ok());
        close(agent, &mut log).await;
    }

    let mut log = Log::default();
    let agent = place.start(Start::New).await;
    close(agent, &mut log).await;
    assert_eq!(log.summary, None);
}

#[tokio::test]
async fn a_summary_that_takes_too_long_takes_no_prompt_with_it() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    log.until(&mut agent, is_ready).await;
    agent.summarise(MoveReason::Requested);
    place.until_asked_for_summary(&mut agent, &mut log).await;

    agent.prompt(PromptId::generate(), &text("heron"));
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(121)).await;
    tokio::time::resume();

    assert_eq!(log.until_summary(&mut agent).await, Err(NoSummary::Stopped));
    if log.count(is_turn_end) == 0 {
        log.until(&mut agent, is_turn_end).await;
    }

    assert_eq!(log.last_outcome(), &TurnOutcome::Finished);
    assert!(log.said().contains("heron"));
    close(agent, &mut log).await;
}

#[tokio::test]
async fn an_agent_that_ends_before_it_is_asked_for_a_summary_says_so() {
    let place = Place::new(&json!({ "turns": [[{ "crash": { "code": 1 } }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    agent.prompt(PromptId::generate(), &text("Count"));
    agent.summarise(MoveReason::Requested);
    log.until_ended(&mut agent).await;
    assert_eq!(log.summary, Some(Err(NoSummary::AgentEnded)));
}

#[tokio::test]
async fn an_agent_that_cannot_write_a_summary_says_so() {
    for (step, has_refusal, end, why) in [
        (json!("usage_limit"), true, None, NoSummary::OutOfUsage),
        (
            json!({ "crash": { "code": 1 } }),
            false,
            Some(ExitCause::Crashed),
            NoSummary::Failed("Exited with code 1".to_owned()),
        ),
    ] {
        let place = Place::new(&json!({ "turns": [
            [{ "say": { "text": "We were" } }, step],
        ] }));
        let mut log = Log::default();
        let mut agent = place.start(Start::New).await;
        agent.summarise(MoveReason::Requested);
        assert_eq!(log.until_summary(&mut agent).await, Err(why));
        assert_eq!((log.has_refusal, log.ended), (has_refusal, end));
        assert_eq!(log.count(is_turn_end), 0);
        close(agent, &mut log).await;
    }
}

#[tokio::test]
async fn a_stop_ends_a_summary_before_and_after_it_has_begun() {
    let place = Place::new(&json!({ "turns": [[{ "hang": {} }]] }));
    let mut log = Log::default();
    let mut agent = place.start(Start::New).await;
    agent.summarise(MoveReason::Requested);
    agent.stop();
    assert_eq!(log.until_summary(&mut agent).await, Err(NoSummary::Stopped));

    agent.summarise(MoveReason::Requested);
    place.until_asked_for_summary(&mut agent, &mut log).await;

    agent.stop();
    assert_eq!(log.until_summary(&mut agent).await, Err(NoSummary::Stopped));
    agent.prompt(PromptId::generate(), &text("heron"));
    log.until(&mut agent, is_turn_end).await;
    assert!(log.said().contains("heron"));
    close(agent, &mut log).await;
}

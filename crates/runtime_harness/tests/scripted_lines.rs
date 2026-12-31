//! What `acp_mock` cannot do, fed in line by line.
#![allow(clippy::unwrap_used)]

use runtime_harness::{
    conversation::{Conversation, Record},
    harness::Harness,
    spec::{ChangedOption, Key, Provider, Spec, Start},
    summary::NoSummary,
};
use runtime_protocol::{
    id::{ModelId, PromptId, SessionId, Timestamp},
    log::{Event, ExitCause, MoveReason, TurnOutcome},
    raw::RawJson,
    settings::{ApiFormat, Percent},
    usage::RefusalReason,
};
use serde_json::{Value, json};

struct Lines {
    spec: Spec,
    conversation: Conversation,
}

impl Lines {
    fn new(harness: Harness, model: Option<&str>) -> Self {
        let spec = Spec {
            harness,
            program: None,
            wrapper: Vec::new(),
            port: None,
            login: None,
            hidden_login: None,
            shared_login: None,
            only_free_models: false,
            model: model.map(ModelId::new),
            effort: Some("high".to_owned()),
            options: Vec::new(),
            instructions: None,
            environment: Default::default(),
            git: Default::default(),
            shared_settings: Default::default(),
            settings: Default::default(),
            provider: None,
            web_search: true,
            folder: "/work".to_owned(),
            start: Start::New,
            moved: None,
            mcp_servers: Vec::new(),
        };
        Self {
            spec,
            conversation: Conversation::default(),
        }
    }

    /// Set up as far as a session with these options.
    fn opened(harness: Harness, model: Option<&str>, options: Value) -> (Self, Vec<Event>) {
        let mut lines = Self::new(harness, model);
        let events = lines.opens(&options);
        (lines, events)
    }

    fn opens(&mut self, options: &Value) -> Vec<Event> {
        self.opens_with(&json!({ "prompt": { "image": {} } }), options)
    }

    fn opens_with(&mut self, session: &Value, options: &Value) -> Vec<Event> {
        assert_eq!(self.sends_itself()["method"], "initialize");
        self.says(json!({ "id": "initialize", "result": {
            "protocolVersion": 2,
            "info": { "name": "agent", "version": "1" },
            "capabilities": { "session": session },
        }}));
        assert_eq!(self.sends_itself()["method"], "session/new");
        self.says(json!({ "id": "open", "result": {
            "sessionId": "s1", "configOptions": options,
        }}))
    }

    fn in_a_turn() -> Self {
        let (mut lines, _) = Self::opened(Harness::Mock, None, json!([]));
        lines.prompts();
        lines.says(json!({ "id": lines.prompt_request(), "result": { "messageId": "m1" } }));
        lines
    }

    fn prompts(&mut self) {
        let content = RawJson::of(&json!([{ "type": "text", "text": "hi" }])).unwrap();
        let message = self.conversation.prompt(&self.spec, prompt(), &content);
        self.sends(message.unwrap().unwrap());
    }

    fn summarises(&self) -> RawJson {
        let reason = MoveReason::Compaction;
        self.conversation.summarise(&self.spec, reason).unwrap()
    }

    fn prompt_request(&self) -> String {
        format!("prompt:{}", prompt())
    }

    fn sends(&mut self, message: RawJson) -> Vec<Event> {
        let record = Record::Input(message.as_str().to_owned());
        self.conversation.observe(&self.spec, record)
    }

    fn sends_itself(&mut self) -> Value {
        let message = self.conversation.next_message(&self.spec).unwrap().unwrap();
        self.sends(message.clone());
        message.read().unwrap()
    }

    fn says(&mut self, mut message: Value) -> Vec<Event> {
        message["jsonrpc"] = "2.0".into();
        let record = Record::Output(message.to_string());
        self.conversation.observe(&self.spec, record)
    }

    fn becomes(&mut self, session: &str, mut state: Value) -> Vec<Event> {
        state["sessionUpdate"] = "state_update".into();
        let params = json!({ "sessionId": session, "update": state });
        self.says(json!({ "method": "session/update", "params": params }))
    }

    fn is_quiet(&self) -> bool {
        self.conversation
            .next_message(&self.spec)
            .unwrap()
            .is_none()
    }
}

fn prompt() -> PromptId {
    "0193a5e0-0000-7000-8000-000000000001".parse().unwrap()
}

fn outcomes(events: &[Event]) -> Vec<&TurnOutcome> {
    let ends = events.iter().filter_map(|event| match event {
        Event::TurnEnded(ended) => Some(&ended.outcome),
        _ => None,
    });
    ends.collect()
}

fn own_turns(events: &[Event]) -> usize {
    let started = |event: &&Event| matches!(event, Event::TurnStarted(_));
    events.iter().filter(started).count()
}

fn used(tokens: u64) -> Value {
    json!({ "usage": { "totalTokens": tokens } })
}

/// The tokens of each turn that ends when the agent becomes idle.
fn tokens_after(lines: &mut Lines, mut end: Value) -> Vec<Option<u64>> {
    end["state"] = "idle".into();
    if end["stopReason"].is_null() {
        end["stopReason"] = "end_turn".into();
    }

    let events = lines.becomes("s1", end);
    let ends = events.iter().filter_map(|event| match event {
        Event::TurnEnded(ended) => Some(ended.tokens),
        _ => None,
    });
    ends.collect()
}

/// The ways to have an agent leave a turn that goes on elsewhere.
type Cancel = fn(&Conversation) -> serde_json::Result<Option<RawJson>>;

const CANCELS: [Cancel; 2] = [Conversation::leave_turn, |conversation| {
    conversation.cut_short(MoveReason::UsageLimit)
}];

fn has_withdrawn(events: &[Event]) -> bool {
    events
        .iter()
        .any(|event| matches!(event, Event::PromptWithdrawn(_)))
}

fn select(category: &str, current: &str, values: &[&str]) -> Value {
    let options: Vec<Value> = values
        .iter()
        .map(|value| json!({ "value": value, "name": value }))
        .collect();
    json!({
        "configId": category, "name": category, "category": category,
        "type": "select", "currentValue": current, "options": options,
    })
}

#[test]
fn the_session_is_ready_once_mode_model_and_effort_are_set() {
    let options = json!([
        select("mode", "default", &["default", "bypassPermissions"]),
        select("model", "small", &["small", "large"]),
    ]);
    let (mut lines, events) = Lines::opened(Harness::ClaudeCode, Some("large"), options.clone());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::SessionReady(_)))
    );

    let mode = lines.sends_itself();
    assert_eq!(mode["params"]["value"], "bypassPermissions");
    lines.says(json!({ "id": "setting", "result": { "configOptions": options } }));
    let model = lines.sends_itself();
    assert_eq!(model["params"]["configId"], "model");
    assert_eq!(model["params"]["value"], "large");
    lines.says(json!({ "id": "setting", "result": { "configOptions": [
        select("thought_level", "low", &["low", "high"]),
    ]}}));
    let effort = lines.sends_itself();
    assert_eq!(effort["params"]["value"], "high");
    let events = lines.says(json!({ "id": "setting", "result": { "configOptions": [] } }));

    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::SessionReady(_)))
    );
    assert!(lines.conversation.can_take_prompt());
}

#[test]
fn a_model_that_is_not_offered_ends_the_agent() {
    let options = json!([select("model", "small", &["small"])]);
    let (mut lines, _) = Lines::opened(Harness::Mock, Some("gone"), options);
    assert!(lines.conversation.has_failed());
    assert!(lines.is_quiet());

    let exited = Record::Exited {
        cause: ExitCause::Stopped,
        detail: "signal 15".to_owned(),
    };
    let events = lines.conversation.observe(&lines.spec, exited);

    assert_eq!(lines.conversation.ended(), Some(ExitCause::ModelNotOffered));
    let [Event::AgentExited(exited)] = &events[..] else {
        panic!("only the exit: {events:?}");
    };
    assert_eq!(exited.cause, ExitCause::ModelNotOffered);
    assert!(exited.detail.contains("gone"));
}

#[test]
fn a_question_waits_for_a_person_and_is_answered_once() {
    let mut lines = Lines::in_a_turn();
    let question = json!({ "jsonrpc": "2.0", "id": 7, "method": "elicitation/create", "params": {
        "sessionId": "s1", "mode": "form", "message": "Which one?",
        "requestedSchema": { "type": "object", "properties": {} },
    }});
    lines.says(question.clone());
    assert!(lines.is_quiet());

    let request = RawJson::parse(question.to_string()).unwrap();
    let result = RawJson::of(&json!({ "action": "decline" })).unwrap();
    let answer = lines
        .conversation
        .answer(&request, &result)
        .unwrap()
        .unwrap();
    assert_eq!(answer.read::<Value>().unwrap()["id"], 7);
    lines.sends(answer);

    assert_eq!(lines.conversation.answer(&request, &result).unwrap(), None);
}

#[test]
fn a_stop_cancels_an_open_question() {
    let mut lines = Lines::in_a_turn();
    lines.says(json!({ "id": 7, "method": "elicitation/create", "params": {} }));
    let stop = lines.conversation.stop().unwrap().unwrap();
    lines.sends(stop);

    assert_eq!(lines.sends_itself()["result"]["action"], "cancel");
    assert!(lines.is_quiet());
}

#[test]
fn a_question_left_open_by_its_turn_is_cancelled() {
    let mut lines = Lines::in_a_turn();
    let question = json!({
        "jsonrpc": "2.0", "id": 7, "method": "elicitation/create", "params": {},
    });
    lines.says(question.clone());
    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);

    let request = RawJson::parse(question.to_string()).unwrap();
    let result = RawJson::of(&json!({ "action": "decline" })).unwrap();
    assert_eq!(lines.conversation.answer(&request, &result).unwrap(), None);

    let saved = RawJson::of(&lines.conversation).unwrap();
    lines.conversation = saved.read().unwrap();
    let answer = lines.sends_itself();
    assert_eq!(answer["id"], 7);
    assert_eq!(answer["result"]["action"], "cancel");
    assert!(lines.is_quiet());
}

#[test]
fn a_question_between_turns_stays_open() {
    let mut lines = Lines::in_a_turn();
    let idle = json!({ "state": "idle", "stopReason": "end_turn" });
    lines.becomes("s1", idle.clone());
    lines.says(json!({ "id": 7, "method": "elicitation/create", "params": {} }));
    assert!(lines.is_quiet());

    lines.becomes("s1", json!({ "state": "running" }));
    lines.becomes("s1", idle);
    assert!(lines.is_quiet());
}

#[test]
fn a_request_the_agent_takes_back_is_closed() {
    let mut lines = Lines::in_a_turn();
    lines.says(json!({ "id": 7, "method": "elicitation/create", "params": {} }));
    lines.says(json!({ "method": "$/cancel_request", "params": { "requestId": 7 } }));

    assert_eq!(lines.sends_itself()["error"]["code"], -32800);
    assert!(lines.is_quiet());
}

#[test]
fn a_request_runtime_does_not_support_is_refused() {
    let mut lines = Lines::in_a_turn();
    lines.says(json!({ "id": "x", "method": "fs/read_text_file", "params": {} }));

    let refusal = lines.sends_itself();
    assert_eq!(refusal["id"], "x");
    assert_eq!(refusal["error"]["code"], -32601);
}

#[test]
fn a_usage_limit_says_when_it_resets() {
    let mut lines = Lines::in_a_turn();
    let error = json!({ "code": -32003, "message": "Limit reached", "data": {
        "resetsAt": "1970-01-01T00:00:05Z",
    }});
    let events = lines.becomes(
        "s1",
        json!({
            "state": "idle", "stopReason": "error", "error": error,
        }),
    );

    let resets_at = Some(Timestamp(5000));
    assert_eq!(outcomes(&events), [&TurnOutcome::OutOfUsage { resets_at }]);
}

#[test]
fn a_limit_without_a_reset_time_uses_the_last_reading() {
    let mut lines = Lines::in_a_turn();
    let events = lines.says(
        json!({ "method": "quota/status_update", "params": { "pools": [{
            "poolId": "plan", "meters": [
                { "meterId": "week", "status": "ok", "resetsAt": "1970-01-01T00:00:09Z" },
                { "meterId": "hours", "status": "exceeded", "usedPercent": 100,
                  "resetsAt": "1970-01-01T00:00:05Z" },
            ],
        }]}}),
    );
    assert_eq!(events, [], "a reading is not part of the chat");
    let windows = lines.conversation.usage().unwrap();
    assert_eq!(windows.len(), 1, "a window without a value says nothing");
    assert_eq!(windows[0].used, Percent::whole(100));

    let error = json!({ "code": -32003, "message": "Limit reached" });
    let events = lines.becomes(
        "s1",
        json!({
            "state": "idle", "stopReason": "error", "error": error,
        }),
    );

    let resets_at = Some(Timestamp(5000));
    assert_eq!(outcomes(&events), [&TurnOutcome::OutOfUsage { resets_at }]);
}

#[test]
fn a_prompt_refused_for_usage_stays_queued() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.prompts();
    let error = json!({ "code": -32003, "message": "Limit reached" });
    let events = lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    assert_eq!(outcomes(&events).len(), 1);
    assert!(!has_withdrawn(&events));
}

#[test]
fn a_prompt_refused_for_another_reason_leaves_the_queue() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.prompts();
    let error = json!({ "code": -32602, "message": "Unsupported image" });
    let events = lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    assert!(has_withdrawn(&events));
    assert!(matches!(
        outcomes(&events)[..],
        [TurnOutcome::Failed { .. }]
    ));
}

#[test]
fn a_summary_waits_for_the_turn_and_for_an_option() {
    let mut lines = Lines::in_a_turn();
    assert!(!lines.conversation.can_summarise());
    lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert!(lines.conversation.can_summarise());

    let value = RawJson::of(&"plan").unwrap();
    let change = lines.conversation.set_option("mode", &value).unwrap();
    lines.sends(change);
    assert!(!lines.conversation.can_summarise());
    lines.says(json!({ "id": "option", "result": { "configOptions": [] } }));
    assert!(lines.conversation.can_summarise());
}

#[test]
fn a_summary_leaves_an_earlier_question_and_changed_options_in_the_chat() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.says(json!({ "id": 7, "method": "elicitation/create", "params": {} }));
    let request = lines.summarises();
    lines.sends(request);
    assert!(lines.is_quiet());

    let update = |kind: &str| {
        json!({ "method": "session/update", "params": { "sessionId": "s1", "update": {
            "sessionUpdate": kind, "configOptions": [],
        }}})
    };
    assert_eq!(lines.says(update("config_option_update")).len(), 1);
    assert_eq!(lines.says(update("plan")).len(), 0);
}

fn image(data: &str) -> Value {
    json!({ "type": "image", "data": data, "mimeType": "image/png" })
}

fn blocks_sent(lines: &mut Lines, content: &Value) -> Vec<Value> {
    let content = RawJson::of(content).unwrap();
    let message = lines.conversation.prompt(&lines.spec, prompt(), &content);
    let message = message.unwrap().unwrap();
    lines.sends(message.clone());
    let sent: Value = message.read().unwrap();
    sent["params"]["prompt"].as_array().unwrap().clone()
}

fn with_earlier_images() -> Lines {
    let mut lines = Lines::new(Harness::Mock, None);
    let images = ["b25l", "dHdv"].map(|data| RawJson::of(&image(data)).unwrap());
    lines.spec.start = Start::Summarised {
        text: "Before".to_owned(),
        images: images.into(),
    };
    lines
}

#[test]
fn earlier_images_follow_the_summary_until_a_prompt_with_them_is_refused() {
    let mut lines = with_earlier_images();
    lines.opens(&json!([]));
    let new = image("bmV3");
    let sent = blocks_sent(&mut lines, &json!([new]));
    assert_eq!(sent[0]["text"], "Before");
    assert_eq!(sent[1..], [image("b25l"), image("dHdv"), new.clone()]);
    assert_eq!(lines.conversation.take_images_left_out(), 0);

    let error = json!({ "code": -32600, "message": "No image input" });
    let refusal = json!({ "id": lines.prompt_request(), "error": error });
    let events = lines.says(refusal.clone());
    assert!(!has_withdrawn(&events) && outcomes(&events).is_empty());
    assert_eq!(lines.conversation.pending_prompt(), None);
    let sent = blocks_sent(&mut lines, &json!([new]));
    assert_eq!(sent[0]["text"], "Before");
    assert!(sent[1..3].iter().all(|block| block["type"] == "text"));
    assert_eq!(sent[3..], [new]);
    assert_eq!(lines.conversation.take_images_left_out(), 2);

    let events = lines.says(refusal);
    assert!(has_withdrawn(&events));
}

#[test]
fn the_log_has_no_image_data_of_a_prompt_a_second_time() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    let content = json!([image("aGVyb24="), { "type": "text", "text": "Like this" }]);
    let prompt = lines
        .conversation
        .prompt(&lines.spec, prompt(), &RawJson::of(&content).unwrap());
    let mut events = lines.sends(prompt.unwrap().unwrap());
    let update = |update: Value| json!({ "method": "session/update", "params": { "sessionId": "s1", "update": update } });
    events.extend(lines.says(update(json!({
        "sessionUpdate": "user_message", "messageId": "m1", "content": content,
    }))));
    events.extend(lines.says(update(json!({
        "sessionUpdate": "user_message_chunk", "messageId": "m1", "content": image("aGVyb24="),
    }))));

    assert_eq!(events.len(), 3);
    for event in &events {
        let logged = event.data().unwrap();
        let logged = logged.as_str();
        assert!(!logged.contains("aGVyb24="), "{logged}");
        assert!(logged.contains("image/png"), "{logged}");
    }

    let drawn = lines.says(update(json!({
        "sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": image("aGVyb24="),
    })));
    assert!(drawn[0].data().unwrap().as_str().contains("aGVyb24="));
}

#[test]
fn an_agent_that_takes_no_images_is_given_none() {
    let mut lines = with_earlier_images();
    lines.opens_with(&json!({}), &json!([]));
    let sent = blocks_sent(&mut lines, &json!([image("bmV3")]));
    assert!(sent.iter().all(|block| block["type"] == "text"));
    assert_eq!(lines.conversation.take_images_left_out(), 3);
    assert_eq!(lines.conversation.take_images_left_out(), 0);
}

#[test]
fn an_expired_login_ends_the_agent_as_signed_out() {
    let mut lines = Lines::in_a_turn();
    let error = json!({ "code": -32000, "message": "Sign in again" });
    lines.becomes(
        "s1",
        json!({ "state": "idle", "stopReason": "error", "error": error }),
    );

    assert!(lines.conversation.has_failed());
}

#[test]
fn a_child_session_does_not_end_the_turn() {
    let mut lines = Lines::in_a_turn();
    let events = lines.becomes(
        "child",
        json!({ "state": "idle", "stopReason": "end_turn" }),
    );
    assert_eq!(outcomes(&events), [] as [&TurnOutcome; 0]);

    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);
}

#[test]
fn a_turn_the_agent_starts_by_itself_is_seen() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    let events = lines.becomes("s1", json!({ "state": "idle" }));
    assert_eq!(outcomes(&events), [] as [&TurnOutcome; 0]);

    let events = lines.becomes("s1", json!({ "state": "running" }));
    assert_eq!(own_turns(&events), 1);
    let events = lines.becomes("s1", json!({ "state": "running" }));
    assert_eq!(own_turns(&events), 0);
    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);
}

#[test]
fn a_turn_that_a_prompt_starts_is_not_the_agents_own() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.prompts();

    let events = lines.becomes("s1", json!({ "state": "running" }));
    assert_eq!(own_turns(&events), 0);
}

#[test]
fn a_line_that_is_not_json_is_ignored() {
    let mut lines = Lines::in_a_turn();
    let record = Record::Output("Warning: something".to_owned());
    assert_eq!(lines.conversation.observe(&lines.spec, record), []);
}

#[test]
fn a_turn_cut_off_by_the_machine_is_not_over() {
    let mut lines = Lines::in_a_turn();
    let lost = Record::Exited {
        cause: ExitCause::Interrupted,
        detail: "The machine went down".to_owned(),
    };
    let events = lines.conversation.observe(&lines.spec, lost);

    assert!(
        matches!(&events[..], [Event::AgentExited(exited)] if exited.cause == ExitCause::Interrupted)
    );
    assert_eq!(lines.conversation.ended(), Some(ExitCause::Interrupted));
}

#[test]
fn a_prompt_that_was_stopped_before_it_was_accepted_leaves_the_queue() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.prompts();
    let stop = lines.conversation.stop().unwrap().unwrap();
    lines.sends(stop);
    let killed = Record::Exited {
        cause: ExitCause::Stopped,
        detail: "Stopped by Runtime".to_owned(),
    };
    let events = lines.conversation.observe(&lines.spec, killed);

    assert!(has_withdrawn(&events));
    assert_eq!(outcomes(&events), [&TurnOutcome::Stopped]);
}

#[test]
fn a_reading_says_which_models_a_window_limits() {
    let options = json!([select(
        "model",
        "opus[1m]",
        &["opus[1m]", "sonnet", "haiku"]
    )]);
    let (mut lines, _) = Lines::opened(Harness::ClaudeCode, None, options);
    lines.says(
        json!({ "method": "quota/status_update", "params": { "pools": [
            { "poolId": "plan", "meters": [
                { "meterId": "five_hour", "usedPercent": 12.5, "window": "PT5H" },
                { "meterId": "seven_day", "usedPercent": 40, "window": "P7D",
                  "resetsAt": "1970-01-01T00:00:09Z" },
            ]},
            { "poolId": "seven_day_opus", "label": "Opus weekly", "meters": [
                { "meterId": "seven_day", "usedPercent": 100, "window": "P7D" },
            ]},
            { "poolId": "extra_usage", "meters": [
                { "meterId": "monthly_cap", "status": "exceeded" },
            ]},
        ]}}),
    );

    let hour = 60 * 60 * 1000;
    let windows = lines.conversation.usage().unwrap().iter();
    let windows: Vec<_> = windows
        .map(|it| {
            let model = it.model.as_ref().map(ModelId::as_str);
            (model, it.length_ms, it.used, it.resets_at)
        })
        .collect();
    assert_eq!(
        windows,
        [
            (None, Some(5 * hour), Percent(1250), None),
            (None, Some(168 * hour), Percent(4000), Some(Timestamp(9000))),
            (Some("opus[1m]"), Some(168 * hour), Percent(10000), None),
        ]
    );
}

#[test]
fn a_refusal_for_one_model_leaves_the_others_usable() {
    let options = json!([select("model", "opus", &["opus", "sonnet"])]);
    let (mut lines, _) = Lines::opened(Harness::ClaudeCode, Some("opus"), options);
    lines.prompts();
    let error = json!({ "code": -32003, "message": "Limit reached", "data": {
        "poolId": "seven_day_opus", "resetsAt": "1970-01-01T00:00:05Z",
    }});
    lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    let refusal = lines.conversation.take_refusal().unwrap();
    assert_eq!(refusal.model, Some(ModelId::new("opus")));
    assert_eq!(refusal.reason, RefusalReason::UsedUp);
    assert_eq!(refusal.until, Some(Timestamp(5000)));
    assert_eq!(lines.conversation.take_refusal(), None);
}

#[test]
fn an_internal_error_about_credits_means_the_whole_account_is_used_up() {
    let options = json!([select("model", "large", &["large", "small"])]);
    let (mut lines, _) = Lines::opened(Harness::Codex, Some("large"), options);
    lines.prompts();
    let message = "Your workspace is out of credits. \
        Ask your workspace owner to refill in order to continue.";
    let error = json!({ "code": -32603, "message": message });
    let events = lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    let refusal = lines.conversation.take_refusal().unwrap();
    assert_eq!(refusal.model, None);
    assert_eq!(refusal.reason, RefusalReason::UsedUp);
    assert_eq!(refusal.until, None);
    let resets_at = None;
    assert_eq!(outcomes(&events), [&TurnOutcome::OutOfUsage { resets_at }]);
    assert!(!has_withdrawn(&events), "another account can take it");
}

#[test]
fn a_turn_that_ends_without_credits_is_out_of_usage() {
    let mut lines = Lines::in_a_turn();
    let message = "Your workspace is out of credits. \
        Ask your workspace owner to refill in order to continue.";
    let error = json!({ "code": -32603, "message": message });
    let events = lines.becomes(
        "s1",
        json!({
            "state": "idle", "stopReason": "error", "error": error,
        }),
    );

    let resets_at = None;
    assert_eq!(outcomes(&events), [&TurnOutcome::OutOfUsage { resets_at }]);
}

#[test]
fn a_turn_that_ends_at_a_spend_cap_is_out_of_usage() {
    let mut lines = Lines::in_a_turn();
    let message = "You hit your spend cap set by the owner of your workspace. \
        Ask an owner to increase your spend cap to continue.";
    let error = json!({ "code": -32603, "message": message });
    let events = lines.becomes(
        "s1",
        json!({
            "state": "idle", "stopReason": "error", "error": error,
        }),
    );

    let resets_at = None;
    assert_eq!(outcomes(&events), [&TurnOutcome::OutOfUsage { resets_at }]);
}

#[test]
fn an_error_with_its_own_code_keeps_its_meaning_whatever_it_says() {
    let mut lines = Lines::in_a_turn();
    let error = json!({ "code": -32602, "message": "Unknown command: out of credits" });
    let events = lines.becomes(
        "s1",
        json!({
            "state": "idle", "stopReason": "error", "error": error,
        }),
    );

    assert_eq!(lines.conversation.take_refusal(), None);
    assert!(matches!(
        outcomes(&events)[..],
        [TurnOutcome::Failed { .. }]
    ));
}

#[test]
fn too_many_requests_are_not_a_used_up_account() {
    let (mut lines, _) = Lines::opened(Harness::ClaudeCode, None, json!([]));
    lines.prompts();
    let error = json!({ "code": -32603, "message": "Slow down", "data": {
        "errorKind": "rate_limit",
    }});
    let events = lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    let refusal = lines.conversation.take_refusal().unwrap();
    assert_eq!(refusal.reason, RefusalReason::TooFast);
    assert!(matches!(
        outcomes(&events)[..],
        [TurnOutcome::Failed { .. }]
    ));
    assert!(!has_withdrawn(&events), "it can be tried again");
}

#[test]
fn a_person_can_change_an_option_and_a_refusal_changes_nothing() {
    let options = json!([select("model", "small", &["small", "large"])]);
    let (mut lines, events) = Lines::opened(Harness::Mock, None, options);
    let setup = events.iter().find_map(|event| match event {
        Event::SessionReady(ready) => Some(ready.setup.read::<Value>().unwrap()),
        _ => None,
    });
    assert_eq!(setup.unwrap()["configOptions"][0]["currentValue"], "small");

    let value = RawJson::of(&"large").unwrap();
    let change = lines.conversation.set_option("model", &value).unwrap();
    let params = &change.read::<Value>().unwrap()["params"];
    assert_eq!(
        *params,
        json!({ "sessionId": "s1", "configId": "model", "type": "id", "value": "large" })
    );
    lines.sends(change);
    assert!(!lines.conversation.can_change_option());

    let error = json!({ "code": -32602, "message": "Not now" });
    lines.says(json!({ "id": "option", "error": error }));
    assert!(lines.conversation.can_change_option());
    assert!(!lines.conversation.has_failed());
}

fn change(option: &str, value: Value) -> ChangedOption {
    ChangedOption {
        option: option.to_owned(),
        value: RawJson::of(&value).unwrap(),
    }
}

/// Answers every setting with these options, except for the refused values.
fn settings_until_quiet(lines: &mut Lines, options: &Value, refused: &[&str]) -> Vec<Value> {
    let mut values = Vec::new();
    while let Some(setting) = lines.conversation.next_message(&lines.spec).unwrap() {
        lines.sends(setting.clone());
        let value = setting.read::<Value>().unwrap()["params"]["value"].clone();
        let is_refused = value.as_str().is_some_and(|it| refused.contains(&it));
        lines.says(if is_refused {
            json!({ "id": "setting", "error": { "code": -32602, "message": "Not now" } })
        } else {
            json!({ "id": "setting", "result": { "configOptions": options } })
        });
        values.push(value);
    }

    values
}

#[test]
fn what_a_person_changed_comes_after_the_spec_and_the_model_before_the_effort() {
    let options = json!([
        select("mode", "default", &["default", "bypassPermissions", "plan"]),
        select("model", "none", &["small", "large"]),
        select("thought_level", "low", &["low", "high", "max"]),
        { "configId": "fast", "name": "fast", "type": "boolean", "currentValue": false },
    ]);
    let mut lines = Lines::new(Harness::ClaudeCode, Some("small"));
    lines.spec.options = vec![
        change("mode", json!("plan")),
        change("removed", json!("x")),
        change("thought_level", json!("max")),
        change("fast", json!(true)),
        change("model", json!("large")),
    ];
    lines.opens(&options);

    let values = settings_until_quiet(&mut lines, &options, &["plan"]);

    assert_eq!(
        json!(values),
        json!([
            "bypassPermissions",
            "small",
            "large",
            "high",
            "max",
            "plan",
            true
        ])
    );
    assert!(lines.conversation.can_take_prompt());
}

#[test]
fn a_persons_model_replaces_one_that_is_gone_unless_it_is_refused() {
    let options = json!([select("model", "small", &["small", "large"])]);
    for (refused, is_ready) in [(&[][..], true), (&["large"][..], false)] {
        let mut lines = Lines::new(Harness::ClaudeCode, Some("gone"));
        lines.spec.options = vec![change("model", json!("large"))];
        lines.opens(&options);

        let values = settings_until_quiet(&mut lines, &options, refused);

        assert_eq!(json!(values), json!(["large"]));
        assert_eq!(lines.conversation.can_take_prompt(), is_ready);
        assert_eq!(lines.conversation.has_failed(), !is_ready);
    }
}

#[test]
fn an_agent_on_a_provider_stays_on_its_model() {
    let options = |current: &str| {
        json!([
            select("model", current, &["acme-large", "own"]),
            select("agent", "default", &["default", "mine"]),
        ])
    };
    let on_a_provider = || {
        let mut lines = Lines::new(Harness::Vibe, Some("acme-large"));
        lines.spec.provider = Some(Provider {
            format: ApiFormat::OpenaiResponses,
            address: "http://127.0.0.1:4100".to_owned(),
            key: Key("chat-pass".to_owned()),
        });
        lines.spec.options = vec![
            change("model", json!("own")),
            change("agent", json!("mine")),
        ];
        lines.opens(&options("own"));
        lines
    };

    let mut lines = on_a_provider();
    let values = settings_until_quiet(&mut lines, &options("acme-large"), &[]);
    assert_eq!(json!(values), json!(["acme-large"]));
    assert!(lines.conversation.can_take_prompt());

    let mut lines = on_a_provider();
    settings_until_quiet(&mut lines, &options("own"), &[]);
    assert!(lines.conversation.has_failed());
}

fn exits(lines: &mut Lines) -> Vec<Event> {
    let gone = Record::Exited {
        cause: ExitCause::Crashed,
        detail: "Exited with code 1".to_owned(),
    };
    lines.conversation.observe(&lines.spec, gone)
}

#[test]
fn a_turn_that_runs_in_a_resumed_session_is_seen() {
    let mut lines = Lines::new(Harness::Mock, None);
    lines.spec.start = Start::Resume(SessionId::new("s1"));
    lines.spec.instructions = Some("For this chat".to_owned());
    lines.spec.settings.main.extra_instructions = Some("For this agent".to_owned());
    lines.sends_itself();
    lines.says(json!({ "id": "initialize", "result": {
        "protocolVersion": 2,
        "info": { "name": "agent", "version": "1" },
        "capabilities": { "session": {} },
    }}));
    let resume = lines.sends_itself();
    assert_eq!(
        resume["params"]["_meta"]["instructions"],
        "For this chat\n\nFor this agent"
    );
    lines.becomes("s1", json!({ "state": "running" }));
    lines.says(json!({ "id": "open", "result": {} }));

    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);
}

#[test]
fn a_vibe_session_loses_its_timers_when_it_is_opened_again() {
    let opened = |harness, start| {
        let mut lines = Lines::new(harness, None);
        lines.spec.start = start;
        lines.sends_itself();
        lines.says(json!({ "id": "initialize", "result": {
            "protocolVersion": 2,
            "info": { "name": "agent", "version": "1" },
            "capabilities": { "session": {} },
        }}));
        lines.sends_itself();
        lines.says(json!({ "id": "open", "result": { "sessionId": "s1" } }));
        lines
    };
    let resumed = || Start::Resume(SessionId::new("s1"));
    assert!(opened(Harness::Vibe, Start::New).is_quiet());
    assert!(opened(Harness::Codex, resumed()).is_quiet());

    let error = json!({ "code": -32601, "message": "Method not found" });
    for answer in [
        json!({ "result": { "count": 1 } }),
        json!({ "error": error }),
    ] {
        let mut lines = opened(Harness::Vibe, resumed());
        assert!(lines.conversation.can_take_prompt());
        let request = lines.conversation.next_message(&lines.spec);
        let request = request.unwrap().unwrap();
        let sent: Value = request.read().unwrap();
        assert_eq!(sent["method"], "_loops/clear");
        assert_eq!(sent["params"], json!({ "sessionId": "s1" }));
        assert!(lines.sends(request).is_empty());

        let mut answer = answer;
        answer["id"] = sent["id"].clone();
        assert!(lines.says(answer).is_empty());
        assert!(lines.is_quiet() && lines.conversation.can_take_prompt());
        assert!(!lines.conversation.has_failed());
    }
}

#[test]
fn a_prompt_refused_during_a_turn_leaves_the_turn_running() {
    let mut lines = Lines::in_a_turn();
    let second = "0193a5e0-0000-7000-8000-000000000002".parse().unwrap();
    let content = RawJson::of(&json!([{ "type": "text", "text": "and" }])).unwrap();
    let message = lines.conversation.prompt(&lines.spec, second, &content);
    lines.sends(message.unwrap().unwrap());
    let error = json!({ "code": -32602, "message": "Not now" });
    let events = lines.says(json!({ "id": format!("prompt:{second}"), "error": error }));
    assert!(has_withdrawn(&events));
    assert_eq!(outcomes(&events), [] as [&TurnOutcome; 0]);

    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);
}

#[test]
fn a_turn_that_ended_before_its_prompt_was_answered_ends_once() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.prompts();
    lines.becomes("s1", json!({ "state": "running" }));
    let events = lines.becomes("s1", json!({ "state": "idle", "stopReason": "end_turn" }));
    assert_eq!(outcomes(&events).len(), 1);

    let events = exits(&mut lines);
    assert_eq!(outcomes(&events), [] as [&TurnOutcome; 0]);
    assert!(has_withdrawn(&events), "it ran, so it must not run again");
}

#[test]
fn a_private_request_is_refused_and_not_kept() {
    let mut lines = Lines::in_a_turn();
    let request = json!({ "id": 3, "method": "providers/set", "params": { "key": "hunter2" } });
    assert_eq!(lines.says(request), []);
    let kept = serde_json::to_string(&lines.conversation).unwrap();
    assert!(!kept.contains("hunter2"));

    assert_eq!(lines.sends_itself()["error"]["code"], -32601);
}

#[test]
fn an_earlier_prompt_is_not_sent_again() {
    let mut lines = Lines::in_a_turn();
    let second: PromptId = "0193a5e0-0000-7000-8000-000000000002".parse().unwrap();
    let content = RawJson::of(&json!([{ "type": "text", "text": "and" }])).unwrap();
    let message = lines.conversation.prompt(&lines.spec, second, &content);
    lines.sends(message.unwrap().unwrap());
    lines.says(json!({ "id": format!("prompt:{second}"), "result": { "messageId": "m2" } }));

    let again = lines.conversation.prompt(&lines.spec, prompt(), &content);
    assert_eq!(again.unwrap(), None);
}

#[test]
fn an_exhausted_pool_has_a_full_window_even_if_no_meter_says_so() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.says(
        json!({ "method": "quota/status_update", "params": { "pools": [{
            "poolId": "plan", "state": "exhausted", "meters": [
                { "meterId": "hours", "usedPercent": 97 },
                { "meterId": "week", "usedPercent": 40 },
            ],
        }]}}),
    );

    let used: Vec<_> = lines
        .conversation
        .usage()
        .unwrap()
        .iter()
        .map(|it| it.used)
        .collect();
    assert_eq!(used, [Percent::whole(100), Percent::whole(40)]);
}

#[test]
fn a_refusal_that_names_a_limit_only_waits_for_that_one() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.says(
        json!({ "method": "quota/status_update", "params": { "pools": [{
            "poolId": "plan", "meters": [
                { "meterId": "hours", "status": "exceeded", "resetsAt": "1970-01-01T00:00:05Z" },
                { "meterId": "week", "status": "exceeded", "resetsAt": "1970-01-01T00:00:09Z" },
            ],
        }]}}),
    );
    lines.prompts();
    let data = json!({ "poolId": "plan", "meterId": "hours" });
    let error = json!({ "code": -32003, "message": "Limit reached", "data": data });
    lines.says(json!({ "id": lines.prompt_request(), "error": error }));

    let refusal = lines.conversation.take_refusal().unwrap();
    assert_eq!(refusal.until, Some(Timestamp(5000)));
}

#[test]
fn a_key_is_never_shown() {
    let key = Key("chat-pass".to_owned());
    assert!(!format!("{key:?}").contains("chat-pass"));
}

#[test]
fn claude_code_is_told_when_it_may_not_search_the_web() {
    let mut lines = Lines::new(Harness::ClaudeCode, None);
    lines.spec.web_search = false;
    lines.sends_itself();
    lines.says(json!({ "id": "initialize", "result": {
        "protocolVersion": 2,
        "info": { "name": "agent", "version": "1" },
        "capabilities": { "session": {} },
    }}));

    let open = lines.sends_itself();
    let options = &open["params"]["_meta"]["claudeCode"]["options"];
    assert_eq!(options["disallowedTools"], json!(["WebSearch"]));
}

fn reports(lines: &mut Lines, session: &str, mut usage: Value) {
    usage["sessionUpdate"] = "usage_update".into();
    let params = json!({ "sessionId": session, "update": usage });
    lines.says(json!({ "method": "session/update", "params": params }));
}

#[test]
fn a_session_is_as_full_as_its_agent_last_said() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    assert!(!lines.conversation.has_outgrown(0));

    reports(&mut lines, "s1", json!({ "used": 800, "size": 1000 }));
    assert!(lines.conversation.has_outgrown(8_000));
    assert!(!lines.conversation.has_outgrown(8_001));

    reports(&mut lines, "child", json!({ "used": 990, "size": 1000 }));
    assert!(!lines.conversation.has_outgrown(8_001));
    reports(&mut lines, "s1", json!({ "used": 900 }));
    assert!(lines.conversation.has_outgrown(9_000));
    reports(&mut lines, "s1", json!({ "used": null }));
    assert!(!lines.conversation.has_outgrown(0));
    reports(&mut lines, "s1", json!({ "used": 5, "size": 0 }));
    assert!(!lines.conversation.has_outgrown(0));
}

#[test]
fn a_session_that_begins_nearly_full_has_to_grow_before_it_is_shortened_again() {
    let mut lines = with_earlier_images();
    lines.opens(&json!([]));
    lines.prompts();
    lines.says(json!({ "id": lines.prompt_request(), "result": { "messageId": "m1" } }));

    reports(&mut lines, "s1", json!({ "used": 850, "size": 1000 }));
    assert!(!lines.conversation.has_outgrown(8_000));
    reports(&mut lines, "s1", json!({ "used": 924 }));
    assert!(!lines.conversation.has_outgrown(8_000));
    reports(&mut lines, "s1", json!({ "used": 925 }));
    assert!(lines.conversation.has_outgrown(8_000));
    reports(&mut lines, "s1", json!({ "used": 949 }));
    assert!(!lines.conversation.has_outgrown_in_a_turn(9_000));
    reports(&mut lines, "s1", json!({ "used": 950 }));
    assert!(lines.conversation.has_outgrown_in_a_turn(9_000));
}

#[test]
fn a_turn_that_finished_before_it_was_cut_short_can_be_followed_by_a_stopped_one() {
    let mut lines = Lines::in_a_turn();
    let cancel = lines.conversation.cut_short(MoveReason::Compaction);
    lines.sends(cancel.unwrap().unwrap());
    let finished = json!({ "state": "idle", "stopReason": "end_turn" });
    let events = lines.becomes("s1", finished);
    assert_eq!(outcomes(&events), [&TurnOutcome::Finished]);

    lines.becomes("s1", json!({ "state": "running" }));
    let stop = lines.conversation.stop().unwrap().unwrap();
    lines.sends(stop);
    let stopped = json!({ "state": "idle", "stopReason": "cancelled" });
    let events = lines.becomes("s1", stopped);

    assert_eq!(outcomes(&events), [&TurnOutcome::Stopped]);
}

#[test]
fn a_person_can_add_to_what_a_summary_should_hold() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    lines.spec.settings.main.compaction_instructions = Some("Keep the names of herons".to_owned());
    let request = lines.summarises();
    let request: Value = request.read().unwrap();
    let text = request["params"]["prompt"][0]["text"].as_str().unwrap();
    assert!(text.ends_with("\n\nKeep the names of herons"), "{text}");
}

#[test]
fn a_failed_summary_says_why_and_waits_for_the_session_to_grow() {
    for (message, why) in [
        ("prompt is too long: 9 tokens", NoSummary::ContextFull),
        (
            "Overloaded: key abcdefghij0123456789.\nat line 7",
            NoSummary::Failed("Overloaded: key [hidden]".to_owned()),
        ),
    ] {
        let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
        reports(&mut lines, "s1", json!({ "used": 850, "size": 1000 }));
        let request = lines.summarises();
        let id = request.read::<Value>().unwrap()["id"].clone();
        lines.sends(request);
        lines.says(json!({ "id": id, "error": { "code": -32603, "message": message } }));

        let summary = lines.conversation.take_summary().unwrap();
        assert_eq!(summary.reason, MoveReason::Compaction);
        let is_full = why == NoSummary::ContextFull;
        assert_eq!(summary.text, Err(why));
        assert_eq!(lines.conversation.has_outgrown(8_000), is_full);
    }
}

#[test]
fn shortening_is_tried_again_before_a_nearly_full_session_is_full() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    reports(&mut lines, "s1", json!({ "used": 920, "size": 1000 }));
    let request = lines.summarises();
    let id = request.read::<Value>().unwrap()["id"].clone();
    lines.sends(request);
    let error = json!({ "code": -32603, "message": "Overloaded" });
    lines.says(json!({ "id": id, "error": error }));

    reports(&mut lines, "s1", json!({ "used": 959 }));
    assert!(!lines.conversation.has_outgrown(8_000));
    reports(&mut lines, "s1", json!({ "used": 960 }));
    assert!(lines.conversation.has_outgrown(8_000));
    assert!(lines.conversation.has_outgrown(9_500));
}

#[test]
fn a_turn_that_did_not_fit_makes_the_session_full() {
    let mut lines = Lines::in_a_turn();
    let error = json!({ "code": -32603, "message": "Prompt is too long" });
    lines.becomes(
        "s1",
        json!({ "state": "idle", "stopReason": "error", "error": error }),
    );

    assert!(lines.conversation.is_full());
    assert!(lines.conversation.has_outgrown(10_000));
}

#[test]
fn a_turn_cut_short_for_a_summary_does_not_end_and_the_journal_says_why() {
    for harness in [Harness::Mock, Harness::OpenCode] {
        let (mut lines, _) = Lines::opened(harness, None, json!([]));
        lines.prompts();
        lines.says(json!({ "id": lines.prompt_request(), "result": { "messageId": "m1" } }));
        let cancel = lines.conversation.cut_short(MoveReason::UsageLimit);
        lines.sends(cancel.unwrap().unwrap());
        let stopped = json!({ "state": "idle", "stopReason": "cancelled" });
        let events = lines.becomes("s1", stopped);

        assert!(outcomes(&events).is_empty());
        let reason = lines.conversation.summary_reason();
        assert_eq!(reason, Some(MoveReason::UsageLimit));
        assert!(lines.conversation.can_summarise());
    }
}

#[test]
fn a_prompt_given_back_by_an_agent_that_leaves_its_turn_waits_for_the_next_one() {
    for cancel in CANCELS {
        for code in [-32800, -32603] {
            let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
            lines.prompts();
            let message = cancel(&lines.conversation);
            lines.sends(message.unwrap().unwrap());
            assert!(!lines.conversation.is_at_rest());

            let error = json!({ "code": code, "message": "aborted" });
            let events = lines.says(json!({ "id": lines.prompt_request(), "error": error }));

            assert!(outcomes(&events).is_empty());
            assert!(!has_withdrawn(&events));
            assert_eq!(lines.conversation.pending_prompt(), None);
            assert!(lines.conversation.is_at_rest());
        }
    }
}

#[test]
fn an_agent_that_calls_leaving_its_turn_an_error_has_not_ended_it() {
    for cancel in CANCELS {
        let mut lines = Lines::in_a_turn();
        let message = cancel(&lines.conversation);
        lines.sends(message.unwrap().unwrap());

        let mut end = used(70);
        end["stopReason"] = "error".into();
        end["error"] = json!({ "code": -32603, "message": "aborted" });

        assert_eq!(tokens_after(&mut lines, end), []);
        assert_eq!(lines.conversation.unreported_tokens(), Some(70));
    }
}

#[test]
fn only_claude_code_waits_after_a_cancel_that_no_person_asked_for() {
    let logged = |message: RawJson| match &Lines::in_a_turn().sends(message)[..] {
        [Event::AcpMessage(sent)] => sent.message.clone(),
        events => panic!("only the message: {events:?}"),
    };
    let conversation = Lines::in_a_turn().conversation;
    for cancel in CANCELS {
        let message = logged(cancel(&conversation).unwrap().unwrap());
        assert!(Harness::ClaudeCode.waits_after(&message));
        for other in [Harness::Codex, Harness::OpenCode, Harness::Vibe] {
            assert!(!other.waits_after(&message));
        }
    }

    let by_a_person = logged(conversation.stop().unwrap().unwrap());
    assert!(!Harness::ClaudeCode.waits_after(&by_a_person));
    let summary_request = Lines::in_a_turn().summarises();
    assert!(!Harness::ClaudeCode.waits_after(&summary_request));
}

#[test]
fn a_turn_cut_short_with_an_error_goes_on_without_a_summary() {
    let mut lines = Lines::in_a_turn();
    let cancel = lines.conversation.cut_short(MoveReason::UsageLimit);
    lines.sends(cancel.unwrap().unwrap());
    let error = json!({ "code": -32603, "message": "aborted" });
    let failed = json!({ "state": "idle", "stopReason": "error", "error": error });
    assert!(outcomes(&lines.becomes("s1", failed)).is_empty());
    assert!(lines.conversation.can_summarise());

    let request = lines.summarises();
    let id = request.read::<Value>().unwrap()["id"].clone();
    lines.sends(request);
    let events = lines.says(json!({ "id": id, "error": error }));

    assert!(outcomes(&events).is_empty());
    let summary = lines.conversation.take_summary().unwrap();
    assert_eq!(summary.text, Err(NoSummary::Failed("aborted".to_owned())));
}

#[test]
fn what_ends_a_turn_for_another_reason_still_ends_it_while_the_agent_leaves() {
    let error =
        |code: i32| json!({ "stopReason": "error", "error": { "code": code, "message": "no" } });
    for (mut end, is_refused, is_signed_out) in [
        (error(-32000), false, true),
        (error(-32603), true, false),
        (json!({ "stopReason": "max_tokens" }), false, false),
    ] {
        if is_refused {
            end["error"]["message"] = "You have hit your usage limit".into();
        }

        for cancel in CANCELS {
            let mut lines = Lines::in_a_turn();
            let message = cancel(&lines.conversation);
            lines.sends(message.unwrap().unwrap());

            assert_eq!(tokens_after(&mut lines, end.clone()), [None], "{end}");
            assert_eq!(lines.conversation.take_refusal().is_some(), is_refused);
            assert_eq!(lines.conversation.has_failed(), is_signed_out);
        }
    }
}

#[test]
fn a_turn_that_finishes_before_the_agent_leaves_it_has_ended() {
    let mut lines = Lines::in_a_turn();
    let cancel = lines.conversation.leave_turn();
    lines.sends(cancel.unwrap().unwrap());

    assert_eq!(tokens_after(&mut lines, used(70)), [Some(70)]);
    assert_eq!(lines.conversation.unreported_tokens(), None);
    let again = lines.conversation.leave_turn();
    assert!(again.unwrap().is_none());
}

#[test]
fn an_agent_that_exits_when_told_to_leave_its_turn_has_not_crashed() {
    let mut lines = Lines::in_a_turn();
    let cancel = lines.conversation.leave_turn();
    lines.sends(cancel.unwrap().unwrap());

    let events = exits(&mut lines);

    assert!(
        matches!(&events[..], [Event::AgentExited(exited)] if exited.cause == ExitCause::Stopped)
    );
}

#[test]
fn a_turn_says_what_the_agent_used_for_it() {
    let quota = |models: Value| json!({ "quota": { "model_usage": models } });
    let model = |tokens: u64| json!({ "model": "m", "token_count": { "totalTokens": tokens } });
    for (end, tokens) in [
        (json!({ "usage": { "totalTokens": 900 } }), Some(900)),
        (
            json!({
                "usage": { "totalTokens": 900, "cachedReadTokens": 700 },
                "_meta": quota(json!([model(900), model(350)])),
            }),
            Some(1250),
        ),
        (
            json!({ "usage": { "totalTokens": 900 }, "_meta": quota(json!([])) }),
            Some(900),
        ),
        (
            json!({ "usage": { "totalTokens": 0 }, "_meta": quota(json!([])) }),
            None,
        ),
        (json!({}), None),
    ] {
        let mut lines = Lines::in_a_turn();
        assert_eq!(tokens_after(&mut lines, end.clone()), [tokens], "{end}");

        lines.becomes("s1", json!({ "state": "running" }));
        let next = tokens_after(&mut lines, json!({}));
        assert_eq!(next, [None], "a turn is counted once");
    }
}

#[test]
fn what_a_summary_used_counts_for_the_next_turn_of_its_session() {
    let (mut lines, _) = Lines::opened(Harness::Mock, None, json!([]));
    let request = lines.summarises();
    let id = request.read::<Value>().unwrap()["id"].clone();
    lines.sends(request);
    lines.says(json!({ "id": id, "result": { "messageId": "m1" } }));
    lines.becomes("s1", json!({ "state": "running" }));
    assert_eq!(tokens_after(&mut lines, used(400)), []);
    assert_eq!(lines.conversation.unreported_tokens(), Some(400));

    lines.prompts();
    lines.says(json!({ "id": lines.prompt_request(), "result": { "messageId": "m2" } }));
    lines.becomes("s1", json!({ "state": "running" }));
    assert_eq!(tokens_after(&mut lines, used(30)), [Some(430)]);
    assert_eq!(lines.conversation.unreported_tokens(), None);
}

#[test]
fn a_turn_cut_short_for_a_summary_leaves_its_tokens_to_be_counted() {
    let mut lines = Lines::in_a_turn();
    let cancel = lines.conversation.cut_short(MoveReason::UsageLimit);
    lines.sends(cancel.unwrap().unwrap());

    let mut end = used(70);
    end["stopReason"] = "cancelled".into();
    assert_eq!(tokens_after(&mut lines, end), []);
    assert_eq!(lines.conversation.unreported_tokens(), Some(70));
}

#[test]
fn long_instructions_precede_the_first_prompt_and_stay_out_of_events() {
    for harness in [Harness::Vibe, Harness::OpenCode] {
        let mut lines = Lines::new(harness, None);
        let text = "s".repeat(200 * 1024);
        lines.spec.instructions = Some(text.clone());
        lines.spec.settings.main.extra_instructions = Some("Use tabs.".to_owned());
        lines.opens(&json!([]));
        let content = RawJson::of(&json!([{ "type": "text", "text": "hi" }])).unwrap();
        let request = lines.conversation.prompt(&lines.spec, prompt(), &content);
        let request = request.unwrap().unwrap();
        let events = lines.sends(request.clone());
        let logged = events[0].data().unwrap().as_str().to_owned();
        assert!(logged.contains("\"hi\"") && !logged.contains(&text));
        let sent: Value = request.read().unwrap();
        let sent = sent["params"]["prompt"].clone();
        assert_eq!(sent[0]["text"], format!("{text}\n\nUse tabs."));
        assert_eq!(sent[1]["text"], "hi");
        let echo = lines.says(json!({ "method": "session/update", "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "user_message", "messageId": "m1", "content": sent },
        }}));
        let echo = echo[0].data().unwrap().as_str().to_owned();
        assert!(echo.contains("\"hi\"") && !echo.contains(&text));
        let error =
            lines.says(json!({"id":lines.prompt_request(),"error":{"code":-32602,"message":text}}));
        assert!(!format!("{error:?}").contains(&text));
    }
}

#[test]
fn codex_gets_long_instructions_as_its_system_prompt_on_start_and_resume() {
    for start in [Start::New, Start::Resume(SessionId::new("s1"))] {
        let mut lines = Lines::new(Harness::Codex, None);
        let text = "s".repeat(200 * 1024);
        lines.spec.start = start;
        lines.spec.instructions = Some(text.clone());
        lines.spec.settings.main.extra_instructions = Some("Use tabs.".to_owned());
        lines.sends_itself();
        lines.says(json!({ "id": "initialize", "result": {
            "protocolVersion": 2,
            "info": { "name": "agent", "version": "1" },
            "capabilities": { "session": { "systemPrompt": {} } },
        }}));
        let open = lines.sends_itself();
        assert_eq!(
            open["params"]["systemPrompt"],
            json!({
                "mode": "append",
                "content": [{ "type": "text", "text": format!("{text}\n\nUse tabs.") }],
            })
        );
    }
}

#[test]
fn a_codex_that_would_ignore_the_instructions_does_not_open_a_session() {
    let mut lines = Lines::new(Harness::Codex, None);
    lines.spec.instructions = Some("Name no birds".to_owned());
    lines.sends_itself();
    lines.says(json!({ "id": "initialize", "result": {
        "protocolVersion": 2,
        "info": { "name": "agent", "version": "1" },
        "capabilities": { "session": {} },
    }}));

    assert!(lines.conversation.has_failed());
    assert!(lines.is_quiet());
}

#[test]
fn blank_instructions_are_not_sent() {
    let mut lines = Lines::new(Harness::Vibe, None);
    lines.spec.instructions = Some("\n".to_owned());
    lines.spec.settings.main.extra_instructions = Some(String::new());
    lines.opens(&json!([]));
    let sent = blocks_sent(&mut lines, &json!([{ "type": "text", "text": "hi" }]));
    assert_eq!(sent.len(), 1);
}

#[test]
fn a_title_that_an_agent_made_from_its_instructions_is_left_out() {
    let title = |instructions: Option<&str>| {
        let mut lines = Lines::new(Harness::Vibe, None);
        lines.spec.instructions = instructions.map(str::to_owned);
        lines.opens(&json!([]));
        let events = lines.says(json!({ "method": "session/update", "params": {
            "sessionId": "s1",
            "update": { "sessionUpdate": "session_info_update", "title": "Name no birds" },
        }}));
        let update: Value = events[0].data().unwrap().read().unwrap();
        update.pointer("/message/params/update/title").cloned()
    };

    assert_eq!(title(Some("Name no birds at all")), None);
    assert_eq!(title(None), Some("Name no birds".into()));
}

#[test]
fn an_exit_that_quotes_the_instructions_hides_them() {
    let quotes = [
        ("# Rules\nNever name \"orion\"", r#"Never name \"orion\""#),
        ("Be brief.\nUse tabs.", r"Be brief.\nUse tabs."),
        ("Say \"hi\"", r#"Say \"hi\""#),
        (
            "Use \"abc123def456ghi789xyz0\" for orion",
            r#"Use \"[hidden]\" for orion"#,
        ),
    ];
    for (instructions, quote) in quotes {
        let mut lines = Lines::in_a_turn();
        lines.spec.instructions = Some(instructions.to_owned());
        let gone = Record::Exited {
            cause: ExitCause::Crashed,
            detail: format!(r#"Exited with code 1: {{"text":"{quote}"}}"#),
        };
        let events = lines.conversation.observe(&lines.spec, gone);

        assert_eq!(
            outcomes(&events),
            [&TurnOutcome::Failed {
                message: r#"Exited with code 1: {"text":"[hidden]"}"#.to_owned()
            }]
        );
    }
}

#[test]
fn idle_errors_hide_instructions_in_the_update_and_the_failed_turn() {
    let mut lines = Lines::in_a_turn();
    lines.spec.instructions = Some("private words".to_owned());
    let error =
        json!({"code":-32602,"message":"Rejected private words","data":{"reason":"private words"}});
    let events = lines.becomes(
        "s1",
        json!({"state":"idle","stopReason":"error","error":error}),
    );

    assert_eq!(
        outcomes(&events),
        [&TurnOutcome::Failed {
            message: "Rejected [hidden]".to_owned()
        }]
    );
    for event in events {
        assert!(!event.data().unwrap().as_str().contains("private words"));
    }
}

#[test]
fn an_error_that_quotes_one_line_of_the_instructions_hides_it() {
    let mut lines = Lines::in_a_turn();
    lines.spec.instructions = Some("# Rules\nNever name the orion project\nBe brief".to_owned());
    let error = json!({"code":-32602,"message":"Bad line: Never name the orion project"});
    let events = lines.becomes(
        "s1",
        json!({"state":"idle","stopReason":"error","error":error}),
    );

    assert_eq!(
        outcomes(&events),
        [&TurnOutcome::Failed {
            message: "Bad line: [hidden]".to_owned()
        }]
    );
}

#[test]
fn errors_hide_the_variables_of_an_app() {
    let given = [("TOKEN", "harbour"), ("DEBUG", "1")];
    let given = given.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mut lines = Lines::in_a_turn();
    lines.spec.environment = given.clone().into();
    let error = json!({ "code": -32602, "message": "Bad token harbour in line 1" });
    let events = lines.becomes(
        "s1",
        json!({ "state": "idle", "stopReason": "error", "error": error }),
    );
    let hidden = |message: &str| TurnOutcome::Failed {
        message: message.to_owned(),
    };
    assert_eq!(outcomes(&events), [&hidden("Bad token [hidden] in line 1")]);

    let mut lines = Lines::in_a_turn();
    lines.spec.environment = given.into();
    let gone = Record::Exited {
        cause: ExitCause::Crashed,
        detail: "Exited with code 1: bad token harbour".to_owned(),
    };
    let events = lines.conversation.observe(&lines.spec, gone);
    assert_eq!(
        outcomes(&events),
        [&hidden("Exited with code 1: bad token [hidden]")]
    );
}

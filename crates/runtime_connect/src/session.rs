//! What one open chat looks like from the app, worked out from its log.

use std::collections::{BTreeMap, HashMap, HashSet};

use runtime_protocol::{
    command::{CommandError, ErrorReason, RunningTurn},
    id::{ChatId, Mark, Position, PromptId},
    log::{AcpSide, AgentExited, Entry, Event, ExitCause, TurnOutcome, WithdrawnBy},
    raw::RawJson,
};
use serde_json::{Value, json};

use crate::{
    app::{
        App, CANCELLED, Failure, INTERNAL_ERROR, INVALID_PARAMS, Message, QUOTA_EXCEEDED,
        SESSION_NOT_FOUND,
    },
    v1,
};

/// A JSON object whose values stay byte for byte as they arrived.
pub type Fields = BTreeMap<String, RawJson>;

/// The ACP version the app speaks.
pub enum Dialect {
    V1(Box<v1::Translator>),
    V2,
}

/// How the app opened the session.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    New,
    WithHistory,
    WithoutHistory,
}

/// Something the bridge has to do after a session read the log.
pub enum Effect {
    /// Show the app a request that a person has to answer.
    Ask {
        request: Mark,
        method: String,
        params: RawJson,
    },
    /// Nothing waits for the answer to this request any more.
    StopAsking(Mark),
    Withdraw(PromptId),
    SendAgain {
        prompt: PromptId,
        content: RawJson,
    },
    /// Read the chat's log again from its start.
    FollowAgain,
    StopTurn(RunningTurn),
}

pub struct Session {
    chat: ChatId,
    app: App,
    dialect: Dialect,
    stage: Stage,
    log: Log,
    /// The last entry read.
    read_to: Option<Position>,
    /// The last entry the app has seen the effect of.
    shown_to: Option<Position>,
    /// Entries were replaced, so prompts of this app may be missing.
    may_miss_prompts: bool,
    /// The turn that ran before the entries were replaced.
    running_before: Option<RunningTurn>,
    /// The last pause the app was told about.
    told_pause: Option<Mark>,
    /// Prompts of this app whose turn has not ended, in the order it sent them.
    own_prompts: Vec<OwnPrompt>,
}

/// What the entries read so far say.
struct Log {
    /// The harness's own name for the session.
    agent_session: Option<String>,
    subagents: BTreeMap<String, RawJson>,
    agent_is_starting: bool,
    agent_is_idle: bool,
    commands: Option<Value>,
    options: Option<Value>,
    queued: HashMap<PromptId, RawJson>,
    accepted: HashMap<PromptId, String>,
    withdrawn: HashSet<PromptId>,
    running: Option<RunningTurn>,
    /// An agent works on a turn. Not so while a lost agent is replaced.
    turn_is_open: bool,
    /// Requests to a person without an answer, in the order they were made.
    questions: Vec<Question>,
    pause: Option<Pause>,
    /// Why nothing runs until a person writes again. The app's queued prompts
    /// have not been told.
    failure: Option<Failure>,
}

impl Default for Log {
    fn default() -> Self {
        Self {
            agent_session: None,
            subagents: BTreeMap::new(),
            agent_is_starting: false,
            agent_is_idle: true,
            commands: None,
            options: None,
            queued: HashMap::new(),
            accepted: HashMap::new(),
            withdrawn: HashSet::new(),
            running: None,
            turn_is_open: false,
            questions: Vec::new(),
            pause: None,
            failure: None,
        }
    }
}

enum Stage {
    /// Waits to hear where the history ends. Entries are held until then.
    Following {
        opening: Option<OpenRequest>,
        held: Vec<Entry>,
    },
    /// Reads the history, up to and including `newest`.
    History {
        opening: Option<OpenRequest>,
        newest: Position,
    },
    Live,
}

/// The app's request to open the session, while it has no answer.
struct OpenRequest {
    opening: Opening,
    request: RawJson,
}

struct OwnPrompt {
    prompt: PromptId,
    content: RawJson,
    /// Requests of the app that have no answer.
    requests: Vec<RawJson>,
    accepted: bool,
    cancelled: bool,
}

/// Nothing can run the chat's work at the moment.
struct Pause {
    mark: Mark,
    detail: String,
}

struct Question {
    from: AcpSide,
    /// The ID that whoever asks gave the request.
    id: String,
    mark: Mark,
    method: String,
    params: RawJson,
    shown: bool,
}

impl Session {
    pub fn new(
        chat: ChatId,
        app: App,
        dialect: Dialect,
        opening: Opening,
        request: RawJson,
    ) -> Self {
        Self {
            chat,
            app,
            dialect,
            stage: Stage::Following {
                opening: Some(OpenRequest { opening, request }),
                held: Vec::new(),
            },
            log: Log::default(),
            read_to: None,
            shown_to: None,
            may_miss_prompts: false,
            running_before: None,
            told_pause: None,
            own_prompts: Vec::new(),
        }
    }

    /// Opens the session again and keeps the prompts the app still waits for.
    pub fn continue_from(&mut self, earlier: &mut Self) {
        self.may_miss_prompts = earlier.may_miss_prompts;
        self.running_before = earlier.running();
        self.own_prompts = std::mem::take(&mut earlier.own_prompts);
        for own in &mut self.own_prompts {
            own.accepted = false;
        }
    }

    /// The server follows the chat. Its history ends at `newest`.
    pub fn followed(&mut self, newest: Option<Position>) -> Vec<Effect> {
        let Stage::Following { opening, held } = &mut self.stage else {
            return Vec::new();
        };
        let (opening, held) = (opening.take(), std::mem::take(held));
        let is_new = opening
            .as_ref()
            .is_some_and(|open| open.opening == Opening::New);
        let mut effects = Vec::new();
        match newest {
            Some(newest) if !is_new => self.stage = Stage::History { opening, newest },
            _ => self.finish_reading(opening, &mut effects),
        }

        effects.extend(self.read(held));
        effects
    }

    /// Whether the app still waits for the session to open.
    pub fn is_opening(&self) -> bool {
        match &self.stage {
            Stage::Following { opening, .. } | Stage::History { opening, .. } => opening.is_some(),
            Stage::Live => false,
        }
    }

    pub fn read(&mut self, entries: Vec<Entry>) -> Vec<Effect> {
        if let Stage::Following { held, .. } = &mut self.stage {
            held.extend(entries);
            return Vec::new();
        }

        let mut effects = Vec::new();
        for entry in entries {
            let next = self.read_to.map_or(Position::FIRST, Position::next);
            if entry.position != next {
                continue;
            }

            self.read_to = Some(entry.position);
            self.read_entry(&entry, &mut effects);
            if self.is_shown() {
                self.shown_to = self.read_to;
            }

            if matches!(self.stage, Stage::Live) {
                self.report_failure(&mut effects);
                self.report_pause();
            }

            if let Stage::History { opening, newest } = &mut self.stage
                && entry.position >= *newest
            {
                let opening = opening.take();
                self.finish_reading(opening, &mut effects);
            }
        }

        effects.extend(self.ask());
        effects
    }

    fn ask(&mut self) -> Vec<Effect> {
        if !matches!(self.stage, Stage::Live) {
            return Vec::new();
        }

        let unseen = self.log.questions.iter_mut().filter(|each| !each.shown);
        unseen
            .map(|question| {
                question.shown = true;
                Effect::Ask {
                    request: question.mark,
                    method: question.method.clone(),
                    params: question.params.clone(),
                }
            })
            .collect()
    }

    /// Everything after `to` was replaced. The app cannot take back what it
    /// already shows, so it gets the new entries after it.
    pub fn rewound(&mut self, to: Option<Position>) -> Vec<Effect> {
        self.running_before = self.running();
        let opening = match &mut self.stage {
            Stage::Following { opening, .. } | Stage::History { opening, .. } => opening.take(),
            Stage::Live => None,
        };
        let held = Vec::new();
        self.stage = Stage::Following { opening, held };
        self.log = Log::default();
        self.read_to = None;
        self.shown_to = self.shown_to.min(to);
        self.may_miss_prompts = true;
        if let Dialect::V1(translator) = &mut self.dialect {
            translator.forget();
        }

        for own in &mut self.own_prompts {
            own.accepted = false;
        }

        vec![Effect::FollowAgain]
    }

    fn finish_reading(&mut self, opening: Option<OpenRequest>, effects: &mut Vec<Effect>) {
        self.stage = Stage::Live;
        self.shown_to = self.read_to;
        match opening {
            Some(open) => self.finish_opening(open.opening, &open.request),
            None => {
                self.show_options();
                self.show_commands();
                self.show_state();
            }
        }

        self.report_failure(effects);
        self.report_pause();
        if std::mem::take(&mut self.may_miss_prompts) {
            self.restore_prompts(effects);
        }
    }

    /// Sends the app's prompts that the replaced entries took with them, and
    /// takes back again those it had cancelled.
    fn restore_prompts(&mut self, effects: &mut Vec<Effect>) {
        for own in std::mem::take(&mut self.own_prompts) {
            let prompt = own.prompt;
            let is_queued = self.log.queued.contains_key(&prompt);
            if own.cancelled && !own.accepted {
                if !is_queued {
                    self.answer_cancelled(&own.requests);
                    continue;
                }

                effects.push(Effect::Withdraw(prompt));
            } else if !own.accepted && !is_queued {
                let content = own.content.clone();
                effects.push(Effect::SendAgain { prompt, content });
            }

            self.own_prompts.push(own);
        }
    }

    /// Fails the app's prompts that nothing works on until a person writes again.
    fn report_failure(&mut self, effects: &mut Vec<Effect>) {
        let Some(failure) = self.log.failure.take() else {
            return;
        };
        let queued = &self.log.queued;
        let failed: Vec<OwnPrompt> = self
            .own_prompts
            .extract_if(.., |own| queued.contains_key(&own.prompt))
            .collect();
        let app_was_told_of_success = failed.iter().any(|own| own.requests.is_empty());
        if app_was_told_of_success {
            self.show(&json!({
                "sessionUpdate": "state_update",
                "state": "idle",
                "stopReason": "error",
                "error": failure,
            }));
        }

        for own in failed {
            self.refuse_all(&own.requests, &failure);
            effects.push(Effect::Withdraw(own.prompt));
        }
    }

    /// Says once why the chat waits. Its prompts stay open, because their turn
    /// starts by itself later.
    fn report_pause(&mut self) {
        let Some(pause) = &self.log.pause else {
            return;
        };
        if self.told_pause.replace(pause.mark) == Some(pause.mark) {
            return;
        }

        let notice = json!({
            "sessionUpdate": "notice",
            "severity": "warning",
            "title": "This chat is paused",
            "description": pause.detail,
        });
        let message = json!({
            "sessionUpdate": "agent_message_chunk",
            "messageId": format!("runtime-pause-{}", pause.mark.position.0),
            "content": { "type": "text", "text": pause.detail },
        });
        let understands_notices = match &self.dialect {
            Dialect::V1(translator) => translator.understands_notices(),
            Dialect::V2 => true,
        };
        self.show(if understands_notices {
            &notice
        } else {
            &message
        });
    }

    /// The turn the app sees running.
    fn running(&self) -> Option<RunningTurn> {
        match self.stage {
            Stage::Live => self.log.running,
            Stage::Following { .. } | Stage::History { .. } => self.running_before,
        }
    }

    /// Ends the session, and says why to every request of the app about it.
    pub fn end(&mut self, why: &Failure) -> Vec<Effect> {
        self.refuse_opening(why);
        let effects = self.refuse_waiting_prompts(why);
        for own in std::mem::take(&mut self.own_prompts) {
            self.refuse_all(&own.requests, why);
        }

        effects
    }

    /// Fails what was held until the chat is read again, because the server
    /// that sends its entries is away.
    pub fn server_is_away(&mut self, why: &Failure) -> Vec<Effect> {
        if self.may_miss_prompts {
            self.refuse_waiting_prompts(why)
        } else {
            Vec::new()
        }
    }

    /// The server may have these prompts already, so they are taken back.
    fn refuse_waiting_prompts(&mut self, why: &Failure) -> Vec<Effect> {
        let waiting = self
            .own_prompts
            .extract_if(.., |own| !own.accepted && !own.requests.is_empty());
        let waiting: Vec<OwnPrompt> = waiting.collect();
        waiting
            .into_iter()
            .map(|own| {
                self.refuse_all(&own.requests, why);
                Effect::Withdraw(own.prompt)
            })
            .collect()
    }

    /// Asks again what the app answered, because the answer did not arrive.
    pub fn answer_lost(&mut self, request: Mark) -> Vec<Effect> {
        for question in &mut self.log.questions {
            question.shown &= question.mark != request;
        }

        self.ask()
    }

    /// The app closed. What it was promised to have sent must still go.
    pub fn send_held_prompts(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.may_miss_prompts {
            self.restore_prompts(&mut effects);
        }

        effects
    }

    /// Whether the prompt was taken back, so that the server ignores its ID.
    pub fn was_withdrawn(&self, prompt: PromptId) -> bool {
        self.log.withdrawn.contains(&prompt)
    }

    /// Returns `false` if the prompt needs no sending now.
    pub fn prompt(&mut self, prompt: PromptId, request: RawJson, content: &RawJson) -> bool {
        if let (Dialect::V2, Some(message)) = (&self.dialect, self.log.accepted.get(&prompt)) {
            self.app.answer(&request, json!({ "messageId": message }));
            return false;
        }

        match self.own_prompts.iter_mut().find(|own| own.prompt == prompt) {
            Some(own) => own.requests.push(request),
            None => self.own_prompts.push(OwnPrompt {
                prompt,
                content: content.clone(),
                requests: vec![request],
                accepted: false,
                cancelled: false,
            }),
        }

        !self.may_miss_prompts
    }

    pub fn prompt_refused(&mut self, prompt: PromptId, error: CommandError) -> Vec<Effect> {
        let Some(own) = self.take_own(prompt) else {
            return Vec::new();
        };
        let may_have_arrived = is_uncertain(&error);
        self.refuse_all(&own.requests, &refusal(error));
        may_have_arrived
            .then_some(Effect::Withdraw(prompt))
            .into_iter()
            .collect()
    }

    fn take_own(&mut self, prompt: PromptId) -> Option<OwnPrompt> {
        let index = self
            .own_prompts
            .iter()
            .position(|own| own.prompt == prompt)?;
        Some(self.own_prompts.remove(index))
    }

    /// Stops the work the app sees, and takes back its prompts that still wait.
    pub fn cancel(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        for own in &mut self.own_prompts {
            own.cancelled = true;
            if !own.accepted {
                effects.push(Effect::Withdraw(own.prompt));
            }
        }

        let running_elsewhere = matches!(self.dialect, Dialect::V1(_))
            && !effects.is_empty()
            && self.own_prompts.iter().all(|own| !own.accepted);
        if !running_elsewhere {
            effects.extend(self.running().map(Effect::StopTurn));
        }

        effects
    }

    pub fn cancel_request(&mut self, request: &RawJson) -> Option<Effect> {
        let own = self
            .own_prompts
            .iter_mut()
            .find(|own| !own.accepted && own.requests.contains(request))?;
        own.cancelled = true;
        Some(Effect::Withdraw(own.prompt))
    }

    /// Answers everything the app still waits for. The current turn carries on.
    pub fn close(&mut self) -> Vec<Effect> {
        self.refuse_opening(&Failure::new(CANCELLED, "The session was closed."));
        let mut effects = Vec::new();
        for own in std::mem::take(&mut self.own_prompts) {
            self.answer_cancelled(&own.requests);
            if !own.accepted {
                effects.push(Effect::Withdraw(own.prompt));
            }
        }

        effects
    }

    fn refuse_opening(&mut self, error: &Failure) {
        if let Stage::Following { opening, .. } | Stage::History { opening, .. } = &mut self.stage
            && let Some(open) = opening.take()
        {
            self.app.refuse(&open.request, error);
        }
    }

    fn read_entry(&mut self, entry: &Entry, effects: &mut Vec<Effect>) {
        let event = match entry.read() {
            Ok(Some(event)) => event,
            Ok(None) => return,
            Err(error) => {
                let position = entry.position.0;
                eprintln!("runtime_connect: skipped entry {position}: {error}");
                return;
            }
        };
        match event {
            Event::PromptQueued(queued) => {
                self.log.failure = None;
                self.log.queued.insert(queued.prompt, queued.content);
            }
            Event::PromptWithdrawn(withdrawn) => {
                self.log.queued.remove(&withdrawn.prompt);
                self.log.withdrawn.insert(withdrawn.prompt);
                if self.log.queued.is_empty() {
                    self.log.pause = None;
                }

                if let Some(own) = self.take_own(withdrawn.prompt) {
                    if withdrawn.by == WithdrawnBy::Agent && !own.cancelled {
                        let message = "The agent refused this message. You can send it again.";
                        self.refuse_all(&own.requests, &Failure::new(INTERNAL_ERROR, message));
                    } else {
                        self.answer_cancelled(&own.requests);
                    }
                }
            }
            Event::PromptAccepted(accepted) => {
                self.prompt_accepted(accepted.prompt, accepted.message_id, effects);
            }
            Event::TurnStarted(_) => {
                self.log.failure = None;
                let own = RunningTurn::Own(entry.mark());
                self.log.running.get_or_insert(own);
                self.log.turn_is_open = true;
            }
            Event::SessionReady(ready) => {
                self.log.agent_session = Some(ready.session.as_str().to_owned());
                self.log.agent_is_starting = false;
                self.agent_ready(&ready.setup);
            }
            Event::AcpMessage(message) => {
                self.read_message(entry.mark(), message.from, &message.message, effects);
            }
            Event::TurnEnded(ended) => self.turn_ended(&ended.outcome),
            Event::AgentExited(exited) => {
                self.agent_exited(exited);
                let questions = std::mem::take(&mut self.log.questions);
                effects.extend(questions.iter().filter_map(Question::withdrawn));
            }
            Event::AgentStarting(_) => {
                self.log.agent_is_starting = true;
                self.log.turn_is_open = false;
                self.log.failure = None;
                self.log.pause = None;
            }
            Event::ChatPaused(paused) => {
                self.log.failure = None;
                let detail = paused.detail;
                let is_known = |pause: &Pause| pause.detail == detail;
                if !self.log.pause.as_ref().is_some_and(is_known) {
                    let mark = entry.mark();
                    self.log.pause = Some(Pause { mark, detail });
                }
            }
            Event::ChatCreated(_)
            | Event::TagsChanged(_)
            | Event::LimitsChanged(_)
            | Event::RouteChanged(_)
            | Event::ArchiveChanged(_)
            | Event::ToolAllowed(_)
            | Event::ChatLeaving(_)
            | Event::SummaryWritten(_)
            | Event::ChatNotShortened(_)
            | Event::ImagesLeftOut(_)
            | Event::GitOutOfReach(_)
            | Event::NotEnforced(_)
            | Event::ChatMoved(_)
            | Event::PlaceChanged(_)
            | Event::RepositoryChosen(_)
            | Event::RepositoryCloned(_)
            | Event::AppNoted(_)
            | Event::InputsGiven(_)
            | Event::StopRequested(_) => {}
        }
    }

    /// The answer that opened the agent's session. It arrives after the app has
    /// its own answer if the chat is new, so the app hears of it in updates.
    fn agent_ready(&mut self, setup: &RawJson) {
        let Ok(setup) = setup.read::<Fields>() else {
            return;
        };
        self.log.options = read_field(&setup, "configOptions");
        self.log.commands = read_field(&setup, "availableCommands");
        if matches!(self.stage, Stage::Live) {
            self.show_options();
            self.show_commands();
        }
    }

    fn show_options(&self) {
        if let Some(options) = &self.log.options {
            let options = self.options_for_app(options);
            self.show(
                &json!({ "sessionUpdate": "config_option_update", "configOptions": options }),
            );
        }
    }

    fn show_commands(&mut self) {
        let Some(commands) = &self.log.commands else {
            return;
        };
        let update =
            json!({ "sessionUpdate": "available_commands_update", "availableCommands": commands });
        match (&mut self.dialect, update) {
            (Dialect::V1(translator), Value::Object(update)) => {
                let updates = translator.update("", false, update);
                self.show_translated(self.chat.to_string(), updates);
            }
            (_, update) => self.show(&update),
        }
    }

    fn options_for_app(&self, options: &Value) -> Value {
        match (&self.dialect, options) {
            (Dialect::V1(translator), Value::Array(options)) => {
                translator.options(options.clone()).into()
            }
            _ => options.clone(),
        }
    }

    /// Answers a change of an option with all options, as ACP asks.
    pub fn option_changed(&mut self, request: &RawJson, option: &str, value: &RawJson) {
        let options = self.log.options.get_or_insert_with(|| json!([]));
        let changed = options
            .as_array_mut()
            .into_iter()
            .flatten()
            .find(|each| each["configId"] == option);
        if let (Some(changed), Ok(value)) = (changed, value.read()) {
            changed["currentValue"] = value;
        }

        let options = self.options_for_app(&self.log.options.clone().unwrap_or_default());
        self.app
            .answer(request, json!({ "configOptions": options }));
    }

    fn prompt_accepted(&mut self, prompt: PromptId, message: String, effects: &mut Vec<Effect>) {
        let content = self.log.queued.remove(&prompt);
        let is_shown = self.is_shown();
        let mut app_has_message = false;
        if let Some(own) = self.own_prompts.iter_mut().find(|own| own.prompt == prompt) {
            own.accepted = true;
            app_has_message = !matches!(
                self.stage,
                Stage::History {
                    opening: Some(_),
                    ..
                }
            );
            if own.cancelled {
                effects.push(Effect::StopTurn(RunningTurn::Prompt(prompt)));
            }
        }

        match &mut self.dialect {
            Dialect::V1(translator) => {
                if let Some(content) = content
                    && is_shown
                    && !app_has_message
                {
                    let updates = translator.user_message(&message, &content);
                    self.show_translated(self.chat.to_string(), updates);
                }
            }
            Dialect::V2 => {
                let own = self.own_prompts.iter_mut().find(|own| own.prompt == prompt);
                for request in own.into_iter().flat_map(|own| own.requests.drain(..)) {
                    self.app.answer(&request, json!({ "messageId": message }));
                }
            }
        }

        self.log.failure = None;
        self.log.pause = None;
        self.log.running = Some(RunningTurn::Prompt(prompt));
        self.log.turn_is_open = true;
        self.log.accepted.insert(prompt, message);
    }

    fn turn_ended(&mut self, outcome: &TurnOutcome) {
        self.log.running = None;
        self.log.turn_is_open = false;
        self.log.failure = turn_failure(outcome);
        let agent_was_idle = std::mem::replace(&mut self.log.agent_is_idle, true);
        let ended = self.own_prompts.extract_if(.., |own| own.accepted);
        let ended: Vec<OwnPrompt> = ended.collect();
        match self.dialect {
            Dialect::V1(_) => {
                let result = v1::prompt_result(outcome);
                for request in ended.into_iter().flat_map(|own| own.requests) {
                    match &result {
                        Ok(result) => self.app.answer(&request, result),
                        Err(error) => self.app.refuse(&request, error),
                    }
                }
            }
            Dialect::V2 => {
                if !agent_was_idle && matches!(self.stage, Stage::Live) {
                    let mut update = stop_reason(outcome);
                    update["sessionUpdate"] = "state_update".into();
                    update["state"] = "idle".into();
                    self.show(&update);
                }
            }
        }
    }

    /// An agent that ended by itself while it had work fails that work.
    fn agent_exited(&mut self, exited: AgentExited) {
        let was_starting = std::mem::take(&mut self.log.agent_is_starting);
        let was_in_turn = std::mem::take(&mut self.log.turn_is_open);
        let own = |turn: &mut RunningTurn| matches!(turn, RunningTurn::Own(_));
        self.log.running.take_if(own);
        let has_failed = match exited.cause {
            ExitCause::Stopped | ExitCause::Interrupted | ExitCause::SessionLost => false,
            ExitCause::Crashed
            | ExitCause::ModelNotOffered
            | ExitCause::SignedOut
            | ExitCause::NotInstalled => true,
        };
        if has_failed && (was_starting || was_in_turn) {
            let message = exited.detail;
            self.turn_ended(&TurnOutcome::Failed { message });
        }
    }

    fn read_message(
        &mut self,
        mark: Mark,
        from: AcpSide,
        message: &RawJson,
        effects: &mut Vec<Effect>,
    ) {
        let Ok(message) = message.read::<Message>() else {
            return;
        };
        match (from, message.id, message.method, message.params) {
            (AcpSide::Client, Some(id), None, _) => self.settle(&id, effects),
            (AcpSide::Agent | AcpSide::Runtime, Some(id), Some(method), Some(params)) => {
                let is_for_a_person = match method.as_str() {
                    "session/request_permission" => from == AcpSide::Runtime,
                    "elicitation/create" => true,
                    _ => false,
                };
                if is_for_a_person {
                    self.settle(&id, effects);
                    let question = Question {
                        from,
                        id: id.as_str().to_owned(),
                        mark,
                        method,
                        params: self.name_session(&params),
                        shown: false,
                    };
                    self.log.questions.push(question);
                }
            }
            (AcpSide::Agent | AcpSide::Runtime, None, Some(method), Some(params)) => {
                match method.as_str() {
                    "session/update" => self.agent_update(&params),
                    "$/cancel_request" => {
                        let id = params.read::<Fields>().ok();
                        if let Some(id) = id.and_then(|mut fields| fields.remove("requestId")) {
                            self.settle(&id, effects);
                        }
                    }
                    "elicitation/complete" if matches!(self.stage, Stage::Live) => {
                        self.app.notify(&method, params);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn settle(&mut self, id: &RawJson, effects: &mut Vec<Effect>) {
        let settled = self
            .log
            .questions
            .extract_if(.., |question| question.id == id.as_str());
        effects.extend(settled.filter_map(|question| question.withdrawn()));
    }

    fn agent_update(&mut self, params: &RawJson) {
        let Ok(fields) = params.read::<Fields>() else {
            return;
        };
        let Some(update) = fields.get("update") else {
            return;
        };
        let Ok(parts) = update.read::<Fields>() else {
            return;
        };
        let session: String = read_field(&fields, "sessionId").unwrap_or_default();
        let is_subagent = self.log.subagents.contains_key(&session);
        let kind: String = read_field(&parts, "sessionUpdate").unwrap_or_default();
        match kind.as_str() {
            "replay_complete" => return,
            "notice" if !matches!(self.stage, Stage::Live) => return,
            "subagent_update" => {
                if let Some(subagent) = read_field(&parts, "sessionId") {
                    self.log
                        .subagents
                        .insert(subagent, self.name_session(params));
                }
            }
            "state_update" if !is_subagent => {
                let state: Option<String> = read_field(&parts, "state");
                self.log.agent_is_idle = state.as_deref() == Some("idle");
                if !matches!(self.stage, Stage::Live) {
                    return;
                }
            }
            "available_commands_update" if !is_subagent => {
                self.log.commands = read_field(&parts, "availableCommands");
            }
            "config_option_update" if !is_subagent => {
                self.log.options = read_field(&parts, "configOptions");
            }
            _ => {}
        }

        let is_shown = self.is_shown();
        match &mut self.dialect {
            Dialect::V2 => {
                if is_shown {
                    self.app.notify("session/update", self.name_session(params));
                }
            }
            Dialect::V1(translator) => {
                let Ok(update) = update.read() else {
                    return;
                };
                let updates = translator.update(&session, is_subagent, update);
                if is_shown {
                    let session = if is_subagent {
                        session
                    } else {
                        self.chat.to_string()
                    };
                    self.show_translated(session, updates);
                }
            }
        }
    }

    /// The same message, with the chat's ID in place of the harness's session ID.
    fn name_session(&self, params: &RawJson) -> RawJson {
        let Ok(mut fields) = params.read::<Fields>() else {
            return params.clone();
        };
        let chat = raw(&self.chat.to_string());
        let session: Option<String> = read_field(&fields, "sessionId");
        if session.is_some_and(|session| !self.log.subagents.contains_key(&session)) {
            fields.insert("sessionId".to_owned(), chat.clone());
        }

        let update = fields
            .get("update")
            .and_then(|update| update.read::<Fields>().ok());
        if let Some(mut update) = update {
            let mut renamed = false;
            for name in ["senderSessionId", "recipientSessionId"] {
                let session: Option<String> = read_field(&update, name);
                if session.is_some() && session == self.log.agent_session {
                    update.insert(name.to_owned(), chat.clone());
                    renamed = true;
                }
            }

            if renamed {
                fields.insert("update".to_owned(), raw(&update));
            }
        }

        raw(&fields)
    }

    fn is_shown(&self) -> bool {
        match &self.stage {
            Stage::Live => true,
            Stage::History {
                opening:
                    Some(OpenRequest {
                        opening: Opening::WithoutHistory,
                        ..
                    }),
                ..
            }
            | Stage::Following { .. } => false,
            Stage::History { .. } => self.read_to > self.shown_to,
        }
    }

    fn finish_opening(&mut self, opening: Opening, request: &RawJson) {
        let mut result = serde_json::Map::new();
        let options = self.log.options.as_ref();
        let options = options.map_or_else(|| json!([]), |options| self.options_for_app(options));
        result.insert("configOptions".to_owned(), options);
        if opening == Opening::New {
            result.insert("sessionId".to_owned(), self.chat.to_string().into());
            self.app.answer(request, result);
            return;
        }

        if matches!(self.dialect, Dialect::V1(_)) {
            self.show_commands();
        } else {
            if opening == Opening::WithHistory {
                self.show(&json!({ "sessionUpdate": "replay_complete" }));
                for subagent in self.log.subagents.keys() {
                    let update = json!({ "sessionUpdate": "replay_complete" });
                    let params = json!({ "sessionId": subagent, "update": update });
                    self.app.notify("session/update", params);
                }
            } else {
                for announcement in self.log.subagents.values() {
                    self.app.notify("session/update", announcement);
                }
            }

            self.show_state();
            if let Some(commands) = self.log.commands.clone() {
                result.insert("availableCommands".to_owned(), commands);
            }
        }

        self.app.answer(request, result);
    }

    fn show_state(&mut self) {
        let agent_waits = |question: &Question| question.from == AcpSide::Agent;
        let state = if self.log.questions.iter().any(agent_waits) {
            "requires_action"
        } else if self.log.running.is_some() || !self.log.agent_is_idle {
            "running"
        } else {
            "idle"
        };
        self.log.agent_is_idle = state == "idle";
        if matches!(self.dialect, Dialect::V2) {
            self.show(&json!({ "sessionUpdate": "state_update", "state": state }));
        }
    }

    fn show(&self, update: &Value) {
        let params = json!({ "sessionId": self.chat, "update": update });
        self.app.notify("session/update", params);
    }

    fn show_translated(&self, session: String, updates: Vec<Value>) {
        for update in updates {
            let params = json!({ "sessionId": session, "update": update });
            self.app.notify("session/update", params);
        }
    }

    fn refuse_all(&self, requests: &[RawJson], error: &Failure) {
        for request in requests {
            self.app.refuse(request, error);
        }
    }

    fn answer_cancelled(&self, requests: &[RawJson]) {
        match self.dialect {
            Dialect::V1(_) => {
                for request in requests {
                    self.app
                        .answer(request, json!({ "stopReason": "cancelled" }));
                }
            }
            Dialect::V2 => {
                self.refuse_all(requests, &Failure::new(CANCELLED, "Request cancelled"));
            }
        }
    }

    pub fn translate_question(&mut self, position: Position, params: &RawJson) -> RawJson {
        match &mut self.dialect {
            Dialect::V1(translator) => translator.permission(position, params),
            Dialect::V2 => params.clone(),
        }
    }
}

impl Question {
    fn withdrawn(&self) -> Option<Effect> {
        self.shown.then_some(Effect::StopAsking(self.mark))
    }
}

pub fn not_found(chat: ChatId) -> Failure {
    Failure {
        data: Some(json!({ "sessionId": chat })),
        ..Failure::new(SESSION_NOT_FOUND, "This chat does not exist any more.")
    }
}

pub fn not_open(chat: ChatId) -> Failure {
    Failure {
        data: Some(json!({ "sessionId": chat })),
        ..Failure::new(SESSION_NOT_FOUND, "This chat is not open. Open it again.")
    }
}

/// Whether the server may have carried out the command it reports as failed.
pub fn is_uncertain(error: &CommandError) -> bool {
    matches!(
        error.reason,
        ErrorReason::Unavailable | ErrorReason::Internal
    )
}

pub fn refusal(error: CommandError) -> Failure {
    let code = match error.reason {
        ErrorReason::ChatNotFound => SESSION_NOT_FOUND,
        ErrorReason::InvalidRequest
        | ErrorReason::ChatDeleted
        | ErrorReason::Conflict
        | ErrorReason::TooLarge => INVALID_PARAMS,

        ErrorReason::NotAllowed
        | ErrorReason::Changed
        | ErrorReason::Unavailable
        | ErrorReason::Unsure
        | ErrorReason::SignInNeeded
        | ErrorReason::Internal
        | ErrorReason::Unknown => INTERNAL_ERROR,
    };
    Failure::new(code, error.message)
}

/// How a turn ended, with the fields ACP version 2 gives a stop reason.
fn stop_reason(outcome: &TurnOutcome) -> Value {
    match outcome {
        TurnOutcome::Finished => json!({ "stopReason": "end_turn" }),
        TurnOutcome::Stopped => json!({ "stopReason": "cancelled" }),
        TurnOutcome::CutShort { reason } => json!({ "stopReason": reason }),
        TurnOutcome::OutOfUsage { .. } | TurnOutcome::Failed { .. } => {
            json!({ "stopReason": "error", "error": turn_failure(outcome) })
        }
    }
}

/// The error of a turn that failed.
pub fn turn_failure(outcome: &TurnOutcome) -> Option<Failure> {
    match outcome {
        TurnOutcome::OutOfUsage { resets_at } => {
            let resets = resets_at
                .and_then(crate::bridge::date)
                .map(|date| format!(" It resets at {date}."))
                .unwrap_or_default();
            let message = format!("The account has no usage left.{resets}");
            Some(Failure::new(QUOTA_EXCEEDED, message))
        }
        TurnOutcome::Failed { message } => Some(Failure::new(INTERNAL_ERROR, message)),
        TurnOutcome::Finished | TurnOutcome::Stopped | TurnOutcome::CutShort { .. } => None,
    }
}

pub fn read_field<T: serde::de::DeserializeOwned>(fields: &Fields, name: &str) -> Option<T> {
    fields.get(name)?.read().ok()
}

fn raw(value: &impl serde::Serialize) -> RawJson {
    RawJson::of(value).expect("a map of JSON values is valid JSON")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_prompt_held_while_the_chat_is_read_again_fails_when_the_server_stays_away() {
        let (app, mut lines) = App::to_channel();
        let request = |id: u64| RawJson::of(&id).unwrap();
        let chat = ChatId::generate();
        let mut session = Session::new(chat, app, Dialect::V2, Opening::New, request(1));
        session.followed(None);
        session.rewound(None);
        let prompt = PromptId::generate();
        let content = RawJson::of(&json!([])).unwrap();
        assert!(!session.prompt(prompt, request(2), &content));
        while lines.try_recv().is_ok() {}

        let effects = session.server_is_away(&Failure::new(INTERNAL_ERROR, "Not running"));

        assert!(matches!(effects[..], [Effect::Withdraw(withdrawn)] if withdrawn == prompt));
        let refusal: Value = serde_json::from_str(&lines.try_recv().unwrap()).unwrap();
        assert_eq!(refusal["id"], 2);
        assert_eq!(refusal["error"]["message"], "Not running");
    }
}

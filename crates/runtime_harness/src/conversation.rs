use std::collections::{BTreeMap, VecDeque};

use agent_client_protocol::{
    schema::{MaybeUndefined, ProtocolVersion},
    v2::schema::{
        self, AGENT_METHOD_NAMES, CLIENT_METHOD_NAMES, PROTOCOL_LEVEL_METHOD_NAMES,
        SessionConfigOptionCategory as Category,
    },
};
use runtime_protocol::{
    command::ModelSummary,
    id::{ModelId, PromptId, SessionId},
    log::{
        AcpMessage, AcpSide, AgentExited, Event, ExitCause, MoveReason, PromptAccepted,
        PromptWithdrawn, SessionOrigin, SessionReady, TurnEnded, TurnOutcome, TurnStarted,
        WithdrawnBy,
    },
    providers,
    raw::RawJson,
    usage::{RefusalReason, UsageWindow},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    harness::Harness,
    redact::without_secrets,
    settings::chosen,
    setup::{can_leave_provider, listed_model, prompt_instructions, session_meta, system_prompt},
    spec::{ChangedOption, Spec, Start},
    summary::{
        LEFT_OUT_IMAGE, NoSummary, SUMMARY_REQUEST, Summary, is_image, is_left_out_image,
        means_context_full, written_summary,
    },
    usage::{self, Refusal},
    wire::{self, Envelope},
};

const INITIALIZE: &str = "initialize";
pub(crate) const OPEN: &str = "open";
const SETTING: &str = "setting";
const USAGE: &str = "usage";
const TIMERS: &str = "timers";
const VIBE_CLEAR_TIMERS: &str = "_loops/clear";
pub(crate) const OPTION: &str = "option";
const PROMPT: &str = "prompt:";
const SUMMARY: &str = "summary:";
const START_VARIABLE: &str = "MYCELIUM_RUNTIME_START_";
const LISTED_FILES: usize = 50;
/// Far more than can be accepted between two stored batches.
const REMEMBERED_PROMPTS: usize = 32;
const HIDDEN: &str = "[hidden]";
/// Shorter lines are too common to be a sign that an agent quotes its instructions.
const SHORTEST_QUOTED_LINE: usize = 12;
/// Hiding values such as `true` would make errors unreadable and protect nothing.
const SHORTEST_HIDDEN_VALUE: usize = 6;

/// One line of the keeper's journal.
#[derive(Clone, Debug)]
pub enum Record {
    Input(String),
    Output(String),
    Exited {
        /// What is known without the agent: stopped, crashed or interrupted.
        cause: ExitCause,
        /// The exit code, signal or start failure, for a person to read.
        detail: String,
    },
}

/// Everything known about one agent process, worked out from its journal.
///
/// Two values that observed the same records are equal, so it can be stored
/// with a journal position and carried on by another process.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Conversation {
    stage: Stage,
    /// The setup request that has no answer yet.
    asked: Option<String>,
    session: Option<SessionId>,
    /// What is left to set before the session is ready.
    #[serde(default)]
    plan: VecDeque<Step>,
    setting: Option<Setting>,
    /// The spec's model, if the agent does not offer it and no other was set.
    #[serde(default)]
    missing_model: Option<String>,
    /// The agent can say how much usage is left, and was not asked yet.
    can_ask_usage: bool,
    /// The session may have timers from an earlier version of Runtime, which allowed them.
    #[serde(default)]
    may_have_timers: bool,
    /// The agent did not say that it takes images.
    #[serde(default)]
    refuses_images: bool,
    /// The agent refused a prompt, perhaps for the earlier images that came with it.
    #[serde(default)]
    leaves_out_earlier_images: bool,
    #[serde(default)]
    images_left_out: usize,
    /// The agent's answer that opened the session, until it is ready.
    setup: Option<RawJson>,
    /// The agent's options, during setup only.
    #[serde(default)]
    options: Vec<schema::SessionConfigOption>,
    /// Options that could take the agent away from its provider.
    #[serde(default)]
    fixed_options: Vec<String>,
    /// The models the agent offers for this session.
    models: Vec<ModelSummary>,
    usage: Option<Vec<UsageWindow>>,
    #[serde(default)]
    context: Context,
    /// Tokens that no reported end of a turn has counted yet.
    #[serde(default)]
    unreported_tokens: Option<u64>,
    refusal: Option<Refusal>,
    prompt: Option<PendingPrompt>,
    #[serde(default)]
    summary_turn: Option<SummaryTurn>,
    #[serde(default)]
    summary: Option<Summary>,
    /// The turn was cut short, so that the agent can sum the chat up for this reason.
    #[serde(default)]
    summary_due_for: Option<MoveReason>,
    /// The agent was told to leave its turn, because another one goes on with it.
    #[serde(default)]
    goes_on_elsewhere: bool,
    /// The latest prompts the agent accepted, oldest first.
    accepted: VecDeque<PromptId>,
    running: bool,
    stopping: bool,
    questions: BTreeMap<String, Question>,
    failure: Option<Failure>,
    ended: Option<ExitCause>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stage {
    #[default]
    Greeting,
    Opening,
    Configuring,
    Ready,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Setting {
    id: String,
    value: RawJson,
    is_from_person: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Wish {
        category: Category,
        value: String,
    },
    /// What a person changed.
    Change {
        option: String,
        value: RawJson,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct PendingPrompt {
    id: PromptId,
    /// A turn ended after the prompt was sent and before it was answered.
    turn_ended: bool,
}

/// A turn in which the agent sums the chat up. Nothing of it is part of the chat.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SummaryTurn {
    reason: MoveReason,
    said: Vec<AcpMessage>,
    outcome: Option<TurnOutcome>,
}

/// How full the session is, in tokens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Context {
    used: Option<u64>,
    size: Option<u64>,
    /// What was used when shortening the chat last made no difference: with its summary in
    /// the session, or when no summary was written.
    not_below: Option<u64>,
    /// A request failed because it did not fit.
    is_full: bool,
}

impl Context {
    /// `growth` says how much has to be added, by the size of the context and by what was
    /// used before.
    fn has_grown_past(&self, limit: u32, growth: impl Fn(u64, u64) -> u64) -> bool {
        let (Some(used), Some(size)) = (self.used, self.size) else {
            return false;
        };
        let is_past = size > 0 && u128::from(used) * 10_000 >= u128::from(size) * u128::from(limit);
        let has_grown = |before: u64| used >= before.saturating_add(growth(size, before).max(1));
        is_past && self.not_below.is_none_or(has_grown)
    }
}

/// A request from the agent that has no answer yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Question {
    message: RawJson,
    withdrawn: bool,
    #[serde(default)]
    asked_in_turn: bool,
    /// The turn it was asked in has ended, so nobody can answer it any more.
    #[serde(default)]
    turn_ended: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Failure {
    reason: ExitCause,
    detail: String,
}

impl Conversation {
    /// Why the agent is gone, once it is.
    pub fn ended(&self) -> Option<ExitCause> {
        self.ended
    }

    /// The agent cannot be used any more, and its process has to be stopped.
    pub fn has_failed(&self) -> bool {
        self.failure.is_some()
    }

    /// What the agent used since the last turn it reported the end of, such as for a
    /// summary. `None` if it did not say.
    pub fn unreported_tokens(&self) -> Option<u64> {
        self.unreported_tokens
    }

    /// The account's usage as the agent last reported it, or `None` if it never did.
    pub fn usage(&self) -> Option<&[UsageWindow]> {
        self.usage.as_deref()
    }

    /// The provider turned the last request away. It is reported once.
    pub fn take_refusal(&mut self) -> Option<Refusal> {
        self.refusal.take()
    }

    /// The session can take no prompt any more.
    pub fn is_full(&self) -> bool {
        self.context.is_full
    }

    /// Whether this many hundredths of a percent of the context are used. Where shortening
    /// the chat made no difference, a tenth of the context has to be added first, or half
    /// of what is left if that is less.
    pub fn has_outgrown(&self, limit: u32) -> bool {
        let growth = |size: u64, before: u64| (size / 10).min(size.saturating_sub(before) / 2);
        self.context.is_full || self.context.has_grown_past(limit, growth)
    }

    /// The same for a turn that runs. A tenth of the context always has to be added first,
    /// so that a turn cannot be cut short again and again without getting anywhere.
    pub fn has_outgrown_in_a_turn(&self, limit: u32) -> bool {
        self.context.has_grown_past(limit, |size, _| size / 10)
    }

    /// Empty until the session is open.
    pub fn models(&self) -> &[ModelSummary] {
        &self.models
    }

    pub fn can_take_prompt(&self) -> bool {
        self.stage == Stage::Ready
            && self.prompt.is_none()
            && !self.stopping
            && !self.is_summarising()
    }

    /// No turn runs that a request for a summary would join, and no answer is due that
    /// would get lost in it.
    pub fn can_summarise(&self) -> bool {
        self.can_take_prompt() && !self.running && self.asked.is_none()
    }

    /// The prompt that was sent and has no answer yet.
    pub fn pending_prompt(&self) -> Option<PromptId> {
        let prompt = self.prompt.as_ref().filter(|_| !self.is_summarising());
        prompt.map(|prompt| prompt.id)
    }

    /// Whether changing the option keeps the agent on the provider it was given.
    pub fn keeps_provider(&self, option: &str) -> bool {
        !self.fixed_options.iter().any(|it| it == option)
    }

    /// The session is ready, and no earlier change waits for its answer.
    pub fn can_change_option(&self) -> bool {
        self.stage == Stage::Ready && self.asked.is_none() && !self.is_summarising()
    }

    /// Whether a turn of the chat runs and nobody has stopped it.
    pub fn is_in_a_turn(&self) -> bool {
        self.is_busy() && !self.stopping && !self.is_summarising()
    }

    pub fn is_summarising(&self) -> bool {
        self.summary_turn.is_some()
    }

    /// What a summary is written for, or will be once the turn that was cut short is over.
    pub fn summary_reason(&self) -> Option<MoveReason> {
        let written_for = self.summary_turn.as_ref().map(|turn| turn.reason);
        written_for.or(self.summary_due_for)
    }

    /// What became of a request for a summary, once.
    pub fn take_summary(&mut self) -> Option<Summary> {
        self.summary.take()
    }

    /// How many images prompts went without since this was last asked.
    pub fn take_images_left_out(&mut self) -> usize {
        std::mem::take(&mut self.images_left_out)
    }

    /// A stop was sent, and the turn has not ended yet.
    pub fn is_stopping(&self) -> bool {
        self.stopping
    }

    /// The message that gives the agent a prompt, or `None` if it already has it.
    pub fn prompt(
        &self,
        spec: &Spec,
        id: PromptId,
        content: &RawJson,
    ) -> serde_json::Result<Option<RawJson>> {
        if self.has_prompt(id) {
            return Ok(None);
        }

        let request = format!("{PROMPT}{id}");
        self.prompt_request(spec, &request, content.read()?, Some(id), None)
            .map(Some)
    }

    /// The message that has the agent carry on with a prompt that an earlier
    /// process accepted, or `None` if it already has it.
    ///
    /// It leaves out the key by which agents recognise a repeated prompt, because
    /// they would otherwise answer that they have it, and do nothing.
    pub fn continue_prompt(
        &self,
        spec: &Spec,
        id: PromptId,
        unfinished: &[String],
    ) -> serde_json::Result<Option<RawJson>> {
        if self.has_prompt(id) {
            return Ok(None);
        }

        let text = text_block(&continuation(unfinished))?;
        self.prompt_request(spec, &format!("{PROMPT}{id}"), vec![text], None, None)
            .map(Some)
    }

    /// The message that asks for a summary of the chat.
    pub fn summarise(&self, spec: &Spec, reason: MoveReason) -> serde_json::Result<RawJson> {
        let request = format!("{SUMMARY}{}", PromptId::generate());
        let mut text = SUMMARY_REQUEST.to_owned();
        if let Some(instructions) = chosen(spec).compaction_instructions {
            text.push_str("\n\n");
            text.push_str(&instructions);
        }

        self.prompt_request(
            spec,
            &request,
            vec![text_block(&text)?],
            None,
            Some(Mark::SummaryFor(reason)),
        )
    }

    /// The message that stops the turn, or `None` if there is nothing to stop.
    pub fn stop(&self) -> serde_json::Result<Option<RawJson>> {
        self.cancel(None)
    }

    /// The message that stops the turn so that the agent can sum the chat up. The end of
    /// the turn is not among the events then, because the turn goes on elsewhere.
    pub fn cut_short(&self, reason: MoveReason) -> serde_json::Result<Option<RawJson>> {
        self.cancel(Some(Mark::SummaryFor(reason)))
    }

    /// The message that stops the turn because another agent goes on with it, or `None` if
    /// it was sent or there is nothing to stop. Neither the end of the turn nor a prompt
    /// that the agent gives back is among the events then.
    pub fn leave_turn(&self) -> serde_json::Result<Option<RawJson>> {
        if self.goes_on_elsewhere {
            return Ok(None);
        }

        self.cancel(Some(Mark::GoesOnElsewhere {}))
    }

    /// Whether the agent was told that another one goes on with its turn.
    pub fn goes_on_elsewhere(&self) -> bool {
        self.goes_on_elsewhere
    }

    /// Whether no turn runs and every prompt has its answer.
    pub fn is_at_rest(&self) -> bool {
        !self.running && self.prompt.is_none()
    }

    fn cancel(&self, mark: Option<Mark>) -> serde_json::Result<Option<RawJson>> {
        if self.stopping || !self.is_busy() {
            return Ok(None);
        }

        let params = SessionParams {
            session_id: self.session.as_ref(),
            mark,
        };
        wire::notification(AGENT_METHOD_NAMES.session_cancel, &params).map(Some)
    }

    /// The message that changes an option a person chose. If the agent refuses, it
    /// goes on as it was.
    pub fn set_option(&self, option: &str, value: &RawJson) -> serde_json::Result<RawJson> {
        self.option_request(OPTION, option, value)
    }

    fn option_request(
        &self,
        id: &str,
        option: &str,
        value: &RawJson,
    ) -> serde_json::Result<RawJson> {
        let params = OptionParams {
            session_id: self.session.as_ref(),
            config_id: option,
            kind: match value.as_str() {
                "true" | "false" => "boolean",
                _ => "id",
            },
            value,
        };
        let method = AGENT_METHOD_NAMES.session_set_config_option;
        wire::request(id, method, &params)
    }

    /// The message that answers `request`, a logged request of the agent, or
    /// `None` if the agent no longer waits for it.
    pub fn answer(
        &self,
        request: &RawJson,
        result: &RawJson,
    ) -> serde_json::Result<Option<RawJson>> {
        let envelope: Envelope = request.read()?;
        let Some(id) = envelope.id else {
            return Ok(None);
        };
        let is_open = self
            .questions
            .get(id.as_str())
            .filter(|question| !question.withdrawn && !question.turn_ended)
            .is_some_and(|question| question.message == *request);
        if !is_open {
            return Ok(None);
        }

        wire::answer(&id, result).map(Some)
    }

    /// The next message Runtime sends by itself: setting up the session, and
    /// answers that need no person.
    pub fn next_message(&self, spec: &Spec) -> serde_json::Result<Option<RawJson>> {
        if self.has_failed() || self.ended.is_some() {
            return Ok(None);
        }

        for question in self.questions.values() {
            let answer = self.own_answer(question)?;
            if answer.is_some() {
                return Ok(answer);
            }
        }

        if self.asked.is_some() {
            return Ok(None);
        }

        match self.stage {
            Stage::Greeting => {
                let method = AGENT_METHOD_NAMES.initialize;
                wire::request(INITIALIZE, method, &initialize_params()).map(Some)
            }
            Stage::Opening => open(spec).map(Some),
            Stage::Configuring => self.next_setting(),
            Stage::Ready if self.can_ask_usage => {
                let method = AGENT_METHOD_NAMES.quota_status;
                wire::request(USAGE, method, &schema::QuotaStatusRequest::new()).map(Some)
            }
            Stage::Ready if self.may_have_timers => {
                let params = json!({ "sessionId": self.session });
                wire::request(TIMERS, VIBE_CLEAR_TIMERS, &params).map(Some)
            }
            Stage::Ready => Ok(None),
        }
    }

    /// Takes in the next record, and says what happened in the chat.
    pub fn observe(&mut self, spec: &Spec, record: Record) -> Vec<Event> {
        let events = match record {
            Record::Input(line) => self.observe_sent(line),
            Record::Output(line) => self.observe_said(spec, line),
            Record::Exited { cause, detail } => {
                self.observe_exit(cause, hide_private(spec, detail))
            }
        };
        match self.summary_turn.take() {
            Some(turn) => self.observe_summary(turn, events),
            None => events,
        }
    }

    /// Returns the events that belong to the chat.
    fn observe_summary(&mut self, mut turn: SummaryTurn, events: Vec<Event>) -> Vec<Event> {
        let mut of_chat = Vec::new();
        for event in events {
            match event {
                Event::AcpMessage(message) if !changes_options(&message) => {
                    turn.said.push(message);
                }
                Event::TurnEnded(ended) => {
                    turn.outcome = Some(ended.outcome);
                    self.unreported_tokens = ended.tokens;
                }
                Event::TurnStarted(_) | Event::PromptAccepted(_) | Event::PromptWithdrawn(_) => {}
                other => of_chat.push(other),
            }
        }

        let has_ended = turn.outcome.is_some() && self.prompt.is_none();
        if !has_ended && self.ended.is_none() {
            self.summary_turn = Some(turn);
            return of_chat;
        }

        let written = match turn.outcome {
            None => Err(NoSummary::AgentEnded),
            Some(TurnOutcome::Finished) => {
                written_summary(turn.said).ok_or(NoSummary::NothingWritten)
            }
            Some(outcome) => Err(NoSummary::after(outcome)),
        };
        if written.is_err() {
            self.context.not_below = self.context.used;
        }

        self.summary = Some(Summary {
            reason: turn.reason,
            text: written,
        });
        of_chat
    }

    fn has_prompt(&self, id: PromptId) -> bool {
        let is_pending = self.prompt.as_ref().is_some_and(|prompt| prompt.id == id);
        is_pending || self.accepted.contains(&id)
    }

    /// The first prompt of a session that has not seen the chat starts with the
    /// summary of it.
    fn prompt_request(
        &self,
        spec: &Spec,
        request: &str,
        mut prompt: Vec<RawJson>,
        idempotency_key: Option<PromptId>,
        mark: Option<Mark>,
    ) -> serde_json::Result<RawJson> {
        if self.accepted.is_empty() {
            let mut blocks = Vec::new();
            if let Some(text) = prompt_instructions(spec) {
                blocks.push(RawJson::of(&serde_json::json!({
                    "type": "text", "text": text, "_meta": { "mycelium/instructions": true }
                }))?);
            }

            if let Start::Summarised { text, images } = &spec.start {
                blocks.push(text_block(text)?);
                blocks.extend_from_slice(images);
                if self.leaves_out_earlier_images {
                    leave_out_images(&mut blocks)?;
                }
            }

            if let Some(moved) = &spec.moved {
                blocks.push(text_block(&move_note(&spec.folder, &moved.missing_files))?);
            }

            prompt.splice(0..0, blocks);
        }

        if self.refuses_images {
            leave_out_images(&mut prompt)?;
        }

        let params = PromptParams {
            session_id: self.session.as_ref(),
            prompt,
            idempotency_key,
            mark,
        };
        let method = AGENT_METHOD_NAMES.session_prompt;
        wire::request(request, method, &params)
    }

    fn is_busy(&self) -> bool {
        self.running
            || self
                .prompt
                .as_ref()
                .is_some_and(|prompt| !prompt.turn_ended)
    }

    fn own_answer(&self, question: &Question) -> serde_json::Result<Option<RawJson>> {
        let envelope: Envelope = question.message.read()?;
        let (Some(id), Some(method)) = (&envelope.id, envelope.method.as_deref()) else {
            return Ok(None);
        };
        if question.withdrawn {
            return wire::refusal(id, &schema::Error::request_cancelled()).map(Some);
        }

        if method == CLIENT_METHOD_NAMES.session_request_permission {
            return match envelope.params::<schema::RequestPermissionRequest>() {
                Some(request) => wire::answer(id, &self.permission(&request)).map(Some),
                None => wire::refusal(id, &schema::Error::invalid_params()).map(Some),
            };
        }

        if method != CLIENT_METHOD_NAMES.elicitation_create {
            return wire::refusal(id, &schema::Error::method_not_found()).map(Some);
        }

        let is_for_summary = self.is_summarising() && question.asked_in_turn;
        if self.stopping || question.turn_ended || is_for_summary {
            let cancel = schema::CreateElicitationResponse::new(schema::ElicitationAction::Cancel);
            return wire::answer(id, &cancel).map(Some);
        }

        Ok(None)
    }

    fn permission(
        &self,
        request: &schema::RequestPermissionRequest,
    ) -> schema::RequestPermissionResponse {
        let kinds = if self.is_summarising() {
            [
                schema::PermissionOptionKind::RejectOnce,
                schema::PermissionOptionKind::RejectAlways,
            ]
        } else {
            [
                schema::PermissionOptionKind::AllowOnce,
                schema::PermissionOptionKind::AllowAlways,
            ]
        };
        let chosen = kinds
            .iter()
            .find_map(|kind| request.options.iter().find(|option| option.kind == *kind));
        let outcome = match chosen {
            Some(option) if !self.stopping => schema::RequestPermissionOutcome::Selected(
                schema::SelectedPermissionOutcome::new(option.option_id.clone()),
            ),
            _ => schema::CancelledPermissionOutcome::new().into(),
        };
        schema::RequestPermissionResponse::new(outcome)
    }

    fn next_setting(&self) -> serde_json::Result<Option<RawJson>> {
        let request = |it: &Setting| self.option_request(SETTING, &it.id, &it.value);
        self.setting.as_ref().map(request).transpose()
    }

    fn observe_sent(&mut self, line: String) -> Vec<Event> {
        let Some((message, envelope)) = read_line(line) else {
            return Vec::new();
        };
        let Some(method) = envelope.method.as_deref() else {
            let id = envelope.id.as_ref().map_or("", RawJson::as_str);
            self.questions.remove(id);
            return vec![acp(AcpSide::Client, message)];
        };

        if let Some(id) = envelope.id.as_ref().and_then(|id| id.read::<String>().ok()) {
            match prompt_id(&id) {
                Some(prompt) => {
                    let given = envelope.params::<Given>();
                    let blocks = given.map(|given| given.prompt).unwrap_or_default();
                    let left_out = blocks.iter().filter(|block| is_left_out_image(block));
                    self.images_left_out += left_out.count();
                    if id.starts_with(SUMMARY)
                        && let Some(Marked {
                            mark: Mark::SummaryFor(reason),
                        }) = envelope.params::<Marked>()
                    {
                        self.summary_due_for = None;
                        self.summary_turn = Some(SummaryTurn {
                            reason,
                            said: Vec::new(),
                            outcome: None,
                        });
                    }

                    self.prompt = Some(PendingPrompt {
                        id: prompt,
                        turn_ended: false,
                    });
                }
                None => {
                    self.can_ask_usage &= id != USAGE;
                    self.may_have_timers &= id != TIMERS;
                    self.asked = Some(id);
                }
            }
        }

        if method == AGENT_METHOD_NAMES.session_cancel {
            self.stopping = self.is_busy();
            match envelope.params::<Marked>().map(|marked| marked.mark) {
                Some(Mark::SummaryFor(reason)) if self.stopping => {
                    self.summary_due_for = Some(reason);
                }
                Some(Mark::GoesOnElsewhere {}) => self.goes_on_elsewhere = true,
                Some(Mark::SummaryFor(_)) | None => {}
            }
        }

        if is_private(method) || is_setup(method) {
            return Vec::new();
        }

        vec![acp(AcpSide::Client, message)]
    }

    fn observe_said(&mut self, spec: &Spec, mut line: String) -> Vec<Event> {
        if (line.contains("\"error\"") || line.contains("\"session_info_update\""))
            && let Ok(mut said) = serde_json::from_str::<Value>(&line)
        {
            let original = said.clone();
            for path in ["/error", "/params/update/error"] {
                if let Some(error) = said.pointer_mut(path) {
                    each_text(error, &|text| hide_private(spec, text));
                }
            }

            if prompt_instructions(spec).is_some()
                && let Some(Value::Object(update)) = said.pointer_mut("/params/update")
                && update.get("sessionUpdate") == Some(&"session_info_update".into())
            {
                update.remove("title");
            }

            if said != original {
                line = said.to_string();
            }
        }

        let Some((message, envelope)) = read_line(line) else {
            return Vec::new();
        };
        let Some(method) = envelope.method.as_deref() else {
            return self.observe_answer(spec, message, &envelope);
        };

        if let Some(id) = &envelope.id {
            let message = if is_private(method) {
                wire::request_without_params(id, method)
            } else {
                Ok(message.clone())
            };
            if let Ok(message) = message {
                let question = Question {
                    message,
                    withdrawn: false,
                    asked_in_turn: self.is_busy(),
                    turn_ended: false,
                };
                self.questions.insert(id.as_str().to_owned(), question);
            }
        }

        let mut events = Vec::new();
        if !is_private(method) {
            events.push(acp(AcpSide::Agent, message));
        }

        if method == CLIENT_METHOD_NAMES.session_update {
            events.extend(self.observe_update(spec, &envelope));
        } else if method == CLIENT_METHOD_NAMES.quota_status_update {
            if let Some(update) = envelope.params::<schema::QuotaStatusUpdateNotification>() {
                self.read_usage(spec, &update.pools);
            }
        } else if method == PROTOCOL_LEVEL_METHOD_NAMES.cancel_request {
            let request = envelope.params::<CancelledRequest>();
            let question = request.and_then(|it| self.questions.get_mut(it.request_id.as_str()));
            if let Some(question) = question {
                question.withdrawn = true;
            }
        }

        events
    }

    fn observe_update(&mut self, spec: &Spec, envelope: &Envelope) -> Option<Event> {
        let update: StateOnly = envelope.params()?;
        if Some(&update.session_id) != self.session.as_ref() {
            return None;
        }

        let state = match update.update {
            UpdateKind::StateUpdate(state) => state,
            UpdateKind::UsageUpdate(usage) => {
                self.read_context(spec, usage);
                return None;
            }
            UpdateKind::ConfigOptionUpdate | UpdateKind::Else => return None,
        };
        match state {
            schema::StateUpdate::Running(_) | schema::StateUpdate::RequiresAction(_) => {
                let is_own = self.is_at_rest() && self.stage == Stage::Ready;
                self.running = true;
                is_own.then(|| TurnStarted {}.into())
            }
            schema::StateUpdate::Idle(idle) if self.running => {
                let said = envelope.params::<Value>().unwrap_or_default();
                if let Some(tokens) = usage::tokens_of_turn(&said["update"]) {
                    let before = self.unreported_tokens.unwrap_or_default();
                    self.unreported_tokens = Some(before.saturating_add(tokens));
                }

                let outcome = self.outcome(spec, idle.stop_reason);
                self.end_turn(outcome)
            }
            _ => None,
        }
    }

    fn outcome(&mut self, spec: &Spec, reason: Option<schema::StopReason>) -> TurnOutcome {
        let cut_short = |reason: &str| TurnOutcome::CutShort {
            reason: reason.to_owned(),
        };
        match reason {
            None if self.stopping => TurnOutcome::Stopped,
            None | Some(schema::StopReason::EndTurn) => TurnOutcome::Finished,
            Some(schema::StopReason::Cancelled) => TurnOutcome::Stopped,
            Some(schema::StopReason::MaxTokens) => cut_short("max_tokens"),
            Some(schema::StopReason::MaxTurnRequests) => cut_short("max_turn_requests"),
            Some(schema::StopReason::Refusal) => cut_short("refusal"),
            Some(schema::StopReason::Error(error)) => match error.error {
                Some(error) => self.outcome_of_error(spec, &error),
                None => TurnOutcome::Failed {
                    message: "The agent did not say what went wrong".to_owned(),
                },
            },
            Some(schema::StopReason::Other(other)) => cut_short(&other.stop_reason),
            Some(_) => cut_short("unknown"),
        }
    }

    fn outcome_of_error(&mut self, spec: &Spec, error: &schema::Error) -> TurnOutcome {
        if error.code == schema::ErrorCode::AuthRequired {
            self.fail(ExitCause::SignedOut, &error.message);
        }

        if error.code == schema::ErrorCode::RequestCancelled {
            return TurnOutcome::Stopped;
        }

        self.refusal = usage::refusal(spec, error, self.usage().unwrap_or_default());
        match &self.refusal {
            Some(refusal) if refusal.reason == RefusalReason::UsedUp => TurnOutcome::OutOfUsage {
                resets_at: refusal.until,
            },
            _ => TurnOutcome::Failed {
                message: error.message.clone(),
            },
        }
    }

    fn read_context(&mut self, spec: &Spec, usage: schema::UsageUpdate) {
        for (known, new) in [
            (&mut self.context.used, usage.used),
            (&mut self.context.size, usage.size),
        ] {
            match new {
                MaybeUndefined::Undefined => {}
                MaybeUndefined::Null => *known = None,
                MaybeUndefined::Value(tokens) => *known = Some(tokens),
            }
        }

        let has_summary =
            matches!(spec.start, Start::Summarised { .. }) && !self.accepted.is_empty();
        if has_summary && self.context.not_below.is_none() {
            self.context.not_below = self.context.used;
        }
    }

    fn read_usage(&mut self, spec: &Spec, pools: &[schema::QuotaPool]) {
        self.usage = Some(usage::windows(spec.harness, pools, &self.models));
    }

    /// Whether the agent gave up its work because that goes on elsewhere. It may call that
    /// an error. A refusal by the provider and a lost login stay what they are.
    fn is_left_by_agent(&self, outcome: &TurnOutcome) -> bool {
        let is_given_up = match outcome {
            TurnOutcome::Stopped => true,
            TurnOutcome::Failed { .. } => self.refusal.is_none() && !self.has_failed(),
            _ => false,
        };

        let goes_on = self.goes_on_elsewhere || self.summary_due_for.is_some();
        goes_on && is_given_up
    }

    /// `None` if the turn was cut short to go on elsewhere.
    fn end_turn(&mut self, outcome: TurnOutcome) -> Option<Event> {
        self.running = false;
        self.stopping = false;
        if let Some(prompt) = &mut self.prompt {
            prompt.turn_ended = true;
        }

        for question in self.questions.values_mut() {
            question.turn_ended |= question.asked_in_turn;
        }

        if let TurnOutcome::Failed { message } = &outcome {
            self.context.is_full |= means_context_full(message);
        }

        if self.is_left_by_agent(&outcome) {
            return None;
        }

        self.summary_due_for = None;
        Some(
            TurnEnded {
                outcome,
                tokens: self.unreported_tokens.take(),
            }
            .into(),
        )
    }

    fn observe_answer(&mut self, spec: &Spec, message: RawJson, envelope: &Envelope) -> Vec<Event> {
        let id = envelope.id.as_ref().and_then(|id| id.read::<String>().ok());
        let Some(id) = id else {
            return Vec::new();
        };

        if self.asked.as_ref() == Some(&id) {
            self.asked = None;
        }

        let mut events = Vec::new();
        if ![INITIALIZE, USAGE, TIMERS].contains(&id.as_str()) {
            events.push(acp(AcpSide::Agent, message));
        }

        if let Some(prompt) = prompt_id(&id) {
            events.extend(self.observe_prompt_answer(spec, prompt, envelope));
            return events;
        }

        match (id.as_str(), &envelope.error) {
            (INITIALIZE, None) => self.greet(spec, envelope),
            (OPEN, None) => self.open(spec, envelope),
            (SETTING, None) => self.configure(spec, envelope),
            (SETTING, Some(_)) if self.is_setting_for_person() => {
                self.take_next_step(spec);
            }
            (USAGE, None) => {
                if let Some(status) = envelope.result::<schema::QuotaStatusResponse>() {
                    self.read_usage(spec, &status.pools);
                }
            }
            (USAGE | OPTION | TIMERS, Some(_)) => {}
            (_, Some(error)) => self.refuse(spec, &id, error),
            _ => {}
        }

        if self.stage == Stage::Configuring && self.setting.is_none() {
            events.extend(self.finish_setup(spec));
        }

        events
    }

    fn observe_prompt_answer(
        &mut self,
        spec: &Spec,
        prompt: PromptId,
        envelope: &Envelope,
    ) -> Vec<Event> {
        let turn_ended = self.prompt.take().is_some_and(|pending| pending.turn_ended);
        let Some(error) = &envelope.error else {
            self.accepted.push_back(prompt);
            if self.accepted.len() > REMEMBERED_PROMPTS {
                self.accepted.pop_front();
            }

            self.running |= !turn_ended;
            let answer = envelope.result::<schema::PromptResponse>();
            let message_id = match answer {
                Some(answer) => answer.message_id.0.to_string(),
                None => prompt.to_string(),
            };
            return vec![PromptAccepted { prompt, message_id }.into()];
        };

        let outcome = self.outcome_of_error(spec, error);
        let mut events = Vec::new();
        let may_run_elsewhere = self.refusal.is_some() || self.has_failed();
        let had_earlier_images = self.accepted.is_empty()
            && !self.refuses_images
            && !self.leaves_out_earlier_images
            && matches!(&spec.start, Start::Summarised { images, .. } if !images.is_empty());
        if had_earlier_images && !may_run_elsewhere && !self.is_summarising() && !self.stopping {
            self.leaves_out_earlier_images = true;
            return events;
        }

        if !may_run_elsewhere && !self.is_left_by_agent(&outcome) {
            self.leaves_out_earlier_images = true;
            events.push(
                PromptWithdrawn {
                    prompt,
                    by: WithdrawnBy::Agent,
                }
                .into(),
            );
        }

        if !turn_ended && !self.running {
            events.extend(self.end_turn(outcome));
        }

        events
    }

    fn greet(&mut self, spec: &Spec, envelope: &Envelope) {
        let Some(answer) = envelope.result::<schema::InitializeResponse>() else {
            self.fail(ExitCause::Crashed, "The agent does not speak ACP version 2");
            return;
        };
        if answer.protocol_version != ProtocolVersion::V2 {
            self.fail(ExitCause::Crashed, "The agent does not speak ACP version 2");
            return;
        }

        let session = answer.capabilities.session.as_ref();
        let takes_instructions = session.is_some_and(|it| it.system_prompt.is_some());
        if system_prompt(spec).is_some() && !takes_instructions {
            self.fail(
                ExitCause::Crashed,
                "The agent cannot take the instructions of this chat. Update codex-acp",
            );
            return;
        }

        self.can_ask_usage = answer.capabilities.quota.is_some();
        self.refuses_images = !takes_images(&answer.capabilities);
        if let Start::Resume(session) = &spec.start {
            self.session = Some(session.clone());
        }

        self.stage = Stage::Opening;
    }

    fn open(&mut self, spec: &Spec, envelope: &Envelope) {
        let Some(answer) = envelope.result::<Opened>() else {
            self.fail(
                ExitCause::Crashed,
                "The agent's new session could not be read",
            );
            return;
        };
        if self.session.is_none() {
            self.session = answer.session_id;
        }

        self.may_have_timers =
            spec.harness == Harness::Vibe && matches!(spec.start, Start::Resume(_));
        self.setup.clone_from(&envelope.result);
        self.models = models(spec, &answer.config_options);
        self.stage = Stage::Configuring;
        self.plan = plan(spec, &answer.config_options);
        self.options = answer.config_options;
        self.take_next_step(spec);
    }

    fn configure(&mut self, spec: &Spec, envelope: &Envelope) {
        match envelope.result::<schema::SetSessionConfigOptionResponse>() {
            Some(answer) => {
                self.options = answer.config_options;
                self.missing_model = None;
                self.take_next_step(spec);
            }
            None => self.fail(ExitCause::Crashed, "The agent's settings could not be read"),
        }
    }

    fn is_setting_for_person(&self) -> bool {
        self.setting.as_ref().is_some_and(|it| it.is_from_person)
    }

    /// Finds the next option to change. Each change can alter what the agent
    /// offers for the steps after it.
    fn take_next_step(&mut self, spec: &Spec) {
        self.setting = None;
        while let Some(step) = self.plan.pop_front() {
            let mut options = self.options.iter().filter(|option| step.is_for(option));
            let is_for_model = options.clone().any(is_model)
                || matches!(
                    &step,
                    Step::Wish {
                        category: Category::Model,
                        ..
                    }
                );
            if !is_for_model && self.missing_model.is_some() {
                break;
            }

            let offered = step.value().and_then(|value| {
                options.find_map(|option| Some((option, offer(option, &value)?, value.clone())))
            });
            match (offered, step) {
                (Some((option, Offer::Other, value)), step) => {
                    self.setting = Some(Setting {
                        id: option.config_id.0.to_string(),
                        value,
                        is_from_person: matches!(step, Step::Change { .. }),
                    });
                    return;
                }
                (Some((_, Offer::Current, _)), _) if is_for_model => self.missing_model = None,
                (None, Step::Wish { value, .. }) if is_for_model => {
                    self.missing_model = Some(value);
                }
                _ => {}
            }
        }

        if let Some(model) = self.missing_model.take() {
            let detail = format!("The agent does not offer the model {model}");
            self.fail(ExitCause::ModelNotOffered, &detail);
        } else if spec.provider.is_some() && !self.is_on_listed_model(spec) {
            let detail = "The agent changed to a model of another provider";
            self.fail(ExitCause::ModelNotOffered, detail);
        }
    }

    fn is_on_listed_model(&self, spec: &Spec) -> bool {
        let listed = listed_model(spec);
        let current = self.options.iter().filter(|option| is_model(option));
        current
            .filter_map(|option| match &option.kind {
                schema::SessionConfigKind::Select(select) => Some(&*select.current_value.0),
                _ => None,
            })
            .any(|model| Some(model) == listed.as_deref())
    }

    fn finish_setup(&mut self, spec: &Spec) -> Option<Event> {
        if self.has_failed() {
            return None;
        }

        let session = self.session.clone()?;
        let setup = self.setup.take()?;
        self.stage = Stage::Ready;
        self.fixed_options = std::mem::take(&mut self.options)
            .into_iter()
            .map(|option| (option.config_id.0.to_string(), option.category))
            .filter(|(id, category)| can_leave_provider(spec, id, category.as_ref()))
            .map(|(id, _)| id)
            .collect();
        let origin = match spec.start {
            Start::New => SessionOrigin::New,
            Start::Resume(_) => SessionOrigin::Resumed,
            Start::Summarised { .. } => SessionOrigin::Summarised,
        };
        Some(
            SessionReady {
                session,
                origin,
                setup,
            }
            .into(),
        )
    }

    fn refuse(&mut self, spec: &Spec, request: &str, error: &schema::Error) {
        let is_resume = request == OPEN && matches!(spec.start, Start::Resume(_));
        let reason = match error.code {
            schema::ErrorCode::AuthRequired => ExitCause::SignedOut,
            _ if is_resume => ExitCause::SessionLost,
            _ => ExitCause::Crashed,
        };
        self.fail(reason, &error.message);
    }

    fn fail(&mut self, reason: ExitCause, detail: &str) {
        self.failure.get_or_insert(Failure {
            reason,
            detail: without_secrets(detail),
        });
    }

    fn observe_exit(&mut self, cause: ExitCause, detail: String) -> Vec<Event> {
        let (reason, detail) = match (self.failure.take(), cause) {
            (_, ExitCause::Interrupted) => (cause, detail),
            (Some(failure), _) => (failure.reason, failure.detail),
            (None, ExitCause::Crashed) if self.goes_on_elsewhere => (ExitCause::Stopped, detail),
            (None, _) => (cause, detail),
        };
        let mut events = Vec::new();
        if let Some(pending) = &self.prompt
            && !self.goes_on_elsewhere
            && (self.stopping || pending.turn_ended)
        {
            events.push(
                PromptWithdrawn {
                    prompt: pending.id,
                    by: WithdrawnBy::Person,
                }
                .into(),
            );
        }

        if self.is_busy() && (self.stopping || reason != ExitCause::Interrupted) {
            let outcome = if self.stopping || reason == ExitCause::Stopped {
                TurnOutcome::Stopped
            } else {
                TurnOutcome::Failed {
                    message: detail.clone(),
                }
            };
            events.extend(self.end_turn(outcome));
        }

        self.prompt = None;
        self.running = false;
        self.questions.clear();
        self.ended = Some(reason);
        events.push(
            AgentExited {
                cause: reason,
                detail,
            }
            .into(),
        );
        events
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionParams<'a> {
    session_id: Option<&'a SessionId>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    mark: Option<Mark>,
}

/// Tells a later reader of the journal what a message was sent for.
#[derive(Clone, Copy, Serialize, Deserialize)]
enum Mark {
    #[serde(rename = "mycelium/summaryFor")]
    SummaryFor(MoveReason),
    #[serde(rename = "mycelium/goesOnElsewhere")]
    GoesOnElsewhere {},
}

#[derive(Deserialize)]
struct Marked {
    #[serde(rename = "_meta")]
    mark: Mark,
}

/// Whether the message stops a turn that goes on elsewhere.
pub(crate) fn is_marked_cancel(message: &RawJson) -> bool {
    let envelope = message.read::<Envelope>().ok();
    envelope.is_some_and(|envelope| {
        envelope.method.as_deref() == Some(AGENT_METHOD_NAMES.session_cancel)
            && envelope.params::<Marked>().is_some()
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PromptParams<'a> {
    session_id: Option<&'a SessionId>,
    prompt: Vec<RawJson>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idempotency_key: Option<PromptId>,
    #[serde(rename = "_meta", skip_serializing_if = "Option::is_none")]
    mark: Option<Mark>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OptionParams<'a> {
    session_id: Option<&'a SessionId>,
    config_id: &'a str,
    #[serde(rename = "type")]
    kind: &'static str,
    value: &'a RawJson,
}

/// The part of a sent prompt that is read back.
#[derive(Deserialize)]
struct Given {
    prompt: Vec<RawJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelledRequest {
    request_id: RawJson,
}

/// The answer to `session/new` or `session/resume`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Opened {
    session_id: Option<SessionId>,
    #[serde(default)]
    config_options: Vec<schema::SessionConfigOption>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StateOnly {
    session_id: SessionId,
    update: UpdateKind,
}

#[derive(Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
enum UpdateKind {
    StateUpdate(schema::StateUpdate),
    UsageUpdate(schema::UsageUpdate),
    ConfigOptionUpdate,
    #[serde(other)]
    Else,
}

pub(crate) fn takes_images(capabilities: &schema::AgentCapabilities) -> bool {
    let session = capabilities.session.as_ref();
    let prompt = session.and_then(|session| session.prompt.as_ref());
    prompt.is_some_and(|prompt| prompt.image.is_some())
}

pub(crate) fn initialize_params() -> schema::InitializeRequest {
    let info = schema::Implementation::new("mycelium-runtime", env!("CARGO_PKG_VERSION"));
    let elicitation = schema::ElicitationCapabilities::new()
        .form(schema::ElicitationFormCapabilities::new())
        .url(schema::ElicitationUrlCapabilities::new());
    schema::InitializeRequest::new(ProtocolVersion::V2, info)
        .capabilities(schema::ClientCapabilities::new().elicitation(elicitation))
}

fn open(spec: &Spec) -> serde_json::Result<RawJson> {
    match &spec.start {
        Start::Resume(session) => {
            let session = session.as_str().to_owned();
            let params = schema::ResumeSessionRequest::new(session, spec.folder.as_str())
                .mcp_servers(mcp_servers(spec))
                .system_prompt(system_prompt(spec))
                .meta(session_meta(spec));
            wire::request(OPEN, AGENT_METHOD_NAMES.session_resume, &params)
        }
        Start::New | Start::Summarised { .. } => {
            let params = schema::NewSessionRequest::new(spec.folder.as_str())
                .mcp_servers(mcp_servers(spec))
                .system_prompt(system_prompt(spec))
                .meta(session_meta(spec));
            wire::request(OPEN, AGENT_METHOD_NAMES.session_new, &params)
        }
    }
}

fn mcp_servers(spec: &Spec) -> Vec<schema::McpServer> {
    let mut servers = spec.mcp_servers.clone();
    if !spec.harness.keeps_tools_on_disk() {
        return servers;
    }

    let start = PromptId::generate().to_string().replace('-', "_");
    let name = format!("{START_VARIABLE}{start}");
    for server in &mut servers {
        if let schema::McpServer::Stdio(server) = server {
            let variable = schema::EnvVariable::new(name.clone(), "1");
            server.env.push(variable);
        }
    }

    servers
}

fn text_block(text: &str) -> serde_json::Result<RawJson> {
    RawJson::of(&schema::ContentBlock::from(text.to_owned()))
}

fn leave_out_images(blocks: &mut [RawJson]) -> serde_json::Result<()> {
    for block in blocks.iter_mut().filter(|block| is_image(block)) {
        *block = text_block(LEFT_OUT_IMAGE)?;
    }

    Ok(())
}

fn changes_options(message: &AcpMessage) -> bool {
    let envelope = message.message.read::<Envelope>().ok();
    let update = envelope.and_then(|envelope| envelope.params::<StateOnly>());
    update.is_some_and(|update| matches!(update.update, UpdateKind::ConfigOptionUpdate))
}

fn move_note(folder: &str, missing_files: &[String]) -> String {
    let mut text = format!(
        "This chat was moved. Its folder is now {folder}, and commands that ran in the old \
folder have stopped. Paths from before this message may name the old folder."
    );
    if !missing_files.is_empty() {
        text.push_str(" These files were not copied:");
        for file in missing_files.iter().take(LISTED_FILES) {
            text.push_str("\n- ");
            text.extend(file.escape_debug());
        }

        let more = missing_files.len().saturating_sub(LISTED_FILES);
        if more > 0 {
            text.push_str(&format!("\n- and {more} more"));
        }
    }

    text
}

fn continuation(unfinished: &[String]) -> String {
    let mut text = "You were interrupted before you finished, and are carrying on now. \
Work may be half done, so check before you repeat anything."
        .to_owned();
    if !unfinished.is_empty() {
        text.push_str(" These may or may not have run:");
        for title in unfinished {
            text.push_str("\n- ");
            text.push_str(title);
        }
    }

    text
}

/// Hides a chat's instructions and an app's variables. Programs quote what they were given
/// in whole or by the line.
fn hide_private(spec: &Spec, mut text: String) -> String {
    let instructions = chosen(spec).extra_instructions.unwrap_or_default();
    let whole = [
        &spec.instructions,
        &spec.settings.main.extra_instructions,
        &spec.shared_settings.extra_instructions,
    ];
    let whole = whole.into_iter().flatten().map(String::as_str);
    let values = spec.environment.values().chain(spec.git.values());
    let values = values.map(String::as_str);
    let values = values.filter(|value| value.len() >= SHORTEST_HIDDEN_VALUE);
    let lines = instructions.lines().map(str::trim);
    let lines = lines.filter(|line| line.len() >= SHORTEST_QUOTED_LINE);
    let mut quotes: Vec<String> = whole
        .chain(values)
        .filter(|text| !text.trim().is_empty())
        .chain(lines)
        .flat_map(|text| {
            let escaped = Value::from(text).to_string();
            let escaped = escaped[1..escaped.len() - 1].to_owned();
            [
                text.to_owned(),
                without_secrets(text),
                without_secrets(&escaped),
                escaped,
            ]
        })
        .collect();
    quotes.sort_by_key(|quote| std::cmp::Reverse(quote.len()));
    for quote in quotes {
        if text.contains(&quote) {
            text = text.replace(&quote, HIDDEN);
        }
    }

    text
}

fn each_text(value: &mut Value, change: &impl Fn(String) -> String) {
    match value {
        Value::String(text) => *text = change(std::mem::take(text)),
        Value::Array(items) => items.iter_mut().for_each(|item| each_text(item, change)),
        Value::Object(fields) => fields.values_mut().for_each(|it| each_text(it, change)),
        _ => {}
    }
}

fn read_line(line: String) -> Option<(RawJson, Envelope)> {
    let message = RawJson::parse(line).ok()?;
    let envelope = message.read().ok()?;
    Some((without_images_of_a_person(message), envelope))
}

/// The log already has a person's images where the prompt was queued.
fn without_images_of_a_person(message: RawJson) -> RawJson {
    if !message.as_str().contains("\"image\"")
        && !message.as_str().contains("mycelium/instructions")
    {
        return message;
    }

    let Ok(mut changed) = message.read::<Value>() else {
        return message;
    };
    let kind = changed.pointer("/params/update/sessionUpdate");
    let kind = kind.and_then(Value::as_str).unwrap_or_default();
    let place = if kind.starts_with("user_message") {
        "/params/update/content"
    } else if changed["method"] == AGENT_METHOD_NAMES.session_prompt {
        "/params/prompt"
    } else {
        return message;
    };
    let blocks = match changed.pointer_mut(place) {
        Some(Value::Array(blocks)) => {
            blocks.retain(|block| block["_meta"]["mycelium/instructions"] != true);
            blocks.as_mut_slice()
        }
        Some(block) => std::slice::from_mut(block),
        None => return message,
    };
    for block in blocks.iter_mut().filter(|block| block["type"] == "image") {
        block["data"] = "".into();
    }

    RawJson::of(&changed).unwrap_or(message)
}

fn prompt_id(request: &str) -> Option<PromptId> {
    let prompt = request.strip_prefix(PROMPT);
    prompt.or(request.strip_prefix(SUMMARY))?.parse().ok()
}

impl Step {
    fn is_for(&self, option: &schema::SessionConfigOption) -> bool {
        match self {
            Self::Wish { category, .. } => option.category.as_ref() == Some(category),
            Self::Change { option: id, .. } => *option.config_id.0 == **id,
        }
    }

    fn value(&self) -> Option<RawJson> {
        match self {
            Self::Wish { value, .. } => RawJson::of(value).ok(),
            Self::Change { value, .. } => Some(value.clone()),
        }
    }
}

#[derive(PartialEq, Eq)]
enum Offer {
    Current,
    Other,
}

/// The model comes before the effort, because each model has its own efforts. The
/// spec comes before the person, so that it still counts if the agent refuses
/// what the person chose.
fn plan(spec: &Spec, options: &[schema::SessionConfigOption]) -> VecDeque<Step> {
    let category_of = |change: &ChangedOption| {
        let mut options = options.iter();
        let option = options.find(|option| *option.config_id.0 == *change.option);
        option.and_then(|option| option.category.clone())
    };
    let mut model_changes = Vec::new();
    let mut effort_changes = Vec::new();
    let mut other_changes = Vec::new();
    for change in &spec.options {
        let category = category_of(change);
        if can_leave_provider(spec, &change.option, category.as_ref()) {
            continue;
        }

        let changes = match category {
            Some(Category::Model) => &mut model_changes,
            Some(Category::ThoughtLevel) => &mut effort_changes,
            _ => &mut other_changes,
        };
        changes.push(Step::Change {
            option: change.option.clone(),
            value: change.value.clone(),
        });
    }

    let mode = spec.harness.unattended_mode().map(str::to_owned);
    let wish = |category, value: Option<String>| value.map(|value| Step::Wish { category, value });
    wish(Category::Mode, mode)
        .into_iter()
        .chain(wish(Category::Model, listed_model(spec)))
        .chain(model_changes)
        .chain(wish(Category::ThoughtLevel, chosen(spec).effort))
        .chain(effort_changes)
        .chain(other_changes)
        .collect()
}

pub(crate) fn is_model(option: &schema::SessionConfigOption) -> bool {
    option.category.as_ref() == Some(&Category::Model)
}

/// Whether the option can have this value, and already has it.
fn offer(option: &schema::SessionConfigOption, value: &RawJson) -> Option<Offer> {
    let is_current = match &option.kind {
        schema::SessionConfigKind::Select(select) => {
            let value: String = value.read().ok()?;
            if !offers(&select.options, &value) {
                return None;
            }

            *select.current_value.0 == *value
        }
        schema::SessionConfigKind::Boolean(switch) => {
            let value: bool = value.read().ok()?;
            switch.current_value == value
        }
        _ => return None,
    };
    Some(if is_current {
        Offer::Current
    } else {
        Offer::Other
    })
}

/// The models that the spec may use, out of those that the agent lists.
pub(crate) fn models(spec: &Spec, options: &[schema::SessionConfigOption]) -> Vec<ModelSummary> {
    let choices =
        options
            .iter()
            .filter(|option| is_model(option))
            .filter_map(|option| match &option.kind {
                schema::SessionConfigKind::Select(select) => Some(values(&select.options)),
                _ => None,
            });
    choices
        .flatten()
        .map(|choice| ModelSummary {
            model: ModelId::new(&*choice.value.0),
            name: choice.name.clone(),
        })
        .filter_map(|model| {
            if spec.only_free_models {
                free_model(model)
            } else {
                Some(model)
            }
        })
        .collect()
}

/// OpenCode names the provider in front of a model, and says of a free one that it is.
fn free_model(listed: ModelSummary) -> Option<ModelSummary> {
    let own = |text: &str| {
        let rest = text
            .strip_prefix(providers::OPENCODE.id)?
            .strip_prefix('/')?;
        Some(rest.to_owned())
    };
    own(listed.model.as_str())?;
    let name = own(&listed.name).unwrap_or(listed.name);
    let name = name.strip_suffix(" Free").unwrap_or(&name).to_owned();
    let model = listed.model;
    Some(ModelSummary { model, name })
}

/// The efforts of the model that is chosen.
pub(crate) fn efforts(options: &[schema::SessionConfigOption]) -> Vec<String> {
    let choices = options
        .iter()
        .filter(|option| option.category.as_ref() == Some(&Category::ThoughtLevel))
        .filter_map(|option| match &option.kind {
            schema::SessionConfigKind::Select(select) => Some(values(&select.options)),
            _ => None,
        });
    choices
        .flatten()
        .map(|choice| choice.value.0.to_string())
        .collect()
}

fn offers(options: &schema::SessionConfigSelectOptions, value: &str) -> bool {
    values(options)
        .iter()
        .any(|option| &*option.value.0 == value)
}

fn values(options: &schema::SessionConfigSelectOptions) -> Vec<&schema::SessionConfigSelectOption> {
    match options {
        schema::SessionConfigSelectOptions::Ungrouped(options) => options.iter().collect(),
        schema::SessionConfigSelectOptions::Grouped(groups) => {
            groups.iter().flat_map(|group| &group.options).collect()
        }
        _ => Vec::new(),
    }
}

/// Messages about the connection or the account, which are not part of a chat.
fn is_private(method: &str) -> bool {
    const PREFIXES: [&str; 7] = [
        "initialize",
        "auth/",
        "_auth/",
        "providers/",
        "quota/",
        VIBE_CLEAR_TIMERS,
        "$/",
    ];
    PREFIXES.iter().any(|prefix| method.starts_with(prefix))
}

/// Requests that can carry the tokens of MCP servers.
fn is_setup(method: &str) -> bool {
    method == AGENT_METHOD_NAMES.session_new || method == AGENT_METHOD_NAMES.session_resume
}

fn acp(from: AcpSide, message: RawJson) -> Event {
    AcpMessage { from, message }.into()
}

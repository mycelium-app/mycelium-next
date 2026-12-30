use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use agent_client_protocol::{
    Agent, Client, Error, Result, Stdio, on_receive_notification, on_receive_request,
    v2::{ConnectionTo, Responder, schema},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::script::{Script, Step};

const ALLOW: &str = "allow";
const REJECT: &str = "reject";
const ANSWER: &str = "answer";
/// How long a crash waits, so that what was said before it is delivered.
const OUTPUT_DELIVERY: Duration = Duration::from_millis(50);

#[derive(Clone)]
pub struct MockAgent {
    script: Arc<Script>,
    sessions_folder: Option<PathBuf>,
    sessions: Arc<Mutex<HashMap<schema::SessionId, OpenSession>>>,
}

/// What a session needs to be resumed by another process.
#[derive(Clone, Serialize, Deserialize)]
struct SavedSession {
    cwd: schema::AbsolutePath,
    prompts_accepted: usize,
    history: Vec<schema::SessionUpdate>,
}

struct OpenSession {
    saved: SavedSession,
    running: bool,
    /// Goes up with each cancel. Work that began under a lower number stops.
    cancels: watch::Sender<u64>,
    prompts: mpsc::UnboundedSender<HeldPrompt>,
    message_ids_by_key: HashMap<schema::IdempotencyKey, watch::Receiver<Option<schema::MessageId>>>,
}

struct HeldPrompt {
    content: Vec<schema::ContentBlock>,
    responder: Responder<schema::PromptResponse>,
    message_id: watch::Sender<Option<schema::MessageId>>,
    cancels: watch::Receiver<u64>,
    cancels_when_sent: u64,
}

impl HeldPrompt {
    fn is_cancelled(&self) -> bool {
        *self.cancels.borrow() > self.cancels_when_sent
    }
}

struct Turn {
    agent: MockAgent,
    connection: ConnectionTo<Client>,
    session: schema::SessionId,
}

impl MockAgent {
    pub fn new(script: Script, sessions_folder: Option<PathBuf>) -> Self {
        Self {
            script: Arc::new(script),
            sessions_folder,
            sessions: Arc::default(),
        }
    }

    /// Speaks ACP on stdin and stdout until stdin closes.
    pub async fn run(self) -> Result<()> {
        let (new, resume, prompt, cancel, close) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        Agent
            .v2()
            .name("acp_mock")
            .on_receive_request(
                async |request: schema::InitializeRequest,
                       responder: Responder<schema::InitializeResponse>,
                       _connection: ConnectionTo<Client>| {
                    let capabilities = schema::AgentCapabilities::new()
                        .session(schema::SessionCapabilities::new());
                    let implementation =
                        schema::Implementation::new("acp_mock", env!("CARGO_PKG_VERSION"));
                    responder.respond(
                        schema::InitializeResponse::new(request.protocol_version, implementation)
                            .capabilities(capabilities),
                    )
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: schema::NewSessionRequest,
                            responder: Responder<schema::NewSessionResponse>,
                            connection: ConnectionTo<Client>| {
                    let id = schema::SessionId::new(format!("mock-{}", Uuid::new_v4()));
                    let saved = SavedSession {
                        cwd: request.cwd,
                        prompts_accepted: 0,
                        history: Vec::new(),
                    };
                    new.save(&id, &saved)?;
                    new.open(&id, saved, &connection)?;
                    responder.respond(schema::NewSessionResponse::new(id.clone()))?;
                    send(&connection, &id, idle(None, None))
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: schema::ResumeSessionRequest,
                            responder: Responder<schema::ResumeSessionResponse>,
                            connection: ConnectionTo<Client>| {
                    match resume.resume(&request, &connection) {
                        Ok(()) => responder.respond(schema::ResumeSessionResponse::new()),
                        Err(error) => responder.respond_with_error(error),
                    }
                },
                on_receive_request!(),
            )
            .on_receive_request(
                async move |request: schema::PromptRequest,
                            responder: Responder<schema::PromptResponse>,
                            connection: ConnectionTo<Client>| {
                    prompt.accept_prompt(request, responder, &connection)
                },
                on_receive_request!(),
            )
            .on_receive_notification(
                async move |notification: schema::CancelSessionNotification,
                            _connection: ConnectionTo<Client>| {
                    if let Some(session) = cancel.lock().get(&notification.session_id) {
                        session.cancels.send_modify(|count| *count += 1);
                    }

                    Ok(())
                },
                on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: schema::CloseSessionRequest,
                            responder: Responder<schema::CloseSessionResponse>,
                            _connection: ConnectionTo<Client>| {
                    let closed = close.lock().remove(&request.session_id);
                    if let Some(session) = closed {
                        session.cancels.send_modify(|count| *count += 1);
                    }

                    responder.respond(schema::CloseSessionResponse::new())
                },
                on_receive_request!(),
            )
            .connect_to(Stdio::new())
            .await
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<schema::SessionId, OpenSession>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn open(
        &self,
        id: &schema::SessionId,
        saved: SavedSession,
        connection: &ConnectionTo<Client>,
    ) -> Result<()> {
        let (prompts, held) = mpsc::unbounded_channel();
        let session = OpenSession {
            saved,
            running: false,
            cancels: watch::Sender::new(0),
            prompts,
            message_ids_by_key: HashMap::new(),
        };
        self.lock().insert(id.clone(), session);

        let turn = Turn {
            agent: self.clone(),
            connection: connection.clone(),
            session: id.clone(),
        };
        connection.spawn(turn.take_prompts(held))
    }

    fn resume(
        &self,
        request: &schema::ResumeSessionRequest,
        connection: &ConnectionTo<Client>,
    ) -> Result<()> {
        let id = &request.session_id;
        let already_open = self.lock().get(id).map(|session| session.saved.clone());
        let is_open = already_open.is_some();
        let saved = already_open
            .or_else(|| self.load(id))
            .filter(|_| !self.script.forgets_sessions)
            .ok_or_else(|| Error::from(schema::Error::session_not_found(id.clone())))?;
        if saved.cwd != request.cwd {
            return Err(invalid("the session belongs to a different folder"));
        }

        let history = saved.history.clone();
        if !is_open {
            self.open(id, saved, connection)?;
        }

        if request.replay_from.is_some() {
            for update in history {
                send(connection, id, update)?;
            }

            let complete = schema::SessionUpdate::ReplayComplete(schema::ReplayComplete::new());
            send(connection, id, complete)?;
        }

        let is_running = self.lock().get(id).is_some_and(|session| session.running);
        send(
            connection,
            id,
            if is_running {
                running()
            } else {
                idle(None, None)
            },
        )
    }

    fn accept_prompt(
        &self,
        request: schema::PromptRequest,
        responder: Responder<schema::PromptResponse>,
        connection: &ConnectionTo<Client>,
    ) -> Result<()> {
        let mut sessions = self.lock();
        let Some(session) = sessions.get_mut(&request.session_id) else {
            let error = schema::Error::session_not_found(request.session_id);
            return responder.respond_with_error(error.into());
        };
        if let Some(key) = &request.idempotency_key
            && let Some(first) = session.message_ids_by_key.get(key)
        {
            return connection.spawn(answer_repeat(first.clone(), responder));
        }

        if request.prompt.is_empty() {
            return responder.respond_with_error(invalid("the prompt is empty"));
        }

        let (message_id, message_id_for_repeats) = watch::channel(None);
        if let Some(key) = request.idempotency_key {
            session
                .message_ids_by_key
                .insert(key, message_id_for_repeats);
        }

        let cancels = session.cancels.subscribe();
        let cancels_when_sent = *cancels.borrow();
        session
            .prompts
            .send(HeldPrompt {
                content: request.prompt,
                responder,
                message_id,
                cancels,
                cancels_when_sent,
            })
            .map_err(Error::into_internal_error)
    }

    fn record(&self, id: &schema::SessionId, change: impl FnOnce(&mut SavedSession)) -> Result<()> {
        let saved = {
            let mut sessions = self.lock();
            let Some(session) = sessions.get_mut(id) else {
                return Ok(());
            };
            change(&mut session.saved);
            session.saved.clone()
        };
        self.save(id, &saved)
    }

    fn set_running(&self, id: &schema::SessionId, running: bool) {
        if let Some(session) = self.lock().get_mut(id) {
            session.running = running;
        }
    }

    fn load(&self, id: &schema::SessionId) -> Option<SavedSession> {
        let json = fs::read(self.session_file(id)?).ok()?;
        serde_json::from_slice(&json).ok()
    }

    fn save(&self, id: &schema::SessionId, saved: &SavedSession) -> Result<()> {
        let Some(path) = self.session_file(id) else {
            return Ok(());
        };
        let json = serde_json::to_vec(saved).map_err(Error::into_internal_error)?;
        let unfinished = path.with_extension("unfinished");
        fs::write(&unfinished, json).map_err(Error::into_internal_error)?;
        fs::rename(unfinished, path).map_err(Error::into_internal_error)
    }

    fn session_file(&self, id: &schema::SessionId) -> Option<PathBuf> {
        let folder = self.sessions_folder.as_ref()?;
        Some(folder.join(format!("{id}.json")))
    }
}

impl Turn {
    async fn take_prompts(self, mut held: mpsc::UnboundedReceiver<HeldPrompt>) -> Result<()> {
        while let Some(prompt) = held.recv().await {
            if prompt.is_cancelled() {
                prompt
                    .responder
                    .respond_with_error(Error::request_cancelled())?;
                continue;
            }

            self.run(prompt).await?;
        }

        Ok(())
    }

    async fn run(&self, prompt: HeldPrompt) -> Result<()> {
        let id = new_message_id();
        let user_message = schema::SessionUpdate::UserMessage(
            schema::UserMessage::new(id.clone()).content(prompt.content.clone()),
        );
        let mut turn_number = 0;
        self.agent.record(&self.session, |saved| {
            turn_number = saved.prompts_accepted;
            saved.prompts_accepted += 1;
            saved.history.push(user_message.clone());
        })?;
        prompt.message_id.send_replace(Some(id.clone()));
        prompt.responder.respond(schema::PromptResponse::new(id))?;
        self.agent.set_running(&self.session, true);
        self.send(user_message)?;
        self.send(running())?;

        let echo = [Step::Say {
            text: format!("Echo: {}", text_of(&prompt.content)),
            pause_ms: 0,
        }];
        let scripted = self.agent.script.turns.get(turn_number);
        let steps = scripted.map_or(&echo[..], Vec::as_slice);
        let mut cancels = prompt.cancels;
        let cancelled = async move {
            let _ = cancels
                .wait_for(|count| *count > prompt.cancels_when_sent)
                .await;
        };
        let stop_reason = tokio::select! {
            biased;
            () = cancelled, if !ignores_cancel(steps) => schema::StopReason::Cancelled,
            result = self.follow(steps) => result?,
        };

        self.agent.set_running(&self.session, false);
        self.send(idle(Some(stop_reason), self.agent.script.tokens))
    }

    async fn follow(&self, steps: &[Step]) -> Result<schema::StopReason> {
        for step in steps {
            match step {
                Step::Say { text, pause_ms } => {
                    self.say(text, Duration::from_millis(*pause_ms)).await?;
                }
                Step::Ask { title } => self.ask(title).await?,
                Step::Question { message } => self.question(message).await?,
                Step::UseTool { title, finishes } => self.use_tool(title, *finishes)?,
                Step::Hang { .. } => std::future::pending().await,
                Step::UsageLimit => {
                    let limit =
                        schema::ErrorStopReason::new().error(schema::Error::quota_exceeded());
                    return Ok(schema::StopReason::Error(limit));
                }
                Step::Crash { code } => {
                    tokio::time::sleep(OUTPUT_DELIVERY).await;
                    std::process::exit(*code);
                }
            }
        }

        Ok(schema::StopReason::EndTurn)
    }

    async fn say(&self, text: &str, pause: Duration) -> Result<()> {
        let id = new_message_id();
        for word in text.split_inclusive(' ') {
            let chunk = schema::ContentChunk::new(word.into(), id.clone());
            self.send(schema::SessionUpdate::AgentMessageChunk(chunk))?;
            tokio::time::sleep(pause).await;
        }

        let message = schema::AgentMessage::new(id).content(vec![text.into()]);
        let message = schema::SessionUpdate::AgentMessage(message);
        self.agent
            .record(&self.session, |saved| saved.history.push(message.clone()))?;
        self.send(message)
    }

    async fn ask(&self, title: &str) -> Result<()> {
        let options = vec![
            schema::PermissionOption::new(ALLOW, "Allow", schema::PermissionOptionKind::AllowOnce),
            schema::PermissionOption::new(
                REJECT,
                "Reject",
                schema::PermissionOptionKind::RejectOnce,
            ),
        ];
        self.send(waiting())?;
        let request = schema::RequestPermissionRequest::new(self.session.clone(), title, options);
        let answer = self.connection.send_request(request).block_task().await?;
        self.send(running())?;
        let chosen = match answer.outcome {
            schema::RequestPermissionOutcome::Selected(selected) => selected.option_id.to_string(),
            _ => "nothing".to_owned(),
        };
        self.say(&format!("Chosen: {chosen}"), Duration::ZERO).await
    }

    async fn question(&self, message: &str) -> Result<()> {
        self.send(waiting())?;
        let form = schema::ElicitationFormMode::new(
            schema::ElicitationSessionScope::new(self.session.clone()),
            schema::ElicitationSchema::new().string(ANSWER, true),
        );
        let request = schema::CreateElicitationRequest::new(form, message);
        let response = self.connection.send_request(request).block_task().await?;
        self.send(running())?;
        let answer = match response.action {
            schema::ElicitationAction::Accept(accepted) => accepted
                .content
                .and_then(|mut content| content.swap_remove(ANSWER)),
            _ => None,
        };
        let said = match answer {
            Some(schema::ElicitationContentValue::String(text)) => format!("Answered: {text}"),
            _ => "Not answered".to_owned(),
        };
        self.say(&said, Duration::ZERO).await
    }

    fn use_tool(&self, title: &str, finishes: bool) -> Result<()> {
        let id = schema::ToolCallId::new(format!("tool-{}", Uuid::new_v4()));
        let call = |status| {
            schema::SessionUpdate::ToolCallUpdate(
                schema::ToolCallUpdate::new(id.clone())
                    .title(title)
                    .status(status),
            )
        };
        self.send(call(schema::ToolCallStatus::InProgress))?;
        if finishes {
            self.send(call(schema::ToolCallStatus::Completed))?;
        }

        Ok(())
    }

    fn send(&self, update: schema::SessionUpdate) -> Result<()> {
        send(&self.connection, &self.session, update)
    }
}

async fn answer_repeat(
    mut first: watch::Receiver<Option<schema::MessageId>>,
    responder: Responder<schema::PromptResponse>,
) -> Result<()> {
    let accepted = first
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|id| id.clone());
    match accepted {
        Some(id) => responder.respond(schema::PromptResponse::new(id)),
        None => responder.respond_with_error(Error::request_cancelled()),
    }
}

fn send(
    connection: &ConnectionTo<Client>,
    session: &schema::SessionId,
    update: schema::SessionUpdate,
) -> Result<()> {
    connection.send_notification(schema::UpdateSessionNotification::new(
        session.clone(),
        update,
    ))
}

fn running() -> schema::SessionUpdate {
    schema::SessionUpdate::StateUpdate(schema::StateUpdate::Running(
        schema::RunningStateUpdate::new(),
    ))
}

fn waiting() -> schema::SessionUpdate {
    schema::SessionUpdate::StateUpdate(schema::StateUpdate::RequiresAction(
        schema::RequiresActionStateUpdate::new(),
    ))
}

fn idle(stop_reason: Option<schema::StopReason>, tokens: Option<u64>) -> schema::SessionUpdate {
    let meta = tokens.map(|tokens| {
        let of_model = json!({ "model": "mock", "token_count": { "totalTokens": tokens } });
        let quota = json!({ "model_usage": [of_model] });
        schema::Meta::from_iter([("quota".to_owned(), quota)])
    });

    schema::SessionUpdate::StateUpdate(schema::StateUpdate::Idle(
        schema::IdleStateUpdate::new()
            .stop_reason(stop_reason)
            .meta(meta),
    ))
}

fn ignores_cancel(steps: &[Step]) -> bool {
    steps.iter().any(|step| {
        matches!(
            step,
            Step::Hang {
                ignore_cancel: true
            }
        )
    })
}

fn new_message_id() -> schema::MessageId {
    schema::MessageId::new(format!("message-{}", Uuid::new_v4()))
}

fn text_of(content: &[schema::ContentBlock]) -> String {
    let texts = content.iter().filter_map(|block| match block {
        schema::ContentBlock::Text(text) => Some(text.text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join(" ")
}

fn invalid(problem: &str) -> Error {
    Error::invalid_params().data(problem.to_owned())
}

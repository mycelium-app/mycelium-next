//! Passes messages between the app and Runtime.

use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    time::Duration,
};

use runtime_protocol::{
    client::ConnectError,
    command::{ChatSummary, Command, CommandError, FollowFrom, FromServer, Reply, StartChat},
    id::{ChatId, Mark, PromptId, Timestamp},
    log::ChatFolder,
    raw::RawJson,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
    task::JoinSet,
    time::{sleep, timeout},
};
use uuid::Uuid;

use crate::{
    app::{
        App, Failure, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND, Message,
        PARSE_ERROR, UNSUPPORTED_VERSION,
    },
    link::{self, NOT_RUNNING, News},
    session::{
        Dialect, Effect, Fields, Opening, Session, is_uncertain, not_found, not_open, read_field,
        refusal,
    },
    v1,
};

/// How long commands may still take to reach the server after the app closed.
const FINISH_WITHIN: Duration = Duration::from_secs(5);
/// An app may answer by itself, so asking again at once could go on without a pause.
const ASK_AGAIN_AFTER: Duration = Duration::from_secs(2);

/// Why a command was sent, to know what to do with its answer.
enum Purpose {
    StartChat {
        request: RawJson,
        chat: ChatId,
    },
    Follow {
        chat: ChatId,
        /// Only the answer to a chat's latest follow counts.
        follow: u64,
        is_opening: bool,
    },
    ListChats {
        request: RawJson,
        folder: Option<String>,
    },
    Prompt {
        chat: ChatId,
        prompt: PromptId,
    },
    SetOption {
        request: RawJson,
        chat: ChatId,
        option: String,
        value: RawJson,
    },
    AnswerAgent {
        chat: ChatId,
        request: Mark,
    },
    /// Its effect shows in the log, and nothing waits for the answer.
    Other,
}

impl Purpose {
    /// Whether a request of the app waits for the answer.
    fn is_awaited(&self) -> bool {
        match self {
            Self::StartChat { .. }
            | Self::ListChats { .. }
            | Self::Prompt { .. }
            | Self::SetOption { .. } => true,
            Self::Follow { is_opening, .. } => *is_opening,
            Self::AnswerAgent { .. } | Self::Other => false,
        }
    }
}

type Commands = UnboundedSender<(Command, Purpose)>;

struct Bridge {
    app: App,
    socket: PathBuf,
    version: &'static str,
    connected: Option<Connected>,
    sessions: HashMap<ChatId, Session>,
    /// The latest follow of each open chat.
    follows: HashMap<ChatId, u64>,
    last_follow: u64,
    /// Requests of agents that the app has not answered, by our request ID.
    questions: HashMap<u64, (ChatId, Mark)>,
    last_question: u64,
    /// Requests to show again, because their answer did not arrive.
    to_ask_again: JoinSet<(ChatId, Mark)>,
}

struct Connected {
    commands: Commands,
    news: UnboundedReceiver<News<Purpose>>,
    /// `None` is version 2.
    v1: Option<v1::Abilities>,
    can_elicit: bool,
}

/// Runs until the app closes stdin.
pub async fn run(socket: PathBuf, version: &'static str) -> Result<(), ConnectError> {
    let (app, writer) = App::start();
    let mut bridge = Bridge {
        app,
        socket,
        version,
        connected: None,
        sessions: HashMap::new(),
        follows: HashMap::new(),
        last_follow: 0,
        questions: HashMap::new(),
        last_question: 0,
        to_ask_again: JoinSet::new(),
    };
    let result = bridge.pass_messages().await;
    drop(bridge);
    let _ = writer.await;
    result
}

/// A date as ACP writes it: RFC 3339, in UTC.
pub fn date(at: Timestamp) -> Option<String> {
    let milliseconds = i64::try_from(at.0).ok()?;
    let timestamp = jiff::Timestamp::from_millisecond(milliseconds).ok()?;
    Some(timestamp.to_string())
}

impl Bridge {
    async fn pass_messages(&mut self) -> Result<(), ConnectError> {
        let mut lines = BufReader::new(tokio::io::stdin()).split(b'\n');
        loop {
            tokio::select! {
                line = lines.next_segment() => match line {
                    Ok(Some(line)) => self.app_said(&line).await?,
                    Ok(None) | Err(_) => break,
                },
                news = next_news(&mut self.connected) => self.runtime_said(news)?,
                Some(Ok((chat, request))) = self.to_ask_again.join_next() => {
                    self.with_session(chat, |session| session.answer_lost(request));
                }
            }
        }

        for chat in self.sessions.keys().copied().collect::<Vec<_>>() {
            self.with_session(chat, Session::send_held_prompts);
        }

        if let Some(Connected {
            commands, mut news, ..
        }) = self.connected.take()
        {
            drop(commands);
            let _ = timeout(FINISH_WITHIN, async {
                while news.recv().await.is_some() {}
            })
            .await;
        }

        Ok(())
    }

    async fn app_said(&mut self, line: &[u8]) -> Result<(), ConnectError> {
        if line.trim_ascii().is_empty() {
            return Ok(());
        }

        let Ok(message) = serde_json::from_slice::<Message>(line) else {
            let nothing = RawJson::of(&()).expect("null is valid JSON");
            let error = Failure::new(PARSE_ERROR, "This line is not a JSON-RPC message.");
            self.app.refuse(&nothing, &error);
            return Ok(());
        };
        let params = message
            .params
            .and_then(|params| params.read::<Fields>().ok())
            .unwrap_or_default();
        match (message.id, message.method) {
            (Some(id), Some(method)) => {
                if let Err(error) = self.request(&id, &method, &params).await {
                    self.app.refuse(&id, &error);
                }
            }
            (None, Some(method)) => self.notification(&method, &params),
            (Some(id), None) => self.answer(&id, message.result),
            (None, None) => {}
        }

        Ok(())
    }

    async fn request(
        &mut self,
        id: &RawJson,
        method: &str,
        params: &Fields,
    ) -> Result<(), Failure> {
        if method == "initialize" {
            return self.initialize(id, params).await;
        }

        let Some(connected) = &self.connected else {
            return Err(Failure::new(INVALID_REQUEST, "Send `initialize` first."));
        };
        let is_v1 = connected.v1.is_some();
        match method {
            "session/new" => self.new_session(id, params),
            "session/load" if is_v1 => self.open_session(id, params, Opening::WithHistory),
            "session/resume" => {
                let from: Option<Fields> = read_field(params, "replayFrom");
                let kind = from.map(|from| read_field::<String>(&from, "type"));
                let opening = match kind {
                    None => Opening::WithoutHistory,
                    Some(Some(kind)) if kind == "start" && !is_v1 => Opening::WithHistory,
                    Some(_) => {
                        let message = "`replayFrom` can only be `start`.";
                        return Err(Failure::new(INVALID_PARAMS, message));
                    }
                };
                self.open_session(id, params, opening)
            }
            "session/list" => {
                let purpose = Purpose::ListChats {
                    request: id.clone(),
                    folder: read_field(params, "cwd"),
                };
                let tags = BTreeSet::new();
                self.send(Command::ListChats { tags }, purpose);
                Ok(())
            }
            "session/prompt" => self.prompt(id, params),
            "session/set_config_option" => self.set_option(id, params),
            "session/close" => {
                self.close_session(session_id(params)?);
                self.app.answer(id, json!({}));
                Ok(())
            }
            _ => {
                let message = format!("Mycelium Runtime does not support `{method}`.");
                Err(Failure::new(METHOD_NOT_FOUND, message))
            }
        }
    }

    async fn initialize(&mut self, id: &RawJson, params: &Fields) -> Result<(), Failure> {
        let requested: u16 = read_field(params, "protocolVersion").ok_or_else(|| {
            Failure::new(INVALID_PARAMS, "`protocolVersion` must be a whole number.")
        })?;
        if requested == 0 {
            return Err(Failure {
                data: Some(json!({ "requested": requested, "supported": [1, 2] })),
                ..Failure::new(UNSUPPORTED_VERSION, "Unsupported protocol version")
            });
        }

        if !self.sessions.is_empty() {
            let message = "Close every session before a second `initialize`.";
            return Err(Failure::new(INVALID_REQUEST, message));
        }

        let started = link::start(self.socket.clone(), Purpose::is_awaited).await;
        let (commands, news) = started.map_err(|error| {
            let message = match error {
                ConnectError::NotRunning(_) => NOT_RUNNING.to_owned(),
                other => other.to_string(),
            };
            eprintln!("runtime_connect: {message}");
            Failure::new(INTERNAL_ERROR, message)
        })?;

        let is_v1 = requested == 1;
        let name = if is_v1 {
            "clientCapabilities"
        } else {
            "capabilities"
        };
        let abilities: Value = read_field(params, name).unwrap_or_default();
        self.connected = Some(Connected {
            commands,
            news,
            v1: is_v1.then(|| v1::Abilities::read(&abilities)),
            can_elicit: abilities["elicitation"].is_object(),
        });

        let info = json!({
            "name": "mycelium-runtime",
            "title": "Mycelium Runtime",
            "version": self.version,
        });
        let result = if is_v1 {
            json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "image": true, "embeddedContext": true },
                    "sessionCapabilities": { "list": {}, "resume": {}, "close": {} },
                },
                "agentInfo": info,
            })
        } else {
            json!({
                "protocolVersion": 2,
                "capabilities": {
                    "session": { "prompt": { "image": {}, "embeddedContext": {} } },
                },
                "info": info,
            })
        };
        self.app.answer(id, result);
        Ok(())
    }

    fn new_session(&mut self, id: &RawJson, params: &Fields) -> Result<(), Failure> {
        let folder: String = read_field(params, "cwd")
            .filter(|folder| PathBuf::from(folder).is_absolute())
            .ok_or_else(|| Failure::new(INVALID_PARAMS, "`cwd` must be an absolute path."))?;
        let chat = ChatId::generate();
        let start = StartChat {
            chat,
            group: None,
            folder: ChatFolder::Chosen(folder),
            tags: BTreeSet::new(),
            route: None,
            place: Default::default(),
            inputs: Default::default(),
            limits: Default::default(),
            agent: None,
            repository: None,
        };
        let purpose = Purpose::StartChat {
            request: id.clone(),
            chat,
        };
        self.send(Command::StartChat(start), purpose);
        Ok(())
    }

    fn open_session(
        &mut self,
        id: &RawJson,
        params: &Fields,
        opening: Opening,
    ) -> Result<(), Failure> {
        let chat = session_id(params)?;
        self.follow(id, chat, opening);
        Ok(())
    }

    fn follow(&mut self, id: &RawJson, chat: ChatId, opening: Opening) {
        let dialect = match self.connected.as_ref().and_then(|connected| connected.v1) {
            Some(abilities) => Dialect::V1(Box::new(v1::Translator::new(abilities))),
            None => Dialect::V2,
        };
        let mut session = Session::new(chat, self.app.clone(), dialect, opening, id.clone());
        if let Some(mut earlier) = self.sessions.remove(&chat) {
            session.continue_from(&mut earlier);
            earlier.close();
            self.withdraw_questions(chat);
            self.send(Command::Unfollow { chat }, Purpose::Other);
        }

        self.sessions.insert(chat, session);
        self.follow_from_start(chat);
    }

    fn follow_from_start(&mut self, chat: ChatId) {
        self.last_follow += 1;
        let follow = self.last_follow;
        let session = self.sessions.get(&chat);
        let is_opening = session.is_some_and(Session::is_opening);
        self.follows.insert(chat, follow);
        let from = FollowFrom::Start;
        self.send(
            Command::Follow { chat, from },
            Purpose::Follow {
                chat,
                follow,
                is_opening,
            },
        );
    }

    fn close_session(&mut self, chat: ChatId) {
        let Some(mut session) = self.sessions.remove(&chat) else {
            return;
        };
        let effects = session.close();
        self.apply(chat, effects);
        self.withdraw_questions(chat);
        self.send(Command::Unfollow { chat }, Purpose::Other);
    }

    fn prompt(&mut self, id: &RawJson, params: &Fields) -> Result<(), Failure> {
        let chat = session_id(params)?;
        let content = params
            .get("prompt")
            .filter(|content| {
                content
                    .read::<Vec<Value>>()
                    .is_ok_and(|blocks| !blocks.is_empty())
            })
            .ok_or_else(|| Failure::new(INVALID_PARAMS, "`prompt` must be a list of content."))?;
        let session = self.sessions.get_mut(&chat).ok_or_else(|| not_open(chat))?;
        let prompt = match idempotency_key(params)? {
            Some(key) => (0..)
                .map(|attempt| prompt_for_key(chat, &key, attempt))
                .find(|prompt| !session.was_withdrawn(*prompt))
                .expect("a chat has a limited number of prompts"),
            None => PromptId::generate(),
        };
        if session.prompt(prompt, id.clone(), content) {
            let command = Command::SendPrompt {
                chat,
                prompt,
                content: content.clone(),
            };
            self.send(command, Purpose::Prompt { chat, prompt });
        }

        Ok(())
    }

    fn set_option(&mut self, id: &RawJson, params: &Fields) -> Result<(), Failure> {
        let chat = session_id(params)?;
        if !self.sessions.contains_key(&chat) {
            return Err(not_open(chat));
        }

        let option: Option<String> = read_field(params, "configId");
        let (Some(option), Some(value)) = (option, params.get("value")) else {
            let message = "`configId` and `value` are required.";
            return Err(Failure::new(INVALID_PARAMS, message));
        };
        let command = Command::SetOption {
            chat,
            option: option.clone(),
            value: value.clone(),
        };
        let purpose = Purpose::SetOption {
            request: id.clone(),
            chat,
            option,
            value: value.clone(),
        };
        self.send(command, purpose);
        Ok(())
    }

    fn notification(&mut self, method: &str, params: &Fields) {
        match method {
            "session/cancel" => {
                let Ok(chat) = session_id(params) else {
                    return;
                };
                if let Some(session) = self.sessions.get_mut(&chat) {
                    let effects = session.cancel();
                    self.apply(chat, effects);
                }
            }
            "$/cancel_request" => {
                let Some(request) = params.get("requestId") else {
                    return;
                };
                let withdrawn = self.sessions.iter_mut().find_map(|(chat, session)| {
                    let effect = session.cancel_request(request)?;
                    Some((*chat, effect))
                });
                if let Some((chat, effect)) = withdrawn {
                    self.apply(chat, vec![effect]);
                }
            }
            _ => {}
        }
    }

    /// The app answered a request of an agent.
    fn answer(&mut self, id: &RawJson, result: Option<RawJson>) {
        let question = id.read().ok().and_then(|id| self.questions.remove(&id));
        let Some((chat, request)) = question else {
            return;
        };
        let Some(result) = result else {
            eprintln!("runtime_connect: the app could not answer a question of the agent");
            return;
        };
        let command = Command::AnswerAgent {
            chat,
            request,
            result,
        };
        self.send(command, Purpose::AnswerAgent { chat, request });
    }

    fn runtime_said(&mut self, news: News<Purpose>) -> Result<(), ConnectError> {
        match news {
            News::Answer { tag, result } => self.command_answered(tag, result),
            News::Server(FromServer::Entries { chat, entries }) => {
                self.with_session(chat, |session| session.read(entries));
            }
            News::Server(FromServer::ChatGone { chat }) => {
                self.end_session(chat, &not_found(chat));
            }
            News::Unfollowed { chat, error } => self.end_session(chat, &refusal(error)),
            News::Server(FromServer::Rewound { chat, to }) => {
                self.withdraw_questions(chat);
                self.with_session(chat, |session| session.rewound(to));
            }
            News::Server(
                FromServer::Hello { .. }
                | FromServer::Answer { .. }
                | FromServer::StatusChanged { .. }
                | FromServer::ChatChanged(_)
                | FromServer::MachineJoining { .. }
                | FromServer::NetworkChanged
                | FromServer::SignIn(_)
                | FromServer::App(_),
            ) => {}
            News::Away => {
                let why = Failure::new(INTERNAL_ERROR, NOT_RUNNING);
                for chat in self.sessions.keys().copied().collect::<Vec<_>>() {
                    if self.sessions[&chat].is_opening() {
                        self.end_session(chat, &why);
                        self.send(Command::Unfollow { chat }, Purpose::Other);
                    } else {
                        self.with_session(chat, |session| session.server_is_away(&why));
                    }
                }
            }
            News::Lost(error) => {
                let why = Failure::new(INTERNAL_ERROR, error.to_string());
                for chat in self.sessions.keys().copied().collect::<Vec<_>>() {
                    self.end_session(chat, &why);
                }

                return Err(error);
            }
        }

        Ok(())
    }

    fn command_answered(&mut self, purpose: Purpose, result: Result<Reply, CommandError>) {
        match (purpose, result) {
            (Purpose::StartChat { request, chat }, Ok(_)) => {
                self.follow(&request, chat, Opening::New);
            }
            (
                Purpose::StartChat { request, .. }
                | Purpose::ListChats { request, .. }
                | Purpose::SetOption { request, .. },
                Err(error),
            ) => {
                self.app.refuse(&request, &refusal(error));
            }
            (Purpose::Follow { chat, follow, .. }, result) => {
                if self.follows.get(&chat) != Some(&follow) {
                    return;
                }

                match result {
                    Ok(Reply::Following { newest, .. }) => {
                        let newest = newest.map(|newest| newest.position);
                        self.with_session(chat, |session| session.followed(newest));
                    }
                    Ok(_) => {}
                    Err(error) => self.end_session(chat, &refusal(error)),
                }
            }
            (Purpose::ListChats { request, folder }, Ok(reply)) => {
                let Reply::Chats(chats) = reply else {
                    return;
                };
                let sessions: Vec<Value> = chats
                    .iter()
                    .filter_map(|chat| listed(chat, folder.as_deref()))
                    .collect();
                self.app.answer(&request, json!({ "sessions": sessions }));
            }
            (Purpose::Prompt { chat, prompt }, Err(error)) => {
                self.with_session(chat, |session| session.prompt_refused(prompt, error));
            }
            (
                Purpose::SetOption {
                    request,
                    chat,
                    option,
                    value,
                },
                Ok(_),
            ) => match self.sessions.get_mut(&chat) {
                Some(session) => session.option_changed(&request, &option, &value),
                None => self.app.refuse(&request, &not_open(chat)),
            },
            (Purpose::AnswerAgent { chat, request }, Err(error)) if is_uncertain(&error) => {
                self.to_ask_again.spawn(async move {
                    sleep(ASK_AGAIN_AFTER).await;
                    (chat, request)
                });
            }
            (Purpose::Prompt { .. } | Purpose::AnswerAgent { .. } | Purpose::Other, Ok(_)) => {}
            (Purpose::AnswerAgent { .. } | Purpose::Other, Err(error)) => {
                eprintln!("runtime_connect: {}", error.message)
            }
        }
    }

    fn end_session(&mut self, chat: ChatId, why: &Failure) {
        if let Some(mut session) = self.sessions.remove(&chat) {
            let effects = session.end(why);
            self.apply(chat, effects);
            self.withdraw_questions(chat);
        }
    }

    fn with_session(&mut self, chat: ChatId, change: impl FnOnce(&mut Session) -> Vec<Effect>) {
        if let Some(session) = self.sessions.get_mut(&chat) {
            let effects = change(session);
            self.apply(chat, effects);
        }
    }

    fn apply(&mut self, chat: ChatId, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Ask {
                    request,
                    method,
                    params,
                } => self.ask(chat, request, &method, &params),
                Effect::StopAsking(request) => {
                    self.withdraw_matching(|question| *question == (chat, request));
                }
                Effect::Withdraw(prompt) => {
                    self.send(Command::WithdrawPrompt { chat, prompt }, Purpose::Other);
                }
                Effect::SendAgain { prompt, content } => {
                    let command = Command::SendPrompt {
                        chat,
                        prompt,
                        content,
                    };
                    self.send(command, Purpose::Prompt { chat, prompt });
                }
                Effect::FollowAgain => {
                    self.send(Command::Unfollow { chat }, Purpose::Other);
                    self.follow_from_start(chat);
                }
                Effect::StopTurn(turn) => {
                    self.send(turn.stop(chat), Purpose::Other);
                }
            }
        }
    }

    fn ask(&mut self, chat: ChatId, request: Mark, method: &str, params: &RawJson) {
        let can_elicit = self.connected.as_ref().is_some_and(|app| app.can_elicit);
        let params = match (method, self.sessions.get_mut(&chat)) {
            ("session/request_permission", Some(session)) => {
                session.translate_question(request.position, params)
            }
            (_, Some(_)) if can_elicit => params.clone(),
            _ => return,
        };
        self.last_question += 1;
        self.questions.insert(self.last_question, (chat, request));
        self.app.request(self.last_question, method, params);
    }

    fn withdraw_questions(&mut self, chat: ChatId) {
        self.withdraw_matching(|(asked_in, _)| *asked_in == chat);
    }

    fn withdraw_matching(&mut self, matches: impl Fn(&(ChatId, Mark)) -> bool) {
        for (id, _) in self.questions.extract_if(|_, question| matches(question)) {
            self.app
                .notify("$/cancel_request", json!({ "requestId": id }));
        }
    }

    fn send(&self, command: Command, purpose: Purpose) {
        if let Some(connected) = &self.connected {
            let _ = connected.commands.send((command, purpose));
        }
    }
}

async fn next_news(connected: &mut Option<Connected>) -> News<Purpose> {
    let news = match connected {
        Some(connected) => connected.news.recv().await,
        None => None,
    };
    match news {
        Some(news) => news,
        None => std::future::pending().await,
    }
}

fn session_id(params: &Fields) -> Result<ChatId, Failure> {
    let id: String = read_field(params, "sessionId")
        .ok_or_else(|| Failure::new(INVALID_PARAMS, "`sessionId` is missing."))?;
    id.parse().map_err(|_| Failure {
        data: Some(json!({ "sessionId": id })),
        ..Failure::new(crate::app::SESSION_NOT_FOUND, "This chat does not exist.")
    })
}

fn idempotency_key(params: &Fields) -> Result<Option<String>, Failure> {
    let Some(key) = params.get("idempotencyKey") else {
        return Ok(None);
    };
    match key.read::<Option<String>>() {
        Ok(None) => Ok(None),
        Ok(Some(key)) if (1..=255).contains(&key.chars().count()) => Ok(Some(key)),
        Ok(Some(_)) | Err(_) => {
            let message = "`idempotencyKey` must be a string of 1 to 255 characters.";
            Err(Failure::new(INVALID_PARAMS, message))
        }
    }
}

/// The same key in the same chat always gives the same prompt, so that the
/// server recognises it when the app sends it again. A prompt that was taken
/// back needs a new attempt.
fn prompt_for_key(chat: ChatId, key: &str, attempt: usize) -> PromptId {
    let name = format!("{chat}/{attempt}/{key}");
    let id = Uuid::new_v5(&Uuid::NAMESPACE_OID, name.as_bytes());
    id.to_string().parse().expect("a UUID is a prompt ID")
}

/// A chat for the app's list. ACP has no way to list one without a folder.
fn listed(chat: &ChatSummary, folder: Option<&str>) -> Option<Value> {
    let ChatFolder::Chosen(chosen) = &chat.folder else {
        return None;
    };
    if folder.is_some_and(|folder| folder != chosen) {
        return None;
    }

    Some(json!({
        "sessionId": chat.chat,
        "cwd": chosen,
        "title": chat.title,
        "updatedAt": date(chat.last_active),
    }))
}

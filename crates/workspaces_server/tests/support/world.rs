use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use runtime_client::app::{
    Caller, Runtime, ToolError, ToolOutput,
    testing::{PretendRuntime, group, pretend},
};
use runtime_protocol::{
    account::AccountStatus,
    app::{self, ChannelId, Event as AppEvent},
    command::{
        ChatSummary, Command, CommandError, Context, Earlier, ErrorReason, FollowFrom, FromServer,
        Reply as Answer, StartChat,
    },
    id::{
        AccountId, AppId, ChatId, GroupId, HarnessId, MachineId, Mark, Position, PromptId, Tag,
        Term, Timestamp,
    },
    log::{
        AcpMessage, AcpSide, AgentStarting, ChatFolder, Entry, Event, LimitsChanged,
        PromptAccepted, Status, TurnEnded, TurnOutcome,
    },
    raw::RawJson,
    settings::{LimitChoices, PlaceChoice, Role},
    usage::UsageWindow,
};
use serde_json::{Value, json};
use tokio::{
    sync::mpsc,
    time::{Instant, timeout},
};
use workspaces_protocol::{
    APP, TAG,
    message::{Change, FromWindow, Reply, Request, ToWindow, What},
    record::{Item, Key},
};

/// Monday 5 January 2026, 08:00 UTC.
pub const START: u64 = 1_767_600_000_000;
const LONG: Duration = Duration::from_secs(120);
/// Of a part of a chat that Runtime sends, unless it is a single entry.
const LARGEST_PART_BYTES: usize = 512 * 1024;

#[derive(Default)]
struct Chats {
    /// Those that this machine does not list.
    without_copy: BTreeSet<ChatId>,
    summaries: BTreeMap<ChatId, ChatSummary>,
    logs: BTreeMap<ChatId, Vec<Entry>>,
    started: Vec<Command>,
    prompts: Vec<(ChatId, PromptId, String)>,
    deleted: BTreeSet<ChatId>,
    accounts: Vec<AccountStatus>,
    /// The server of Workspaces hears nothing until it starts again.
    is_stopped: bool,
    /// Runtime sends every entry, and never says what came before.
    is_runtime_older: bool,
    /// What replaces the entries after a position once somebody reads back.
    replacing: Option<(Position, Event)>,
}

/// A network with one group, the server on `atlas`, and a window there.
pub struct World {
    pub runtime: PretendRuntime,
    pub group: Option<GroupId>,
    pub atlas: MachineId,
    chats: Arc<Mutex<Chats>>,
    begun: Instant,
}

impl Chats {
    fn delete(&mut self, chat: ChatId) {
        self.summaries.remove(&chat);
        self.deleted.insert(chat);
    }

    fn log(&mut self, chat: ChatId, event: Event, at: Timestamp) -> Entry {
        let log = self.logs.entry(chat).or_default();
        let entry = Entry {
            position: Position(log.len() as u64 + 1),
            term: Term::FIRST,
            at,
            kind: event.kind().to_owned(),
            data: event.data().unwrap(),
        };
        log.push(entry.clone());
        entry
    }

    /// The newest entries before `end`, and what still counts of those before them.
    fn part(&self, chat: ChatId, end: usize, count: u32) -> Earlier {
        let log = self.logs.get(&chat).map_or(&[][..], |log| &log[..end]);
        let mut bytes = 0;
        let fitting = log.iter().rev().take(count as usize).take_while(|entry| {
            bytes += entry.data.as_str().len();
            bytes <= LARGEST_PART_BYTES
        });
        let most = fitting.count().max(1).min(log.len());
        let (before, entries) = log.split_at(log.len() - most);
        let newest = |kind: &str| before.iter().rposition(|entry| entry.kind == kind);
        let ended = newest("turn_ended");
        let counts = |(index, entry): &(usize, &Entry)| match entry.kind.as_str() {
            "limits_changed" | "agent_starting" => newest(&entry.kind) == Some(*index),
            "prompt_accepted" => ended < Some(*index),
            _ => false,
        };
        let context = before.iter().enumerate().filter(counts);
        Earlier {
            entries: entries.to_vec(),
            context: Context {
                entries: context.map(|(_, entry)| entry.clone()).collect(),
                has_earlier: !before.is_empty(),
            },
        }
    }
}

impl World {
    pub fn new() -> Self {
        let runtime = pretend();
        let atlas = runtime.add_machine("atlas", Role::ControlPlane);
        let id = GroupId::generate();
        runtime.set_group(Some(id), group("Work", [&atlas]));
        let world = Self {
            runtime,
            group: Some(id),
            atlas,
            chats: Arc::default(),
            begun: Instant::now(),
        };
        let (chats, runtime) = (world.chats.clone(), world.runtime.clone());
        let begun = world.begun;
        world.runtime.answer_with(move |machine, command| {
            let now = now_since(begun);
            answer(&runtime, &chats, machine, command, now)
        });
        world.start_server(&world.atlas);
        world
    }

    pub fn start_server(&self, machine: &MachineId) {
        let (runtime, messages) = self.runtime.start_server(&AppId::new(APP), machine);
        let begun = self.begun;
        let clock = Arc::new(move || now_since(begun));
        tokio::spawn(workspaces_server::run(runtime, messages, clock));
        self.chats.lock().unwrap().is_stopped = false;
    }

    /// Until `start_server`. Agents go on.
    pub fn stop_server(&self) {
        self.runtime.stop_server(&AppId::new(APP), &self.atlas);
        self.chats.lock().unwrap().is_stopped = true;
    }

    /// From now on Runtime is one that does not know of parts of a chat.
    pub fn use_older_runtime(&self) {
        self.chats.lock().unwrap().is_runtime_older = true;
    }

    /// Once the server reads back in a chat, everything after the message that its agent
    /// took last turns out to be replaced by the end of that turn.
    pub fn replace_when_read(&self, chat: ChatId, tokens: u64) {
        let mut chats = self.chats.lock().unwrap();
        let mut entries = chats.logs[&chat].iter().rev();
        let accepted = entries.find(|entry| entry.kind == "prompt_accepted");
        let to = accepted.unwrap().position;
        let ended = TurnEnded {
            outcome: TurnOutcome::Finished,
            tokens: Some(tokens),
        };
        chats.replacing = Some((to, ended.into()));
    }

    /// A chat of the group, in a folder of `atlas`.
    pub fn add_chat(&self, folder: &Path) -> ChatId {
        let summary = self.unheard_chat(folder);
        let chat = summary.chat;
        self.add(summary);
        chat
    }

    /// As `add_chat`, before the server hears of the chat through `add`.
    pub fn unheard_chat(&self, folder: &Path) -> ChatSummary {
        let chat = ChatId::generate();
        self.runtime.set_folder(chat, &self.atlas, folder);
        let folder = folder.to_string_lossy().into_owned();
        ChatSummary {
            chat,
            title: Some("Retry failed webhooks".to_owned()),
            group: self.group,
            machine: Some(self.atlas.clone()),
            place: PlaceChoice::default(),
            folder: ChatFolder::Chosen(folder.clone()),
            path: Some(folder),
            agent: None,
            tags: BTreeSet::from([Tag::new(TAG)]),
            status: Status::Idle,
            last_active: Timestamp(START),
            archived: false,
            repository: None,
        }
    }

    pub fn add(&self, chat: ChatSummary) {
        let mut chats = self.chats.lock().unwrap();
        chats.summaries.insert(chat.chat, chat.clone());
        drop(chats);
        self.tell(FromServer::ChatChanged(chat));
    }

    /// A chat that runs on another machine, and of which this one has no copy.
    pub fn add_without_copy(&self, chat: ChatSummary) {
        let mut chats = self.chats.lock().unwrap();
        chats.without_copy.insert(chat.chat);
        chats.summaries.insert(chat.chat, chat);
    }

    fn tell(&self, message: FromServer) {
        if !self.chats.lock().unwrap().is_stopped {
            self.runtime.send(&AppId::new(APP), &self.atlas, message);
        }
    }

    /// A person deletes the chat, and the server has not heard of it yet.
    pub fn delete_chat_unheard(&self, chat: ChatId) {
        self.chats.lock().unwrap().delete(chat);
    }

    /// A person deletes the chat in a window.
    pub fn delete_chat(&self, chat: ChatId) {
        self.delete_chat_unheard(chat);
        self.tell(FromServer::ChatGone { chat });
    }

    pub fn set_status(&self, chat: ChatId, status: Status) {
        let summary = self.chats.lock().unwrap().summaries[&chat].clone();
        self.add(ChatSummary { status, ..summary });
    }

    /// The agent of the chat starts with this account.
    pub fn start_agent(&self, chat: ChatId, account: AccountId) {
        let starting = AgentStarting {
            machine: Some(self.atlas.clone()),
            account: Some(account),
            harness: HarnessId::new("claude"),
            model: None,
            folder: "/work".to_owned(),
            moved: None,
            sandboxed: false,
        };
        self.log(chat, starting);
    }

    /// What the account reports of its usage from now on.
    pub fn set_usage(&self, account: AccountId, usage: Vec<UsageWindow>) {
        let status = AccountStatus {
            account,
            logins: Vec::new(),
            key_works: None,
            usage,
            usage_read_at: None,
            spending: None,
            through_runtime: None,
            credits_left: None,
        };
        let mut chats = self.chats.lock().unwrap();
        chats.accounts.retain(|known| known.account != account);
        chats.accounts.push(status);
    }

    /// The agent of the chat works on its message, answers it and stops.
    pub fn finish_turn(&self, chat: ChatId, says: &str, tokens: Option<u64>) {
        self.end_turn(chat, says, tokens, TurnOutcome::Finished);
    }

    pub fn end_turn(&self, chat: ChatId, says: &str, tokens: Option<u64>, outcome: TurnOutcome) {
        self.say(chat, says);
        self.end_silently(chat, tokens, outcome);
    }

    pub fn say(&self, chat: ChatId, says: &str) {
        let update = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "s",
            "update": {
                "sessionUpdate": "agent_message_chunk",
                "messageId": ChatId::generate().to_string(),
                "content": { "type": "text", "text": says },
            },
        } });
        self.log(
            chat,
            AcpMessage {
                from: AcpSide::Agent,
                message: RawJson::of(&update).unwrap(),
            },
        );
    }

    pub fn end_silently(&self, chat: ChatId, tokens: Option<u64>, outcome: TurnOutcome) {
        self.log(chat, TurnEnded { outcome, tokens });
        self.set_status(chat, Status::Idle);
    }

    /// A tool of the agent gives this much text.
    pub fn use_tool(&self, chat: ChatId, output_bytes: usize) {
        let text = "x".repeat(output_bytes);
        let update = json!({ "jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": "s",
            "update": {
                "sessionUpdate": "tool_call_update",
                "toolCallId": "build",
                "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
            },
        } });
        let message = RawJson::of(&update).unwrap();
        self.log(
            chat,
            AcpMessage {
                from: AcpSide::Agent,
                message,
            },
        );
    }

    /// A person changes what the chat may do.
    pub fn change_limits(&self, chat: ChatId) {
        let limits = LimitChoices::default();
        self.log(chat, LimitsChanged { limits });
    }

    fn log(&self, chat: ChatId, event: impl Into<Event>) {
        let at = now_since(self.begun);
        let entry = self.chats.lock().unwrap().log(chat, event.into(), at);
        self.tell(FromServer::Entries {
            chat,
            entries: vec![entry],
        });
    }

    /// The text of each message that chats were sent, without repeats.
    pub fn prompts(&self) -> Vec<(ChatId, String)> {
        let chats = self.chats.lock().unwrap();
        let prompts = chats.prompts.iter();
        prompts
            .map(|(chat, _, text)| (*chat, text.clone()))
            .collect()
    }

    /// Waits until chats were sent this many messages.
    pub async fn prompts_after(&self, count: usize) -> Vec<(ChatId, String)> {
        let waiting = async {
            while self.prompts().len() < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(LONG, waiting).await.expect("another message");
        self.prompts()
    }

    /// The records, as the server on another machine of the group reaches them.
    pub fn store_on(&self, machine: &MachineId) -> Store {
        let (runtime, messages) = self.runtime.start_server(&AppId::new(APP), machine);
        Store {
            runtime,
            group: self.group,
            _messages: messages,
        }
    }

    pub fn has_chat(&self, chat: ChatId) -> bool {
        self.chats.lock().unwrap().summaries.contains_key(&chat)
    }

    pub fn started(&self) -> Vec<StartChat> {
        let chats = self.chats.lock().unwrap();
        let started = chats.started.iter().filter_map(|command| match command {
            Command::StartChat(start) => Some(start.clone()),
            _ => None,
        });
        started.collect()
    }

    pub async fn window(&self) -> Window {
        self.window_on(&self.atlas, &self.atlas).await
    }

    pub async fn window_on(&self, here: &MachineId, server: &MachineId) -> Window {
        self.reach(self.runtime.open_window(here), server).await
    }

    /// Workspaces on a phone that is connected to `atlas`.
    pub async fn phone(&self, phone: &MachineId) -> Window {
        let app = self.runtime.open_phone(phone, &self.atlas);
        self.reach(app, &self.atlas).await
    }

    /// What the server of `here` can ask the one on `atlas`. It replaces the server of `here`.
    pub async fn server_on(&self, here: &MachineId) -> Window {
        let app = self.runtime.start_server(&AppId::new(APP), here);
        self.reach(app, &self.atlas).await
    }

    async fn reach(
        &self,
        (runtime, messages): (Runtime, mpsc::UnboundedReceiver<FromServer>),
        server: &MachineId,
    ) -> Window {
        let open = Command::App(app::Command::OpenChannel {
            app: AppId::new(APP),
            machine: Some(server.clone()),
        });
        let Answer::App(app::Reply::ChannelOpened { channel }) =
            runtime.request(open).await.unwrap()
        else {
            panic!("no channel");
        };
        Window {
            runtime,
            messages,
            channel,
            group: self.group,
            last: 0,
            seen: Vec::new(),
        }
    }

    pub async fn call(&self, chat: ChatId, tool: &str, arguments: Value) -> Result<String, String> {
        let output = self.output(chat, tool, arguments).await?;
        Ok(output.text)
    }

    pub async fn output(
        &self,
        chat: ChatId,
        tool: &str,
        arguments: Value,
    ) -> Result<ToolOutput, String> {
        let caller = Caller {
            chat,
            group: self.group,
            agent: "Release captain".to_owned(),
            approved: false,
        };
        let app = AppId::new(APP);
        let output = self
            .runtime
            .call_tool(&app, &self.atlas, caller, tool, arguments);
        match output.await {
            Ok(output) => Ok(output),
            Err(ToolError::Failed(text)) => Err(text),
            Err(ToolError::AskFirst) => Err("ask first".to_owned()),
        }
    }
}

fn now_since(begun: Instant) -> Timestamp {
    let passed = begun.elapsed().as_millis();
    Timestamp(START + u64::try_from(passed).unwrap())
}

fn answer(
    runtime: &PretendRuntime,
    chats: &Mutex<Chats>,
    machine: &MachineId,
    command: &Command,
    now: Timestamp,
) -> Result<Answer, CommandError> {
    let mut chats = chats.lock().unwrap();
    match command {
        Command::FollowChats { tags } | Command::ListChats { tags } => {
            let all = chats.summaries.values();
            let found = all.filter(|chat| {
                tags.is_subset(&chat.tags) && !chats.without_copy.contains(&chat.chat)
            });
            Ok(Answer::Chats(found.cloned().collect()))
        }
        Command::StartChat(start) => {
            if chats.deleted.contains(&start.chat) {
                return Err(CommandError {
                    reason: ErrorReason::ChatDeleted,
                    message: "A deleted chat had this ID".to_owned(),
                });
            }

            if let Some(known) = chats.summaries.get(&start.chat) {
                if known.machine.as_ref() == Some(machine) {
                    return Ok(Answer::Done);
                }

                return Err(CommandError {
                    reason: ErrorReason::Conflict,
                    message: "Another machine has a chat with this ID".to_owned(),
                });
            }

            chats.started.push(command.clone());
            let path = match &start.folder {
                ChatFolder::Chosen(folder) => Some(folder.clone()),
                ChatFolder::Throwaway => None,
            };
            let summary = ChatSummary {
                chat: start.chat,
                title: None,
                group: start.group,
                machine: Some(machine.clone()),
                place: start.place.clone(),
                folder: start.folder.clone(),
                path,
                agent: start.agent.as_ref().map(|agent| agent.harness.clone()),
                tags: start.tags.clone(),
                status: Status::Idle,
                last_active: now,
                archived: false,
                repository: None,
            };
            chats.summaries.insert(start.chat, summary.clone());
            drop(chats);
            runtime.send(&AppId::new(APP), machine, FromServer::ChatChanged(summary));
            Ok(Answer::Done)
        }
        Command::SendPrompt {
            chat,
            prompt,
            content,
        } => {
            if chats.prompts.iter().any(|(_, sent, _)| sent == prompt) {
                return Ok(Answer::Done);
            }

            if !chats.summaries.contains_key(chat) {
                return Err(CommandError {
                    reason: ErrorReason::ChatNotFound,
                    message: "This chat does not exist, or was deleted".to_owned(),
                });
            }

            let content: Value = content.read().unwrap();
            let text = content[0]["text"].as_str().unwrap().to_owned();
            chats.prompts.push((*chat, *prompt, text));
            let summary = chats.summaries.get_mut(chat).unwrap();
            summary.status = Status::Working;
            let summary = summary.clone();
            let accepted = PromptAccepted {
                prompt: *prompt,
                message_id: prompt.to_string(),
            };
            let entries = vec![chats.log(*chat, accepted.into(), now)];
            drop(chats);
            runtime.send(&AppId::new(APP), machine, FromServer::ChatChanged(summary));
            let entries = FromServer::Entries {
                chat: *chat,
                entries,
            };
            runtime.send(&AppId::new(APP), machine, entries);
            Ok(Answer::Done)
        }
        Command::Follow {
            chat,
            from: FollowFrom::Newest(count),
        } => {
            let end = chats.logs.get(chat).map_or(0, Vec::len);
            let (entries, context) = if chats.is_runtime_older {
                (chats.logs.get(chat).cloned().unwrap_or_default(), None)
            } else {
                let part = chats.part(*chat, end, *count);
                (part.entries, Some(part.context))
            };
            let status = chats.summaries[chat].status;
            drop(chats);
            let newest: Option<Mark> = entries.last().map(Entry::mark);
            let message = FromServer::Entries {
                chat: *chat,
                entries,
            };
            runtime.send(&AppId::new(APP), machine, message);
            Ok(Answer::Following {
                newest,
                status,
                progress: None,
                context,
            })
        }
        Command::ReadEarlier {
            chat,
            before,
            count,
            back_to: None,
        } if !chats.is_runtime_older => {
            if let Some((to, event)) = chats.replacing.take() {
                let log = chats.logs.get_mut(chat).unwrap();
                log.retain(|entry| entry.position <= to);
                let mut entry = chats.log(*chat, event, now);
                entry.term = Term(2);
                *chats.logs.get_mut(chat).unwrap().last_mut().unwrap() = entry.clone();
                drop(chats);
                let (chat, app) = (*chat, AppId::new(APP));
                let to = Some(to);
                runtime.send(&app, machine, FromServer::Rewound { chat, to });
                let entries = vec![entry];
                runtime.send(&app, machine, FromServer::Entries { chat, entries });
                return Err(CommandError {
                    reason: ErrorReason::Changed,
                    message: "This part of the chat was replaced".to_owned(),
                });
            }

            let mut log = chats.logs[chat].iter();
            let end = log.position(|entry| entry.mark() == *before);
            Ok(Answer::Earlier(chats.part(*chat, end.unwrap(), *count)))
        }
        Command::DeleteChat { chat } => {
            chats.delete(*chat);
            drop(chats);
            let gone = FromServer::ChatGone { chat: *chat };
            runtime.send(&AppId::new(APP), machine, gone);
            Ok(Answer::Done)
        }
        Command::ListAccounts => Ok(Answer::Accounts(chats.accounts.clone())),
        other => Err(CommandError {
            reason: ErrorReason::Internal,
            message: format!("No test expects {other:?}"),
        }),
    }
}

pub struct Store {
    runtime: Runtime,
    group: Option<GroupId>,
    _messages: mpsc::UnboundedReceiver<FromServer>,
}

impl Store {
    /// The same, for the records that belong to no group.
    pub fn in_no_group(self) -> Self {
        Self {
            group: None,
            ..self
        }
    }

    pub async fn read(&self, key: &Key) -> Value {
        let record = self.runtime.read(key.address(self.group)).await.unwrap();
        record.unwrap().value.read().unwrap()
    }

    pub async fn write(&self, key: &Key, value: &Value) {
        let change = app::Change {
            address: key.address(self.group),
            value: Some(RawJson::of(value).unwrap()),
            expects: app::Expects::Anything,
        };
        self.runtime.write(vec![change]).await.unwrap();
    }
}

pub struct Window {
    runtime: Runtime,
    messages: mpsc::UnboundedReceiver<FromServer>,
    channel: ChannelId,
    group: Option<GroupId>,
    last: u64,
    /// What arrived while something else was waited for.
    seen: Vec<ToWindow>,
}

impl Window {
    pub async fn ask(&mut self, request: Request) -> Result<Reply, String> {
        let id = self.send(request).await;
        self.answer_to(id).await
    }

    /// As a server asks for a phone.
    pub async fn ask_for(&mut self, phone: &MachineId, request: Request) -> Result<Reply, String> {
        let (phone, request) = (phone.clone(), Box::new(request));
        self.ask(Request::ForPhone { phone, request }).await
    }

    /// Returns what `answer_to` needs.
    pub async fn send(&mut self, request: Request) -> u64 {
        self.last += 1;
        let id = self.last;
        let message = RawJson::of(&FromWindow { id, request }).unwrap();
        let channel = self.channel;
        let send = Command::App(app::Command::Send { channel, message });
        self.runtime.request(send).await.unwrap();
        id
    }

    /// As when Runtime ends the channel of a phone that was removed.
    pub async fn close(&self) {
        let channel = self.channel;
        let close = Command::App(app::Command::CloseChannel { channel });
        self.runtime.request(close).await.unwrap();
    }

    /// Sends what a window of another version may send.
    pub async fn say(&mut self, message: &str) {
        let message = RawJson::parse(message.to_owned()).unwrap();
        let channel = self.channel;
        let send = Command::App(app::Command::Send { channel, message });
        self.runtime.request(send).await.unwrap();
    }

    pub async fn answer_to(&mut self, id: u64) -> Result<Reply, String> {
        let mut looked_at = Vec::new();
        loop {
            match self.next().await {
                ToWindow::Answer { id: of, result } if of == id => {
                    looked_at.append(&mut self.seen);
                    self.seen = looked_at;
                    return result;
                }
                other => looked_at.push(other),
            }
        }
    }

    pub async fn change(&mut self, what: What) -> Result<Reply, String> {
        let group = self.group;
        self.ask(Request::Change(Change { group, what })).await
    }

    /// Everything that came and was not looked at, and then what comes.
    pub async fn next(&mut self) -> ToWindow {
        if self.seen.is_empty() {
            return self.receive().await;
        }

        self.seen.remove(0)
    }

    /// Waits for the record to look like this.
    pub async fn item(&mut self, wanted: &Key, is_right: impl Fn(&Item) -> bool) -> Item {
        loop {
            if let ToWindow::Item { key, item, .. } = self.next().await
                && key == *wanted
                && is_right(&item)
            {
                return item;
            }
        }
    }

    /// What arrived up to now.
    pub async fn everything(&mut self) -> Vec<ToWindow> {
        while let Ok(message) = timeout(Duration::from_millis(50), self.receive()).await {
            self.seen.push(message);
        }

        std::mem::take(&mut self.seen)
    }

    async fn receive(&mut self) -> ToWindow {
        loop {
            let message = timeout(LONG, self.messages.recv()).await;
            match message.expect("a message in time").expect("a connection") {
                FromServer::App(AppEvent::Message { message, .. }) => {
                    return message.read().unwrap();
                }
                FromServer::App(AppEvent::ChannelClosed { reason, .. }) => {
                    panic!("the channel closed: {reason:?}");
                }
                _ => {}
            }
        }
    }
}

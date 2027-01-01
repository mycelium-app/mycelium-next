//! Terminals in the folders of chats, under the policy of the chat.

use std::{collections::HashMap, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use pty_process::{OwnedReadPty, OwnedWritePty};
use runtime_protocol::{
    app::{ChannelId, OpenedBy, Terminal},
    command::{Command, Reply},
    id::ChatId,
    settings::{Group, SettingId},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    sync::{Semaphore, mpsc, oneshot, watch},
};
use workspaces_protocol::message::{MOST_OUTPUT_WAITING, Size, TerminalId, ToWindow};

use crate::{answers::Talk, problem::Problem, server::Server};

const READ_AT_ONCE: usize = 32 * 1024;

/// The terminals of one window. They end with it.
#[derive(Default)]
pub struct Terminals {
    last: u64,
    open: HashMap<TerminalId, Open>,
}

struct Open {
    input: mpsc::UnboundedSender<Input>,
    room: Arc<Semaphore>,
    /// The terminal ends at once when this is dropped, with what was typed and not read.
    _until: oneshot::Sender<()>,
}

enum Input {
    Bytes(Vec<u8>),
    Resize(Size),
}

impl Terminals {
    pub async fn open(
        &mut self,
        server: &Server,
        channel: ChannelId,
        by: &OpenedBy,
        chat: ChatId,
        size: Size,
    ) -> Result<TerminalId, Problem> {
        let rules = server.rules_of(chat).await?;
        let prepared = server.prepare(chat, None).await?;
        let (child, output, writer) = start(&prepared, size)?;
        self.last += 1;
        let id = TerminalId(self.last);
        let (input, typed) = mpsc::unbounded_channel();
        let (until, closed) = oneshot::channel::<()>();
        let room = usize::try_from(MOST_OUTPUT_WAITING).unwrap_or(READ_AT_ONCE);
        let room = Arc::new(Semaphore::new(room));
        self.open.insert(
            id,
            Open {
                input,
                room: room.clone(),
                _until: until,
            },
        );

        let shown = Shown {
            server: server.clone(),
            channel,
            terminal: id,
            room,
        };
        let by = by.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = shown.pass_on(output) => {}
                () = type_into(writer, typed) => {}
                () = shown.server.rules_change(chat, rules) => {}
                _ = closed => {}
                () = shown.server.closed_to(&by, chat) => {}
            }

            end(child).await;
            let ended = ToWindow::TerminalEnded { terminal: id };
            shown.server.send(channel, &ended);
        });
        Ok(id)
    }

    pub fn write(&self, terminal: TerminalId, bytes: &str) -> Result<(), Problem> {
        let bytes = STANDARD
            .decode(bytes)
            .map_err(|_| Problem::other("This cannot be typed"))?;
        self.tell(terminal, Input::Bytes(bytes))
    }

    pub fn resize(&self, terminal: TerminalId, size: Size) -> Result<(), Problem> {
        self.tell(terminal, Input::Resize(size))
    }

    /// The window has shown this much, so more can be sent.
    pub fn shown(&self, terminal: TerminalId, bytes: u64) {
        if let Some(open) = self.open.get(&terminal) {
            let most = usize::try_from(MOST_OUTPUT_WAITING).unwrap_or(READ_AT_ONCE);
            let missing = most.saturating_sub(open.room.available_permits());
            let bytes = usize::try_from(bytes).unwrap_or(missing).min(missing);
            open.room.add_permits(bytes);
        }
    }

    pub fn close(&mut self, terminal: TerminalId) {
        self.open.remove(&terminal);
    }

    fn tell(&self, terminal: TerminalId, input: Input) -> Result<(), Problem> {
        let open = self.open.get(&terminal);
        let told = open.and_then(|open| open.input.send(input).ok());
        told.ok_or_else(|| Problem::other("This terminal has ended"))
    }
}

struct Shown {
    server: Server,
    channel: ChannelId,
    terminal: TerminalId,
    room: Arc<Semaphore>,
}

impl Shown {
    /// Until the shell ends.
    async fn pass_on(&self, mut output: OwnedReadPty) {
        let mut buffer = vec![0; READ_AT_ONCE];
        while let Ok(read @ 1..) = output.read(&mut buffer).await {
            let permits = u32::try_from(read).unwrap_or(u32::MAX);
            match self.room.acquire_many(permits).await {
                Ok(permits) => permits.forget(),
                Err(_) => return,
            }

            let message = ToWindow::Output {
                terminal: self.terminal,
                bytes: STANDARD.encode(&buffer[..read]),
            };
            self.server.send(self.channel, &message);
        }
    }
}

fn start(prepared: &Terminal, size: Size) -> Result<(Child, OwnedReadPty, OwnedWritePty), Problem> {
    let failed = |error: pty_process::Error| Problem::Terminal(error.to_string());
    let (terminal, its_side) = pty_process::open().map_err(failed)?;
    terminal.resize(of(size)).map_err(failed)?;
    let child = pty_process::Command::new(&prepared.program)
        .args(&prepared.arguments)
        .env_clear()
        .envs(&prepared.environment)
        .current_dir(&prepared.folder)
        .kill_on_drop(true)
        .spawn(its_side)
        .map_err(failed)?;
    let (output, writer) = terminal.into_split();
    Ok((child, output, writer))
}

fn of(size: Size) -> pty_process::Size {
    pty_process::Size::new(size.rows.max(1), size.columns.max(1))
}

/// Until the window closes the terminal.
async fn type_into(mut writer: OwnedWritePty, mut typed: mpsc::UnboundedReceiver<Input>) {
    while let Some(input) = typed.recv().await {
        match input {
            Input::Bytes(bytes) => {
                if writer.write_all(&bytes).await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
            Input::Resize(size) => drop(writer.resize(of(size))),
        }
    }
}

/// Closing the terminal ends what runs in it. What ignores that is killed.
async fn end(mut child: Child) {
    let killed = child.kill().await;
    if let Err(problem) = killed {
        eprintln!("A terminal could not be ended: {problem}");
    }
}

/// What decides what a chat may do, as it was at one moment.
pub struct Rules {
    then: Vec<String>,
    changes: watch::Receiver<()>,
}

impl Server {
    /// Ends once the chat may do more or less than `rules` say.
    pub async fn rules_change(&self, chat: ChatId, mut rules: Rules) {
        while rules.changes.changed().await.is_ok() {
            match self.rules_now(chat).await {
                Ok(now) if now == rules.then => {}
                _ => return,
            }
        }
    }

    /// Ends once `by` may no longer see the chat.
    async fn closed_to(&self, by: &OpenedBy, chat: ChatId) {
        let mut changes = self.rules.subscribe();
        while let Some(summary) = self.chat(chat) {
            if !self.may_see(by, summary.group).await || changes.changed().await.is_err() {
                return;
            }
        }
    }

    pub async fn rules_of(&self, chat: ChatId) -> Result<Rules, Problem> {
        let changes = self.rules.subscribe();
        let then = self.rules_now(chat).await?;
        Ok(Rules { then, changes })
    }

    /// Compared, and never read.
    async fn rules_now(&self, chat: ChatId) -> Result<Vec<String>, Problem> {
        let limits = self.read_talk(chat, Talk::limits_changed).await?;
        let summary = self.chat(chat).ok_or(Problem::Gone)?;
        let mut rules = vec![format!("{limits:?} {:?}", summary.place)];
        let Ok(Reply::Settings(settings)) = self.command(Command::ReadSettings).await else {
            return Ok(rules);
        };
        for (id, value) in settings {
            match id {
                SettingId::Group(group) if group == summary.group => {
                    let group = value.read::<Group>().ok();
                    let group = group.map(|group| (group.folder_policy, group.throwaway_policy));
                    rules.push(format!("{group:?}"));
                }
                SettingId::Policy(_) | SettingId::CommandSet(_) => {
                    rules.push(value.as_str().to_owned());
                }
                _ => {}
            }
        }

        Ok(rules)
    }
}

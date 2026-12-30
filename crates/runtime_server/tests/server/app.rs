use std::{
    fs,
    path::{Path, PathBuf},
};

use runtime_protocol::{
    app::{self, ChannelId, OpenedBy, Terminal},
    command::{Command, CommandError, ErrorReason, FromClient, FromServer, Reply, VERSION},
    id::{AppId, ChatId, MachineId},
    raw::RawJson,
};

use super::{Client, network::wait_until};

/// Sends each message of a channel to Runtime as a request of its own, and keeps what it gets.
pub fn passes_on() -> String {
    let hello = serde_json::to_string(&FromClient::Hello { version: VERSION }).unwrap();
    format!(
        "#!/bin/sh
trap 'exit 0' TERM
printf '%s\\n' '{hello}'
while IFS= read -r line; do
  printf '%s\\n' \"$line\" >> received
  case \"$line\" in '{{\"app\":{{\"message\":'*)
    rest=${{line#*'\"channel\":'}}
    message=${{rest#*'\"message\":'}}
    printf '%s\\n' \"${{message%???}}\"
  esac
done
"
    )
}

/// An app whose server a test speaks through.
pub struct App {
    folder: PathBuf,
    channel: ChannelId,
    asked: u64,
}

impl App {
    pub fn open(folder: PathBuf, window: &mut Client) -> Self {
        Self::open_on(None, folder, window)
    }

    pub fn open_on(machine: Option<MachineId>, folder: PathBuf, window: &mut Client) -> Self {
        let open = Command::App(app::Command::OpenChannel {
            app: AppId::new("notes"),
            machine,
        });
        let opened = wait_until(|| window.ask(open.clone()), Result::is_ok);
        let Ok(Reply::App(app::Reply::ChannelOpened { channel })) = opened else {
            panic!("{opened:?} is not a channel");
        };
        Self {
            folder,
            channel,
            asked: 0,
        }
    }

    /// The channel as the server knows it, which is not the window's number.
    pub fn channel_of_server(&self) -> ChannelId {
        let opened = |got: &[FromServer]| {
            got.iter().rev().find_map(|message| match message {
                FromServer::App(app::Event::ChannelOpened {
                    channel,
                    by: OpenedBy::Window(_),
                }) => Some(*channel),
                _ => None,
            })
        };
        let got = received(&self.folder, |got| opened(got).is_some());
        opened(&got).unwrap()
    }

    pub fn prepare(
        &mut self,
        window: &mut Client,
        chat: ChatId,
        command: Option<&[&str]>,
    ) -> Result<Terminal, ErrorReason> {
        let command = command.map(|it| it.iter().copied().map(str::to_owned).collect());
        let command = Command::App(app::Command::PrepareTerminal { chat, command });
        match self.ask(window, command) {
            Ok(Reply::App(app::Reply::Terminal(terminal))) => Ok(terminal),
            Ok(other) => panic!("{other:?} is not a program"),
            Err(error) => Err(error.reason),
        }
    }

    pub fn ask(&mut self, window: &mut Client, command: Command) -> Result<Reply, CommandError> {
        self.asked += 1;
        let request = FromClient::Request {
            id: self.asked,
            command,
        };
        let request = serde_json::to_string(&request).unwrap();
        send(window, self.channel, request).unwrap();
        let wanted = self.asked as usize;
        let got = received(&self.folder, |got| answers(got).len() == wanted);
        answers(&got).remove(wanted - 1)
    }
}

/// What the app's server got, once `is_enough`.
pub fn received(folder: &Path, is_enough: impl Fn(&[FromServer]) -> bool) -> Vec<FromServer> {
    let read = || {
        let text = fs::read_to_string(folder.join("received")).unwrap_or_default();
        let whole = text
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'));
        let messages = whole.map(|line| serde_json::from_str(line).unwrap());
        messages.collect::<Vec<_>>()
    };
    wait_until(read, |messages| is_enough(messages))
}

pub fn answers(messages: &[FromServer]) -> Vec<Result<Reply, CommandError>> {
    let mut answers: Vec<_> = messages
        .iter()
        .filter_map(|message| match message {
            FromServer::Answer { id, result } => Some((*id, result.clone())),
            _ => None,
        })
        .collect();
    answers.sort_by_key(|(id, _)| *id);
    answers.into_iter().map(|(_, result)| result).collect()
}

pub fn send(
    client: &mut Client,
    channel: ChannelId,
    message: String,
) -> Result<Reply, CommandError> {
    let message = RawJson::parse(message).unwrap();
    client.ask(Command::App(app::Command::Send { channel, message }))
}

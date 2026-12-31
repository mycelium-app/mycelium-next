#![allow(clippy::unwrap_used, dead_code)]

use std::collections::BTreeSet;

use gpui_kit::{AppContext, Context, Entity, Image, ImageFormat, TestAppContext};
use runtime_client::{Answer, Connection, Request, Update};
use runtime_protocol::{
    account::{AccountModels, OfferedModel},
    client::RequestError,
    command::{ChatSummary, Command, CommandError, ErrorReason, MachineSummary, Reply},
    id::{ChatId, RouteId, Tag, Timestamp},
    log::{ChatFolder, Status},
    notifications::Request as Notification,
    raw::RawJson,
    settings::{PlaceChoice, SettingId},
};
use tempfile::TempDir;
use tokio::sync::{mpsc, oneshot};
use ui_chat::{
    chats::{ChatSetup, Chats, NewPlace},
    outbox::Outbox,
};

/// The other end of the app's connection.
pub struct Runtime {
    pub requests: mpsc::UnboundedReceiver<Request>,
    pub updates: mpsc::UnboundedSender<Update>,
    pub unsent: TempDir,
    /// Empty if this machine is in no network.
    pub machines: Vec<MachineSummary>,
    pub settings: Vec<(SettingId, RawJson)>,
    pub models: Vec<OfferedModel>,
}

impl Runtime {
    pub fn new(cx: &mut TestAppContext) -> (Self, Entity<Chats>) {
        Self::with_unsent(tempfile::tempdir().unwrap(), cx)
    }

    /// The app, opened with the messages an earlier one left behind.
    pub fn with_unsent(unsent: TempDir, cx: &mut TestAppContext) -> (Self, Entity<Chats>) {
        let (runtime, chats, saving) = Self::with_slow_disk(unsent, cx);
        cx.background_executor.spawn(saving).detach();
        (runtime, chats)
    }

    /// The app, with a disk that saves nothing until the future is polled.
    pub fn with_slow_disk(
        unsent: TempDir,
        cx: &mut TestAppContext,
    ) -> (Self, Entity<Chats>, impl Future<Output = ()> + Send + use<>) {
        let (outbox, saving) = Outbox::open(unsent.path().to_owned()).unwrap();
        let (connection, requests) = Connection::new();
        let (updates, received) = mpsc::unbounded_channel();
        let chats = cx.new(|cx| Chats::new(connection, received, outbox, Tag::new("chat"), cx));
        let runtime = Self {
            requests,
            updates,
            unsent,
            machines: Vec::new(),
            settings: Vec::new(),
            models: Vec::new(),
        };
        (runtime, chats, saving)
    }

    /// What the app asks for next, without what it asks about the network,
    /// which is answered.
    pub fn asked(&mut self) -> (Command, oneshot::Sender<Answer>) {
        loop {
            let Request::Command { command, answer } = self.requests.try_recv().unwrap() else {
                panic!("not a command");
            };
            let Some(reply) = self.about_network(&command) else {
                return (command, answer);
            };
            let _ = answer.send(reply);
        }
    }

    /// Answers what the app asks, and says what it was told about what its
    /// window has in front.
    pub fn notifications(&mut self) -> Vec<Notification> {
        let mut told = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            let Request::Command { command, answer } = request else {
                panic!("not a command");
            };
            match command {
                Command::Notifications(request) => {
                    told.push(request);
                    let _ = answer.send(Ok(Reply::Done));
                }
                command => {
                    if let Some(reply) = self.about_network(&command) {
                        let _ = answer.send(reply);
                    }
                }
            }
        }

        told
    }

    /// Answers what the app asks about the network when it connects.
    pub fn show_network(&mut self, cx: &mut TestAppContext) {
        cx.run_until_parked();
        for _ in 0..3 {
            let Request::Command { command, answer } = self.requests.try_recv().unwrap() else {
                panic!("not a command");
            };
            let reply = self.about_network(&command);
            let _ = answer.send(reply.unwrap());
        }

        cx.run_until_parked();
    }

    /// Answers what the app asks about the network now. Nothing else may be asked.
    pub fn answer_all_about_network(&mut self) {
        while let Ok(request) = self.requests.try_recv() {
            let Request::Command { command, answer } = request else {
                panic!("not a command");
            };
            let reply = self.about_network(&command);
            let _ = answer.send(reply.unwrap());
        }
    }

    fn about_network(&self, command: &Command) -> Option<Answer> {
        Some(match command {
            Command::FollowNetwork => Ok(Reply::Done),
            Command::ListMachines => Ok(Reply::Machines(self.machines.clone())),
            Command::ReadSettings => Ok(Reply::Settings(self.settings.clone())),
            Command::ListModels { account, .. } => Ok(Reply::Models(AccountModels {
                account: *account,
                harnesses: Vec::new(),
                models: Some(self.models.clone()),
                may_have_more: false,
                read_at: None,
            })),
            _ => return None,
        })
    }

    pub fn connect(&mut self, list: Vec<ChatSummary>, cx: &mut TestAppContext) {
        self.updates.send(Update::Connected).unwrap();
        cx.run_until_parked();
        let (command, answer) = self.asked();
        assert!(matches!(command, Command::FollowChats { .. }));
        answer.send(Ok(Reply::Chats(list))).unwrap();
        let (command, _) = self.asked();
        assert!(matches!(command, Command::ListHarnesses));
        self.show_network(cx);
    }
}

/// Sends a message in the open chat, or in a new one.
pub fn write(chats: &mut Chats, text: &str, cx: &mut Context<Chats>) {
    match chats.current() {
        Some(chat) => chats.send(chat, text.into(), cx),
        None => {
            let new = ChatSetup {
                group: None,
                route: RouteId::generate(),
                agent: None,
                place: NewPlace {
                    folder: ChatFolder::Throwaway,
                    machine: None,
                    tags: BTreeSet::new(),
                    repository: None,
                },
                policy: None,
                limits: Default::default(),
            };
            chats.send_first(text.into(), new, cx);
        }
    }
}

pub fn refused(message: &str) -> Answer {
    Err(RequestError::Refused(CommandError {
        reason: ErrorReason::Unavailable,
        message: message.to_owned(),
    }))
}

pub fn summary(title: &str) -> ChatSummary {
    ChatSummary {
        chat: ChatId::generate(),
        title: Some(title.to_owned()),
        group: None,
        machine: None,
        place: PlaceChoice::default(),
        folder: ChatFolder::Throwaway,
        path: None,
        agent: None,
        tags: BTreeSet::new(),
        status: Status::Idle,
        last_active: Timestamp(1),
        archived: false,
        repository: None,
    }
}

/// A red pixel, as a file of this format.
pub fn red_image(format: ImageFormat) -> Image {
    let written = match format {
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        _ => image::ImageFormat::Png,
    };
    let mut file = std::io::Cursor::new(Vec::new());
    let pixel = image::RgbImage::from_raw(1, 1, vec![255, 0, 0]).unwrap();
    pixel.write_to(&mut file, written).unwrap();
    Image::from_bytes(format, file.into_inner())
}

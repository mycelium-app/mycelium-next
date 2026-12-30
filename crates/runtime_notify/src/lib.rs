//! Notifications on the desktop of the person who runs the program.

mod desktop;
mod proxies;
mod text;

use std::collections::BTreeMap;

use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

use crate::desktop::{Command, LIMIT};

/// Where the session bus is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bus {
    Session,
    /// A D-Bus address.
    At(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub key: String,
    /// Shown as the sender.
    pub app: String,
    /// The name of the app's desktop file, without its ending.
    pub desktop_entry: String,
    pub title: String,
    pub text: String,
    /// Shown only if `title` and `text` reach the person exactly as given here:
    /// none are offered on a notification that cannot be read whole.
    pub buttons: Vec<Button>,
    pub has_sound: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    pub id: String,
    pub label: String,
}

/// A person clicked a notification, which is gone now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub key: String,
    /// The `id` of a button. `None` is the notification itself.
    pub button: Option<String>,
    /// Lets the window that opens come to the front. For `XDG_ACTIVATION_TOKEN`.
    pub activation_token: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NotShown {
    #[error("there is no desktop session to connect to")]
    NoSession,
    #[error("there is no notification server, or it refused")]
    NoServer,
    /// It may still appear, and then it can be clicked and withdrawn.
    #[error("showing the notification took too long")]
    TooSlow,
}

/// Dropping the last clone ends the connection.
#[derive(Clone, Debug)]
pub struct Notifier {
    commands: mpsc::UnboundedSender<Command>,
}

impl Notifier {
    /// Connects to nothing yet. The receiver gets each choice a person makes.
    ///
    /// Has to be called inside a Tokio runtime.
    pub fn new(bus: Bus) -> (Self, mpsc::UnboundedReceiver<Chosen>) {
        let (commands, received) = mpsc::unbounded_channel();
        let (chosen, choices) = mpsc::unbounded_channel();
        tokio::spawn(desktop::run(bus, received, chosen));

        (Self { commands }, choices)
    }

    /// Closes the notification that has the same key and is still there, and
    /// shows a new one.
    pub async fn show(&self, notice: Notice) -> Result<(), NotShown> {
        let (answer, answered) = oneshot::channel();
        let deadline = Instant::now() + LIMIT;
        let command = Command::Show {
            notice,
            deadline,
            answer,
        };
        let _ = self.commands.send(command);
        let shown = answered.await;

        shown.unwrap_or(Err(NotShown::NoSession))
    }

    /// Does nothing if there is none with this key.
    pub async fn withdraw(&self, key: &str) {
        let (answer, answered) = oneshot::channel();
        let key = key.to_owned();
        let _ = self.commands.send(Command::Withdraw { key, answer });
        let _ = answered.await;
    }

    /// What a program needs to open a window on the desktop.
    pub async fn desktop_variables(&self) -> BTreeMap<String, String> {
        let (answer, answered) = oneshot::channel();
        let deadline = Instant::now() + LIMIT;
        let command = Command::DesktopVariables { deadline, answer };
        let _ = self.commands.send(command);
        let variables = answered.await;

        variables.unwrap_or_default()
    }
}

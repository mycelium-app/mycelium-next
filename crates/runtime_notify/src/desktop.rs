use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    env,
    future::{Future, pending},
    pin::pin,
    time::Duration,
};

use futures_util::StreamExt;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, timeout, timeout_at},
};
use zbus::{
    Connection, MatchRule, Message, MessageStream, Variant,
    connection::Builder,
    fdo::{DBusProxy, NameOwnerChanged},
    message::Type,
    names::BusName,
    proxy::CacheProperties,
};

use crate::{
    Bus, Chosen, NotShown, Notice,
    proxies::{
        ActionInvoked, ActivationToken, ManagerProxy, NotificationClosed, NotificationsProxy,
    },
    text::{escape_markup, has_joiner, one_line},
};

pub(crate) const LIMIT: Duration = Duration::from_secs(5);
/// How long a slow server still has to say which notification it shows.
const ANSWERS_LATE_WITHIN: Duration = Duration::from_secs(30);

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";
const BUS_DAEMON: &str = "org.freedesktop.DBus";
const DEFAULT_ACTION: &str = "default";
const DESKTOP_VARIABLES: [&str; 6] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "DBUS_SESSION_BUS_ADDRESS",
];

pub(crate) enum Command {
    Show {
        notice: Notice,
        deadline: Instant,
        answer: oneshot::Sender<Result<(), NotShown>>,
    },
    Withdraw {
        key: String,
        answer: oneshot::Sender<()>,
    },
    DesktopVariables {
        deadline: Instant,
        answer: oneshot::Sender<BTreeMap<String, String>>,
    },
}

#[derive(Clone)]
struct Handles {
    connection: Connection,
    daemon: DBusProxy<'static>,
    server: NotificationsProxy<'static>,
}

struct Link {
    messages: MessageStream,
    handles: Handles,
}

enum Event {
    Token {
        id: u32,
        sender: String,
        token: String,
    },
    Invoked {
        id: u32,
        sender: String,
        action: String,
    },
    Closed {
        id: u32,
        sender: String,
    },
    ServerGone,
}

struct Shown {
    id: u32,
    server: NotificationsProxy<'static>,
    buttons: Vec<String>,
}

struct Desktop {
    bus: Bus,
    link: Option<Link>,
    events: VecDeque<Event>,
    shown: HashMap<String, Shown>,
    tokens: HashMap<u32, String>,
    chosen: mpsc::UnboundedSender<Chosen>,
}

pub(crate) async fn run(
    bus: Bus,
    mut commands: mpsc::UnboundedReceiver<Command>,
    chosen: mpsc::UnboundedSender<Chosen>,
) {
    let mut desktop = Desktop {
        bus,
        link: None,
        events: VecDeque::new(),
        shown: HashMap::new(),
        tokens: HashMap::new(),
        chosen,
    };

    loop {
        desktop.apply_events().await;

        tokio::select! {
            biased;
            message = next_message(&mut desktop.link) => desktop.receive(message),
            command = commands.recv() => {
                let Some(command) = command else {
                    return;
                };

                desktop.obey(command).await;
            }
        }
    }
}

async fn next_message(link: &mut Option<Link>) -> Option<zbus::Result<Message>> {
    match link {
        Some(link) => link.messages.next().await,
        None => pending().await,
    }
}

fn address_of(bus: &Bus) -> Option<String> {
    match bus {
        Bus::Session => {
            let bus_address = env::var("DBUS_SESSION_BUS_ADDRESS").ok();
            let runtime_folder = env::var("XDG_RUNTIME_DIR").ok();
            session_address(bus_address, runtime_folder)
        }
        Bus::At(address) => Some(address.clone()),
    }
}

fn session_address(bus_address: Option<String>, runtime_folder: Option<String>) -> Option<String> {
    let is_set = |value: &String| !value.is_empty();
    let bus_address = bus_address.filter(is_set);

    bus_address.or_else(|| {
        let folder = runtime_folder.filter(is_set)?;
        let path = escape_address_value(&format!("{folder}/bus"));
        Some(format!("unix:path={path}"))
    })
}

fn escape_address_value(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'-' | b'_' | b'/' | b'.' | b'*' => char::from(byte).to_string(),
            _ if byte.is_ascii_alphanumeric() => char::from(byte).to_string(),
            _ => format!("%{byte:02x}"),
        })
        .collect()
}

async fn connect(address: &str) -> zbus::Result<Link> {
    let connection = Builder::address(address).build().await?;
    let messages = MessageStream::from(&connection);

    let server_signals = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(SERVER)
        .interface(SERVER)
        .path(SERVER_PATH)
        .build()?;
    let server_changes = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(BUS_DAEMON)
        .interface(BUS_DAEMON)
        .member("NameOwnerChanged")
        .add_arg(SERVER)
        .build()?;
    let daemon = DBusProxy::new(&connection).await?;
    daemon.add_match_rule(server_signals).await?;
    daemon.add_match_rule(server_changes).await?;

    let server = NotificationsProxy::new(&connection).await?;
    let handles = Handles {
        connection,
        daemon,
        server,
    };

    Ok(Link { messages, handles })
}

fn owned_by(server: &NotificationsProxy<'_>, sender: &str) -> bool {
    server.inner().destination().as_str() == sender
}

impl Event {
    fn read(message: Message) -> Option<Self> {
        if message.message_type() != Type::Signal {
            return None;
        }

        let header = message.header();
        let sender = header.sender()?.to_string();

        if let Some(signal) = ActivationToken::from_message(message.clone()) {
            let args = signal.args().ok()?;
            return Some(Self::Token {
                id: args.id,
                sender,
                token: args.token.to_owned(),
            });
        }

        if let Some(signal) = ActionInvoked::from_message(message.clone()) {
            let args = signal.args().ok()?;
            return Some(Self::Invoked {
                id: args.id,
                sender,
                action: args.action.to_owned(),
            });
        }

        if let Some(signal) = NotificationClosed::from_message(message.clone()) {
            let args = signal.args().ok()?;
            return Some(Self::Closed {
                id: args.id,
                sender,
            });
        }

        if sender != BUS_DAEMON {
            return None;
        }

        let signal = NameOwnerChanged::from_message(message.clone())?;
        let args = signal.args().ok()?;
        let had_owner = args.old_owner.is_some();

        (args.name.as_str() == SERVER && had_owner).then_some(Self::ServerGone)
    }
}

impl Desktop {
    async fn obey(&mut self, command: Command) {
        match command {
            Command::Show {
                notice,
                deadline,
                answer,
            } => {
                let mut show = pin!(self.show(&notice));
                let shown = timeout_at(deadline, show.as_mut()).await;
                let is_late = shown.is_err();
                let _ = answer.send(shown.unwrap_or(Err(NotShown::TooSlow)));
                if is_late {
                    let _ = timeout(ANSWERS_LATE_WITHIN, show).await;
                }
            }
            Command::Withdraw { key, answer } => {
                self.withdraw(&key).await;
                let _ = answer.send(());
            }
            Command::DesktopVariables { deadline, answer } => {
                let variables = timeout_at(deadline, self.desktop_variables()).await;
                let _ = answer.send(variables.unwrap_or_default());
            }
        }
    }

    async fn show(&mut self, notice: &Notice) -> Result<(), NotShown> {
        let was_connected = self.link.is_some();
        let shown = self.notify(notice).await;
        if was_connected && shown == Err(NotShown::NoSession) {
            return self.notify(notice).await;
        }

        shown
    }

    async fn notify(&mut self, notice: &Notice) -> Result<(), NotShown> {
        let handles = self.handles().await?;
        let capabilities = self.listen_during(handles.server.get_capabilities()).await;
        let capabilities = capabilities.map_err(|error| self.failure(&error))?;
        let server = self.owning_server(&handles).await?;
        self.apply_events().await;
        self.withdraw(&notice.key).await;

        let can = |name: &str| capabilities.iter().any(|capability| capability == name);
        let title = one_line(&notice.title, 80);
        let mut text = one_line(&notice.text, 240);
        let is_unchanged = title == notice.title && text == notice.text;
        let is_whole = is_unchanged && !has_joiner(&title) && !has_joiner(&text);
        if can("body-markup") {
            text = escape_markup(&text);
        }

        let buttons = if is_whole && can("body") && can("actions") {
            notice.buttons.as_slice()
        } else {
            &[]
        };
        let labels: Vec<String> = buttons
            .iter()
            .map(|button| one_line(&button.label, 40))
            .collect();
        let mut actions = Vec::new();
        if can("actions") {
            actions.extend([DEFAULT_ACTION, "Open"]);

            for (button, label) in buttons.iter().zip(&labels) {
                actions.extend([button.id.as_str(), label.as_str()]);
            }
        }

        let mut hints = HashMap::from([
            (
                "desktop-entry",
                Variant::from(notice.desktop_entry.as_str()),
            ),
            ("urgency", Variant::U8(1)),
        ]);
        if notice.has_sound {
            hints.insert("sound-name", Variant::from("message-new-instant"));
        } else {
            hints.insert("suppress-sound", Variant::Bool(true));
        }

        let notified = server.notify(&notice.app, 0, "", &title, &text, &actions, hints, -1);
        let notified = self.listen_during(notified).await;
        let id = notified.map_err(|error| self.failure(&error))?;

        let buttons = buttons.iter().map(|button| button.id.clone());
        let shown = Shown {
            id,
            server,
            buttons: buttons.collect(),
        };
        self.shown.insert(notice.key.clone(), shown);

        Ok(())
    }

    async fn owning_server(
        &mut self,
        handles: &Handles,
    ) -> Result<NotificationsProxy<'static>, NotShown> {
        let name = BusName::from_static_str(SERVER).map_err(|_| NotShown::NoServer)?;
        let owner = self
            .listen_during(handles.daemon.get_name_owner(name))
            .await;
        let owner = owner.map_err(|error| self.failure(&error.into()))?;
        let builder =
            NotificationsProxy::builder(&handles.connection).cache_properties(CacheProperties::No);
        let server = builder.destination(owner).build().await;

        server.map_err(|error| self.failure(&error))
    }

    async fn withdraw(&mut self, key: &str) {
        let Some(shown) = self.shown.remove(key) else {
            return;
        };
        self.tokens.remove(&shown.id);

        let closed = self.listen_during(shown.server.close_notification(shown.id));
        let _ = timeout(LIMIT, closed).await;
    }

    async fn desktop_variables(&mut self) -> BTreeMap<String, String> {
        let Ok(environment) = self.environment().await else {
            return BTreeMap::new();
        };

        environment
            .iter()
            .filter_map(|variable| variable.split_once('='))
            .filter(|(name, _)| DESKTOP_VARIABLES.contains(name))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    async fn environment(&mut self) -> Result<Vec<String>, NotShown> {
        let handles = self.handles().await?;
        let builder =
            ManagerProxy::builder(&handles.connection).cache_properties(CacheProperties::No);
        let manager = builder.build().await;
        let manager = manager.map_err(|error| self.failure(&error))?;
        let environment = self.listen_during(manager.environment()).await;

        environment.map_err(|error| self.failure(&error))
    }

    async fn handles(&mut self) -> Result<Handles, NotShown> {
        if let Some(link) = &self.link {
            return Ok(link.handles.clone());
        }

        let address = address_of(&self.bus).ok_or(NotShown::NoSession)?;
        let link = connect(&address).await;
        let link = link.map_err(|_| NotShown::NoSession)?;
        let handles = link.handles.clone();
        self.link = Some(link);

        Ok(handles)
    }

    async fn listen_during<T>(&mut self, call: impl Future<Output = T>) -> T {
        let mut call = pin!(call);

        loop {
            tokio::select! {
                biased;
                message = next_message(&mut self.link) => self.receive(message),
                answer = &mut call => return answer,
            }
        }
    }

    fn receive(&mut self, message: Option<zbus::Result<Message>>) {
        let Some(Ok(message)) = message else {
            self.disconnect();
            return;
        };

        self.events.extend(Event::read(message));
    }

    fn failure(&mut self, error: &zbus::Error) -> NotShown {
        let is_closed = self
            .link
            .as_ref()
            .is_none_or(|link| link.handles.connection.is_closed());
        if is_closed || matches!(error, zbus::Error::InputOutput(_)) {
            self.disconnect();
            return NotShown::NoSession;
        }

        NotShown::NoServer
    }

    fn disconnect(&mut self) {
        self.link = None;
        self.events.clear();
        self.forget_all();
    }

    async fn apply_events(&mut self) {
        while let Some(event) = self.events.pop_front() {
            match event {
                Event::Token { id, sender, token } => {
                    if self.key_of(id, &sender).is_some() {
                        self.tokens.insert(id, token);
                    }
                }
                Event::Invoked { id, sender, action } => self.choose(id, &sender, action).await,
                Event::Closed { id, sender } => {
                    if self.key_of(id, &sender).is_some() {
                        self.forget(id);
                    }
                }
                Event::ServerGone => self.forget_all(),
            }
        }
    }

    async fn choose(&mut self, id: u32, sender: &str, action: String) {
        let Some(key) = self.key_of(id, sender) else {
            return;
        };
        let Some(shown) = self.shown.get(&key) else {
            return;
        };
        let server = shown.server.clone();
        let is_button = shown.buttons.contains(&action);
        let button = match action.as_str() {
            DEFAULT_ACTION => None,
            _ if is_button => Some(action),
            _ => return,
        };

        let activation_token = self.tokens.remove(&id);
        self.forget(id);
        let _ = self.chosen.send(Chosen {
            key,
            button,
            activation_token,
        });
        let _ = timeout(LIMIT, server.dismiss_notification(id)).await;
    }

    fn key_of(&self, id: u32, sender: &str) -> Option<String> {
        let found = self
            .shown
            .iter()
            .find(|(_, shown)| shown.id == id && owned_by(&shown.server, sender));

        found.map(|(key, _)| key.clone())
    }

    fn forget(&mut self, id: u32) {
        self.shown.retain(|_, shown| shown.id != id);
        self.tokens.remove(&id);
    }

    fn forget_all(&mut self) {
        self.shown.clear();
        self.tokens.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::session_address;

    #[test]
    fn the_session_bus_is_taken_only_from_what_the_environment_names() {
        let set = |value: &str| Some(value.to_owned());

        assert_eq!(session_address(None, None), None);
        assert_eq!(session_address(set(""), set("")), None);
        assert_eq!(
            session_address(set("unix:path=/run/example/other"), set("/run/example")),
            set("unix:path=/run/example/other")
        );
        assert_eq!(
            session_address(None, set("/run/example")),
            set("unix:path=/run/example/bus")
        );
        assert_eq!(
            session_address(set(""), set("/run/an example;")),
            set("unix:path=/run/an%20example%3b/bus")
        );
    }
}

use std::{
    collections::HashMap,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use tempfile::TempDir;
use tokio::{
    sync::{Semaphore, mpsc},
    time::timeout,
};
use zbus::{
    Connection, OwnedVariant,
    connection::Builder,
    export::serde::Serialize,
    interface,
    message::Header,
    zvariant::{DynamicType, Type},
};

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";
const GUARD: Duration = Duration::from_secs(20);

pub(crate) struct PrivateBus {
    folder: TempDir,
    daemon: Option<Child>,
}

impl PrivateBus {
    pub(crate) fn stopped() -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            daemon: None,
        }
    }

    pub(crate) fn started() -> Self {
        let mut bus = Self::stopped();
        bus.start();
        bus
    }

    pub(crate) fn address(&self) -> String {
        format!("unix:path={}", self.folder.path().join("bus").display())
    }

    pub(crate) fn start(&mut self) {
        let config = self.folder.path().join("bus.conf");
        let xml = format!(
            r#"<busconfig>
  <type>session</type>
  <listen>{}</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
            self.address()
        );
        std::fs::write(&config, xml).unwrap();

        let mut daemon = Command::new("dbus-daemon")
            .arg("--nofork")
            .arg("--print-address=1")
            .arg(format!("--config-file={}", config.display()))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut address = String::new();
        let mut output = BufReader::new(daemon.stdout.take().unwrap());
        output.read_line(&mut address).unwrap();
        assert!(!address.is_empty(), "dbus-daemon did not start");
        self.daemon = Some(daemon);
    }

    pub(crate) fn stop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            daemon.kill().unwrap();
            daemon.wait().unwrap();
        }

        let _ = std::fs::remove_file(self.folder.path().join("bus"));
    }

    async fn connect(&self) -> Connection {
        let address = self.address();
        let builder = Builder::address(address.as_str());

        builder.build().await.unwrap()
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug)]
pub(crate) struct Notification {
    pub(crate) id: u32,
    pub(crate) client: String,
    pub(crate) app: String,
    pub(crate) replaces: u32,
    pub(crate) icon: String,
    pub(crate) title: String,
    pub(crate) text: String,
    pub(crate) actions: Vec<String>,
    pub(crate) hints: HashMap<String, OwnedVariant>,
    pub(crate) expire_timeout: i32,
}

impl Notification {
    pub(crate) fn hint<T>(&self, name: &str) -> Option<T>
    where
        T: TryFrom<OwnedVariant> + Type,
    {
        let value = self.hints.get(name)?.try_clone().unwrap();

        T::try_from(value).ok()
    }
}

struct Behaviour {
    capabilities: Mutex<Vec<String>>,
    next_id: AtomicU32,
    clicks_before_answering: AtomicBool,
    answers_late: AtomicBool,
    may_answer: Semaphore,
}

struct StandIn {
    behaviour: Arc<Behaviour>,
    notified: mpsc::UnboundedSender<Notification>,
    closed: mpsc::UnboundedSender<u32>,
}

#[interface(name = "org.freedesktop.Notifications")]
impl StandIn {
    fn get_capabilities(&self) -> Vec<String> {
        self.behaviour.capabilities.lock().unwrap().clone()
    }

    #[allow(clippy::too_many_arguments)]
    async fn notify(
        &self,
        #[zbus(connection)] connection: &Connection,
        #[zbus(header)] header: Header<'_>,
        app: String,
        replaces: u32,
        icon: String,
        title: String,
        text: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedVariant>,
        expire_timeout: i32,
    ) -> u32 {
        let id = self.behaviour.next_id.fetch_add(1, Ordering::SeqCst) + 1;

        if self
            .behaviour
            .clicks_before_answering
            .load(Ordering::SeqCst)
        {
            emit(connection, "ActionInvoked", &(id, "default")).await;
        }

        let client = header.sender().unwrap().to_string();
        let notification = Notification {
            id,
            client,
            app,
            replaces,
            icon,
            title,
            text,
            actions,
            hints,
            expire_timeout,
        };
        self.notified.send(notification).unwrap();

        if self.behaviour.answers_late.load(Ordering::SeqCst) {
            let may_answer = self.behaviour.may_answer.acquire().await;
            may_answer.unwrap().forget();
        }

        id
    }

    fn close_notification(&self, id: u32) {
        self.closed.send(id).unwrap();
    }
}

async fn emit<B>(connection: &Connection, signal: &str, body: &B)
where
    B: Serialize + DynamicType,
{
    connection
        .emit_signal(None::<&str>, SERVER_PATH, SERVER, signal, body)
        .await
        .unwrap();
}

pub(crate) struct Server {
    connection: Connection,
    behaviour: Arc<Behaviour>,
    notified: mpsc::UnboundedReceiver<Notification>,
    closed: mpsc::UnboundedReceiver<u32>,
}

impl Server {
    pub(crate) async fn start(bus: &PrivateBus, capabilities: &[&str]) -> Self {
        let capabilities = capabilities.iter().map(|name| (*name).to_owned());
        let behaviour = Arc::new(Behaviour {
            capabilities: Mutex::new(capabilities.collect()),
            next_id: AtomicU32::default(),
            clicks_before_answering: AtomicBool::default(),
            answers_late: AtomicBool::default(),
            may_answer: Semaphore::new(0),
        });

        let (notified, notifications) = mpsc::unbounded_channel();
        let (closed, closings) = mpsc::unbounded_channel();
        let stand_in = StandIn {
            behaviour: behaviour.clone(),
            notified,
            closed,
        };
        let connection = bus.connect().await;
        let objects = connection.object_server();
        objects.at(SERVER_PATH, stand_in).await.unwrap();
        connection.request_name(SERVER).await.unwrap();

        Self {
            connection,
            behaviour,
            notified: notifications,
            closed: closings,
        }
    }

    pub(crate) async fn leave(&self) {
        self.connection.release_name(SERVER).await.unwrap();
    }

    pub(crate) fn click_before_answering(&self) {
        self.behaviour
            .clicks_before_answering
            .store(true, Ordering::SeqCst);
    }

    /// Shows each notification at once, and says so only after
    /// [`Server::answer_now`].
    pub(crate) fn answer_late(&self) {
        self.behaviour.answers_late.store(true, Ordering::SeqCst);
    }

    pub(crate) fn answer_now(&self) {
        self.behaviour.may_answer.add_permits(1);
    }

    pub(crate) async fn notification(&mut self) -> Notification {
        let notification = timeout(GUARD, self.notified.recv()).await;

        notification.unwrap().unwrap()
    }

    pub(crate) async fn closed(&mut self) -> u32 {
        let id = timeout(GUARD, self.closed.recv()).await;

        id.unwrap().unwrap()
    }

    pub(crate) fn nothing_closed(&mut self) -> bool {
        self.closed.try_recv().is_err()
    }

    pub(crate) async fn activation_token(&self, id: u32, token: &str) {
        emit(&self.connection, "ActivationToken", &(id, token)).await;
    }

    pub(crate) async fn action(&self, id: u32, action: &str) {
        emit(&self.connection, "ActionInvoked", &(id, action)).await;
    }

    pub(crate) async fn close_by_person(&self, id: u32) {
        emit(&self.connection, "NotificationClosed", &(id, 2_u32)).await;
    }
}

struct Systemd {
    environment: Vec<String>,
}

#[interface(name = "org.freedesktop.systemd1.Manager")]
impl Systemd {
    #[zbus(property)]
    fn environment(&self) -> Vec<String> {
        self.environment.clone()
    }
}

pub(crate) async fn systemd(bus: &PrivateBus, environment: &[&str]) -> Connection {
    let environment = environment.iter().map(|line| (*line).to_owned());
    let manager = Systemd {
        environment: environment.collect(),
    };
    let connection = bus.connect().await;
    let objects = connection.object_server();
    objects
        .at("/org/freedesktop/systemd1", manager)
        .await
        .unwrap();
    connection
        .request_name("org.freedesktop.systemd1")
        .await
        .unwrap();

    connection
}

pub(crate) async fn forge_signals(bus: &PrivateBus, client: &str, id: u32) {
    let other = bus.connect().await;

    for (signal, body) in [("ActivationToken", "forged"), ("ActionInvoked", "allow")] {
        other
            .emit_signal(Some(client), SERVER_PATH, SERVER, signal, &(id, body))
            .await
            .unwrap();
    }

    other
        .emit_signal(
            Some(client),
            SERVER_PATH,
            SERVER,
            "NotificationClosed",
            &(id, 2_u32),
        )
        .await
        .unwrap();

    let daemon = zbus::fdo::DBusProxy::new(&other).await.unwrap();
    daemon.get_id().await.unwrap();
}

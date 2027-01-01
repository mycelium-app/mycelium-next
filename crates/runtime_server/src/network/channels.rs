//! Channels between the windows and servers of an app, on one machine or between two.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

use runtime_mesh::{RecvStream, SendStream};
use runtime_protocol::app::{ChannelId, OpenedBy};
use tokio::sync::{OwnedSemaphorePermit, mpsc::OwnedPermit};

use super::{stores::lock, *};

pub(super) const CHANNEL: &str = "app_channel";
const LONGEST_MESSAGE: usize = 1024 * 1024;
const MOST_WAITING: usize = 4 * 1024 * 1024;
/// Also the smallest message takes memory of its own.
const LEAST_COUNTED: usize = 1024;
const CHANNELS_ARRIVING: usize = 16;

/// One side of a channel.
pub struct ChannelEnd {
    pub to_other: ToOther,
    pub from_other: FromOther,
}

/// Closes the channel when it is dropped.
pub struct ToOther {
    waiting: mpsc::UnboundedSender<Waiting>,
    room: Arc<Semaphore>,
}

pub enum FromOther {
    Here(mpsc::UnboundedReceiver<Waiting>),
    Elsewhere(RecvStream),
}

/// The room that a message takes up until it is dropped.
pub type Room = Option<OwnedSemaphorePermit>;

pub struct Waiting {
    passed: Passed,
    room: Room,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Passed {
    Message(RawJson),
    Closed(Option<String>),
}

/// A channel that somebody opened to the server of an app.
pub struct ChannelArriving {
    pub by: OpenedBy,
    pub end: ChannelEnd,
}

/// What one machine asks another. Which machine it is, the other one sees itself.
#[derive(Serialize, Deserialize)]
pub(super) struct OpenChannel {
    app: AppId,
    is_server: bool,
    /// The phone that asks through that machine. One that is older takes it for a window
    /// there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    phone: Option<MachineId>,
}

/// The servers of apps that run here and can be reached.
#[derive(Clone, Default)]
pub(super) struct AppServers(Arc<Servers>);

#[derive(Default)]
struct Servers {
    running: StdMutex<BTreeMap<AppId, mpsc::Sender<ChannelArriving>>>,
    /// The names that people see.
    installed: watch::Sender<BTreeMap<AppId, String>>,
    last_channel: AtomicU64,
}

impl ChannelEnd {
    pub(super) fn pair() -> [Self; 2] {
        let (to_one, from_other) = ToOther::new();
        let (to_other, from_one) = ToOther::new();
        [(to_other, from_other), (to_one, from_one)].map(|(to_other, waiting)| Self {
            to_other,
            from_other: FromOther::Here(waiting),
        })
    }

    pub(super) fn over(stream: Stream) -> Self {
        let (to_other, waiting) = ToOther::new();
        tokio::spawn(pass_on(stream.send, waiting));
        Self {
            to_other,
            from_other: FromOther::Elsewhere(stream.recv),
        }
    }
}

impl ToOther {
    fn new() -> (Self, mpsc::UnboundedReceiver<Waiting>) {
        let (sender, waiting) = mpsc::unbounded_channel();
        let room = Arc::new(Semaphore::new(MOST_WAITING));
        let to_other = Self {
            waiting: sender,
            room,
        };
        (to_other, waiting)
    }

    /// Says what is wrong with a message that is too long to be sent.
    pub fn check(message: &RawJson) -> Answer<()> {
        if message.as_str().len() > LONGEST_MESSAGE {
            return Err(refusal(
                ErrorReason::TooLarge,
                "A message can have at most 1 MiB. Send it in parts",
            ));
        }

        Ok(())
    }

    /// Whether there was room for it. If not, the other end is too slow for this channel.
    pub fn send(&self, message: RawJson) -> bool {
        let size = message.as_str().len().max(LEAST_COUNTED);
        let Ok(size) = u32::try_from(size) else {
            return false;
        };
        let Ok(room) = self.room.clone().try_acquire_many_owned(size) else {
            return false;
        };
        let _ = self.waiting.send(Waiting {
            passed: Passed::Message(message),
            room: Some(room),
        });
        true
    }

    /// The other end still gets what was sent before.
    pub fn close(self, reason: Option<String>) {
        let _ = self.waiting.send(Waiting {
            passed: Passed::Closed(reason),
            room: None,
        });
    }
}

impl FromOther {
    /// The next message, or why there are no more. Loses a message if it is dropped before
    /// that.
    pub async fn next(&mut self) -> Result<(RawJson, Room), Option<String>> {
        let next = match self {
            Self::Here(waiting) => waiting.recv().await,
            Self::Elsewhere(stream) => read_message(stream)
                .await
                .and_then(|passed| Ok(serde_json::from_slice(&passed)?))
                .map(|passed| Waiting { passed, room: None })
                .ok(),
        };
        match next {
            Some(Waiting {
                passed: Passed::Message(message),
                room,
            }) => Ok((message, room)),
            Some(Waiting {
                passed: Passed::Closed(reason),
                ..
            }) => Err(reason),
            None => Err(Some("The other end is not there any more".to_owned())),
        }
    }
}

async fn pass_on(
    mut send: SendStream,
    mut waiting: mpsc::UnboundedReceiver<Waiting>,
) -> Result<()> {
    while let Some(Waiting { passed, room }) = waiting.recv().await {
        write_message(&mut send, &serde_json::to_vec(&passed)?).await?;
        drop(room);
    }

    Ok(send.shutdown().await?)
}

impl AppServers {
    pub(super) fn installed(&self) -> watch::Receiver<BTreeMap<AppId, String>> {
        self.0.installed.subscribe()
    }

    /// Never the same twice.
    pub(super) fn next_channel(&self) -> ChannelId {
        let last = self.0.last_channel.fetch_add(1, Ordering::Relaxed);
        ChannelId(last + 1)
    }

    /// Takes the place of the app's earlier server.
    fn register(&self, app: AppId) -> mpsc::Receiver<ChannelArriving> {
        let (arriving, channels) = mpsc::channel(CHANNELS_ARRIVING);
        lock(&self.0.running).insert(app, arriving);
        channels
    }

    pub(super) async fn open(&self, app: &AppId, by: OpenedBy) -> Answer<ChannelEnd> {
        let server = self.server(app).await?;
        let [ours, end] = ChannelEnd::pair();
        server.send(ChannelArriving { by, end });
        Ok(ours)
    }

    async fn server(&self, app: &AppId) -> Answer<OwnedPermit<ChannelArriving>> {
        let server = lock(&self.0.running).get(app).cloned();
        let ready = async { server?.reserve_owned().await.ok() };
        let ready = timeout(TAKE_REQUEST_WITHIN, ready).await.ok().flatten();
        ready.ok_or_else(|| {
            refusal(
                ErrorReason::Unavailable,
                format!("The app {app} does not run on that machine"),
            )
        })
    }
}

impl Network {
    /// Names the apps whose servers give agents their tools.
    pub fn set_installed_apps(&self, apps: BTreeMap<AppId, String>) {
        self.0.servers.0.installed.send_replace(apps);
    }

    /// Brings the channels that are opened to this app's server from now on.
    pub fn register_server(&self, app: AppId) -> mpsc::Receiver<ChannelArriving> {
        self.0.servers.register(app)
    }

    /// Never the same twice.
    pub fn next_channel(&self) -> ChannelId {
        self.0.servers.next_channel()
    }

    /// Opens a channel to the server of `app` on `machine`, or on this one. `server` is set
    /// if the server of that app asks, and `phone` if a window there does. Otherwise it is a
    /// window here.
    pub async fn open_channel(
        &self,
        server: Option<&AppId>,
        phone: Option<&MachineId>,
        app: &AppId,
        machine: Option<MachineId>,
    ) -> Answer<ChannelEnd> {
        if server.is_some_and(|server| server != app) {
            return Err(refusal(
                ErrorReason::NotAllowed,
                "The server of an app reaches only its own app",
            ));
        }

        let here = self.machine();
        if let Some(there) = machine.filter(|machine| Some(machine) != here.as_ref()) {
            let place = self.place()?;
            return place
                .open_channel(app, server.is_some(), phone, &there)
                .await;
        }

        let by = self.asks_here(server.is_some(), phone)?;
        self.0.servers.open(app, by).await
    }

    /// Who asks something of this machine: the server of an app here, `phone` through this
    /// machine, or a window here.
    pub fn asks_here(&self, is_server: bool, phone: Option<&MachineId>) -> Answer<OpenedBy> {
        match self.machine() {
            Some(here) => Ok(asks_from(here, is_server, phone.cloned())),
            None if is_server || phone.is_some() => {
                self.place()?;
                Err(out_of_contact())
            }
            None => Ok(OpenedBy::Window(None)),
        }
    }
}

/// Who asks through the machine `from`.
pub(super) fn asks_from(from: MachineId, is_server: bool, phone: Option<MachineId>) -> OpenedBy {
    match phone {
        Some(phone) => OpenedBy::Phone {
            phone,
            through: from,
        },
        None if is_server => OpenedBy::Server(from),
        None => OpenedBy::Window(Some(from)),
    }
}

impl Place {
    async fn open_channel(
        &self,
        app: &AppId,
        is_server: bool,
        phone: Option<&MachineId>,
        there: &MachineId,
    ) -> Answer<ChannelEnd> {
        let question = OpenChannel {
            app: app.clone(),
            is_server,
            phone: phone.cloned(),
        };
        let opened = async {
            let mut stream = self.mesh.open(there, CHANNEL, Priority::Normal).await?;
            write_message(&mut stream.send, &serde_json::to_vec(&question)?).await?;
            let accepted = read_message(&mut stream.recv).await?;
            let accepted: Answer<()> = serde_json::from_slice(&accepted)?;
            anyhow::Ok(accepted.map(|()| ChannelEnd::over(stream)))
        };
        match timeout(TAKE_REQUEST_WITHIN, opened).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) | Err(_) => Err(no_answer_from(&self.name_of(there))),
        }
    }

    /// Whether a machine in this role can ask so. Only a control plane node speaks for a
    /// phone.
    pub(super) fn check_role(&self, by: &OpenedBy) -> Answer<()> {
        let role_of = |machine| self.settings_of(machine).map(|machine| machine.role);
        let is_known = match by {
            OpenedBy::Window(Some(machine)) => matches!(
                role_of(machine),
                Some(Role::ControlPlane | Role::Worker | Role::Viewer)
            ),
            OpenedBy::Server(machine) => {
                matches!(role_of(machine), Some(Role::ControlPlane | Role::Worker))
            }
            OpenedBy::Phone { phone, through } => {
                role_of(phone) == Some(Role::Viewer) && role_of(through) == Some(Role::ControlPlane)
            }
            OpenedBy::Window(None) | OpenedBy::Mcp => false,
        };
        if is_known {
            return Ok(());
        }

        Err(refusal(
            ErrorReason::NotAllowed,
            "The role of this machine does not let it use apps on another machine",
        ))
    }

    pub(super) async fn accept_channel(
        &self,
        from: MachineId,
        question: OpenChannel,
        mut stream: Stream,
    ) -> Result<()> {
        let OpenChannel {
            app,
            is_server,
            phone,
        } = question;
        let by = asks_from(from, is_server, phone);
        let server = match self.check_role(&by) {
            Ok(()) => self.servers.server(&app).await,
            Err(error) => Err(error),
        };
        let answer = serde_json::to_vec(&server.as_ref().map(drop))?;
        write_message(&mut stream.send, &answer).await?;
        if let Ok(server) = server {
            let end = ChannelEnd::over(stream);
            server.send(ChannelArriving { by, end });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        tools::tests::{LONG_ENOUGH, atlas_and_another, atlas_and_orion, open},
        *,
    };

    fn of_size(size: usize) -> RawJson {
        RawJson::parse(format!("\"{}\"", "m".repeat(size - 2))).unwrap()
    }

    async fn arrived(channels: &mut mpsc::Receiver<ChannelArriving>) -> ChannelArriving {
        let arrived = timeout(LONG_ENOUGH, channels.recv()).await;
        arrived.unwrap().unwrap()
    }

    async fn heard(end: &mut ChannelEnd) -> Result<String, Option<String>> {
        let next = timeout(LONG_ENOUGH, end.from_other.next()).await.unwrap();
        next.map(|(message, _)| message.as_str().to_owned())
    }

    #[tokio::test]
    async fn messages_arrive_in_order_until_the_channel_is_closed() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let app = AppId::new("notes");
        let mut arriving = orion.0.register_server(app.clone());
        let there = orion.0.machine();

        let window = atlas.0.open_channel(None, None, &app, there).await.unwrap();
        let mut server = arrived(&mut arriving).await;
        assert_eq!(server.by, OpenedBy::Window(atlas.0.machine()));
        for number in 0..100 {
            assert!(window.to_other.send(RawJson::of(&number).unwrap()));
        }

        window.to_other.close(None);

        for number in 0..100 {
            assert_eq!(heard(&mut server.end).await, Ok(number.to_string()));
        }

        assert_eq!(heard(&mut server.end).await, Err(None));
    }

    #[tokio::test]
    async fn an_end_that_is_gone_is_told_apart_from_one_that_closed_the_channel() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let app = AppId::new("notes");
        let mut arriving = orion.0.register_server(app.clone());
        for machine in [None, orion.0.machine()] {
            let mut here = atlas.0.register_server(app.clone());
            let window = atlas.0.open_channel(None, None, &app, machine.clone());
            let mut window = window.await.unwrap();
            let channels = if machine.is_some() {
                &mut arriving
            } else {
                &mut here
            };

            drop(arrived(channels).await);

            let reason = heard(&mut window).await.unwrap_err();
            assert!(reason.is_some());
        }
    }

    #[tokio::test]
    async fn a_channel_has_room_for_four_mebibytes_that_were_not_read() {
        let (network, _folder) = open().await;
        let app = AppId::new("notes");
        let mut arriving = network.register_server(app.clone());
        let window = network.open_channel(None, None, &app, None).await.unwrap();
        let mut server = arrived(&mut arriving).await;
        assert_eq!(server.by, OpenedBy::Window(None));

        for _ in 0..4 {
            assert!(window.to_other.send(of_size(LONGEST_MESSAGE)));
        }

        assert!(!window.to_other.send(of_size(2)));
        let small = network.open_channel(None, None, &app, None).await.unwrap();
        let sent = (0..MOST_WAITING).take_while(|_| small.to_other.send(of_size(2)));
        assert_eq!(sent.count(), MOST_WAITING / LEAST_COUNTED);
        heard(&mut server.end).await.unwrap();
        assert!(window.to_other.send(of_size(LONGEST_MESSAGE)));
    }

    #[tokio::test]
    async fn only_a_machine_that_runs_servers_can_speak_as_one() {
        let [atlas, phone] = atlas_and_orion(Role::Viewer).await;
        let app = AppId::new("notes");
        let mut arriving = atlas.0.register_server(app.clone());
        let there = atlas.0.machine();

        let as_server = phone.0.open_channel(Some(&app), None, &app, there.clone());
        let refused = as_server.await.err().unwrap();
        let _window = phone.0.open_channel(None, None, &app, there).await.unwrap();

        assert_eq!(refused.reason, ErrorReason::NotAllowed);
        let by = arrived(&mut arriving).await.by;
        assert_eq!(by, OpenedBy::Window(phone.0.machine()));
    }

    #[tokio::test]
    async fn only_a_control_plane_node_speaks_for_a_phone() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let phone = open().await;
        atlas_and_another(&atlas.0, &phone.0, "willow", Role::Viewer).await;
        let willow = phone.0.machine().unwrap();
        let app = AppId::new("notes");
        let mut at_orion = orion.0.register_server(app.clone());
        let _at_atlas = atlas.0.register_server(app.clone());
        let mut settings = orion.0.follow_settings();
        let knows = settings.wait_for(|()| {
            let place = orion.0.place().unwrap();
            place.settings_of(&willow).is_some()
        });
        timeout(LONG_ENOUGH, knows).await.unwrap().unwrap();

        let there = orion.0.machine();
        let opened = atlas.0.open_channel(None, Some(&willow), &app, there);
        let _window = opened.await.unwrap();
        let there = atlas.0.machine();
        let opened = orion.0.open_channel(None, Some(&willow), &app, there);
        let refused = opened.await.err().unwrap();

        let by = OpenedBy::Phone {
            phone: willow.clone(),
            through: atlas.0.machine().unwrap(),
        };
        assert_eq!(arrived(&mut at_orion).await.by, by);
        assert_eq!(refused.reason, ErrorReason::NotAllowed);
    }

    #[tokio::test]
    async fn a_server_reaches_only_its_own_app_and_only_where_it_runs() {
        let [atlas, orion] = atlas_and_orion(Role::Worker).await;
        let [notes, swarm] = ["notes", "swarm"].map(AppId::new);
        let mut arriving = orion.0.register_server(notes.clone());
        let _swarm = atlas.0.register_server(swarm.clone());
        let there = orion.0.machine();
        let open = async |app: &AppId, machine| {
            let opened = atlas.0.open_channel(Some(&notes), None, app, machine).await;
            opened.map(drop).map_err(|error| error.reason)
        };

        assert_eq!(open(&swarm, None).await, Err(ErrorReason::NotAllowed));
        assert_eq!(open(&notes, None).await, Err(ErrorReason::Unavailable));
        assert_eq!(open(&notes, there).await, Ok(()));

        let by = arrived(&mut arriving).await.by;
        assert_eq!(by, OpenedBy::Server(atlas.0.machine().unwrap()));
    }
}

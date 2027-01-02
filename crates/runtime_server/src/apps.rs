//! The servers of the installed apps. Each talks over its input and output, as a client
//! does over the socket.

use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use runtime_protocol::{app::Manifest, client::RUNTIME_FOLDER_VARIABLE, id::AppId};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};
use tokio::{
    process::Command,
    sync::watch,
    task::JoinSet,
    time::{Instant, sleep, timeout},
};

use crate::{
    blocking::blocking,
    chats::Chats,
    connection::{self, Client},
    folders::{Folders, make_private},
    network::Network,
    own_tools,
};

const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_mins(1);
const STOPS_WITHIN: Duration = Duration::from_secs(10);
const LONGEST_NAME: usize = 32;
const LARGEST_OUTPUT: u64 = 10 * 1024 * 1024;

/// The apps that are installed on this machine, with the full paths of their servers.
#[derive(Clone, Default)]
pub struct Installed(BTreeMap<AppId, Manifest>);

impl Installed {
    /// Reads every `.json` file in `folder`. One that cannot be used is reported and left
    /// out. `programs` is where servers without a full path are.
    pub fn read(folder: &Path, programs: &Path) -> io::Result<Self> {
        let mut found = BTreeMap::new();
        for file in fs::read_dir(folder)? {
            let file = file?.path();
            if file.extension().is_none_or(|ending| ending != "json") {
                continue;
            }

            match read_manifest(&file, programs) {
                Ok(manifest) if found.contains_key(&manifest.app) => {
                    let app = manifest.app;
                    eprintln!("{} is left out: {app} is there twice", file.display());
                }
                Ok(manifest) => drop(found.insert(manifest.app.clone(), manifest)),
                Err(error) => eprintln!("{} is left out: {error:#}", file.display()),
            }
        }

        Ok(Self(found))
    }

    pub fn servers(&self) -> impl Iterator<Item = &Path> {
        self.0.values().map(|manifest| Path::new(&manifest.server))
    }

    /// The ID, name and server program of each app.
    pub fn named_servers(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.0.values().map(|manifest| {
            (
                manifest.app.as_str(),
                manifest.name.as_str(),
                manifest.server.as_str(),
            )
        })
    }
}

/// The rule for the ID of an app. Other machines send IDs too.
pub fn is_usable_id(app: &AppId) -> bool {
    let id = app.as_str();
    id.len() <= LONGEST_NAME
        && id.starts_with(|first: char| first.is_ascii_lowercase())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

fn read_manifest(file: &Path, programs: &Path) -> Result<Manifest> {
    let mut manifest: Manifest = serde_json::from_slice(&fs::read(file)?)?;
    let name = manifest.app.as_str();
    ensure!(
        is_usable_id(&manifest.app),
        "the name {name:?} is not 1 to {LONGEST_NAME} lower-case letters, digits and _, beginning with a letter"
    );
    ensure!(name != own_tools::ID, "the name {name:?} is Runtime's own");
    let server = programs.join(&manifest.server);
    let server = server.into_os_string().into_string();
    manifest.server = server.map_err(|_| anyhow!("the server's path is not UTF-8"))?;
    Ok(manifest)
}

/// Servers that run until they are stopped.
pub struct Running {
    is_stopping: watch::Sender<bool>,
    servers: JoinSet<()>,
}

impl Running {
    /// Each app gets a folder of its own among the data.
    pub fn start(
        installed: Installed,
        folders: &Folders,
        chats: &Chats,
        network: &Network,
    ) -> Self {
        let names = installed.0.iter();
        let names = names.map(|(app, manifest)| (app.clone(), manifest.name.clone()));
        let own = (own_tools::id(), own_tools::NAME.to_owned());
        let own_calls = network.register_server(own_tools::id());
        tokio::spawn(own_tools::serve(chats.clone(), own_calls));
        network.set_installed_apps(names.chain([own]).collect());
        let is_stopping = watch::Sender::new(false);
        let mut servers = JoinSet::new();
        for (app, manifest) in installed.0 {
            let server = AppServer {
                folder: folders.data().join("apps").join(app.as_str()),
                runtime_folder: folders.runtime().to_owned(),
                manifest,
                chats: chats.clone(),
                network: network.clone(),
                is_stopping: is_stopping.subscribe(),
            };
            servers.spawn(server.keep_running());
        }

        Self {
            is_stopping,
            servers,
        }
    }

    /// Returns once every server has ended.
    pub async fn stop(self) {
        self.is_stopping.send_replace(true);
        self.servers.join_all().await;
    }
}

struct AppServer {
    manifest: Manifest,
    folder: PathBuf,
    runtime_folder: PathBuf,
    chats: Chats,
    network: Network,
    is_stopping: watch::Receiver<bool>,
}

impl AppServer {
    async fn keep_running(self) {
        let mut pause = FIRST_PAUSE;
        loop {
            tokio::select! {
                () = self.network.until_apps_run(true) => {}
                () = self.stopped() => return,
            }

            let started = Instant::now();
            let app = &self.manifest.app;
            match self.run().await {
                Ok(None) => {}
                Ok(Some(status)) => eprintln!("The server of the app {app} ended: {status}"),
                Err(error) => eprintln!("The server of the app {app} does not run: {error:#}"),
            }

            if started.elapsed() >= LONGEST_PAUSE {
                pause = FIRST_PAUSE;
            }

            tokio::select! {
                () = sleep(pause) => {}
                () = self.stopped() => return,
            }

            pause = LONGEST_PAUSE.min(pause * 2);
        }
    }

    async fn stopped(&self) {
        let mut is_stopping = self.is_stopping.clone();
        let _ = is_stopping.wait_for(|is_stopping| *is_stopping).await;
    }

    /// Runs the server once. Returns how it ended, or `None` if it had to.
    async fn run(&self) -> Result<Option<ExitStatus>> {
        let folder = self.folder.clone();
        let output = blocking(move || {
            make_private(&folder)?;
            open_output(&folder.join("server.log")).map_err(anyhow::Error::from)
        });
        let mut server = Command::new(&self.manifest.server)
            .current_dir(&self.folder)
            .env("MYCELIUM_APP_DATA_DIR", &self.folder)
            .env(RUNTIME_FOLDER_VARIABLE, &self.runtime_folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(output.await?)
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("{} could not be started", self.manifest.server))?;
        let process = server.id().and_then(|id| Pid::from_raw(id.cast_signed()));
        let process = process.context("it has no process")?;
        let from_server = server.stdout.take().context("it has no output")?;
        let to_server = server.stdin.take().context("it has no input")?;
        let app = Client::App(&self.manifest);
        let (chats, network) = (self.chats.clone(), self.network.clone());
        let had_to_end = tokio::select! {
            () = connection::serve(from_server, to_server, app, chats, network) => false,
            status = server.wait() => {
                end_group(process);
                return Ok(Some(status?));
            }
            () = self.network.until_apps_run(false) => true,
            () = self.stopped() => true,
        };
        let _ = kill_process(process, Signal::TERM);
        let ended = timeout(STOPS_WITHIN, server.wait()).await;
        end_group(process);
        let status = match ended {
            Ok(status) => status?,
            Err(_) => server.wait().await?,
        };
        Ok((!had_to_end).then_some(status))
    }
}

/// Ends what the server started and left running.
fn end_group(server: Pid) {
    let _ = kill_process_group(server, Signal::KILL);
}

fn open_output(file: &Path) -> io::Result<File> {
    let is_too_large = fs::metadata(file).is_ok_and(|output| output.len() > LARGEST_OUTPUT);
    let mut options = OpenOptions::new();
    options.create(true).append(true).mode(0o600);
    let output = options.open(file)?;
    if is_too_large {
        output.set_len(0)?;
    }

    Ok(output)
}

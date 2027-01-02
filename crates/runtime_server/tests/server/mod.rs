#![allow(dead_code, clippy::unwrap_used)]

pub mod agent;
pub mod app;
pub mod artefacts;
pub mod git;
pub mod network;
pub mod phone;
pub mod policy;

use std::{
    collections::{BTreeSet, VecDeque},
    env, fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixStream,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};

use runtime_log::Log;
use runtime_protocol::{
    command::{
        ChatSummary, Command as Request, CommandError, FollowFrom, FromClient, FromServer,
        MachineSummary, Picture, Reply, StartChat, VERSION,
    },
    id::{ChatId, HarnessId, MachineId, Mark, PromptId, Tag},
    log::{AcpSide, AgentChoice, ChatFolder, Entry, Event, Status},
    raw::RawJson,
};
use serde::Serialize;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Where a server of a test would find the desktop of the person at its machine.
pub const DISPLAY_OF_MACHINE: &str = "wayland-of-machine";
const ANSWER_DEADLINE: Duration = Duration::from_secs(20);
pub const DATA_OF_TEST: &str = "DATA_OF_TEST";
/// Runs an agent as `runtime_sandbox` would, and enforces nothing.
pub const OPEN_SANDBOX: &str = "open_sandbox";
/// Passes for the right version of `nono`, and gives the agent an app's variables by their
/// own names, as `runtime_sandbox` does.
pub const ENFORCES_NOTHING: &str = "#!/bin/sh\nif [ \"$1\" = --version ]; then\n  echo nono 0.84.0\n  exit\nfi\nif [ \"$1\" = check-machine ]; then\n  echo '{\"namespaces\":\"Namespaces do not work here.\",\"limits\":\"Limits do not work here.\"}'\n  exit\nfi\nshift 3\ngiven=$(/usr/bin/env | /usr/bin/sed -n 's/^MYCELIUM_RUNTIME_GIVEN_\\([A-Za-z0-9_]*\\)=.*/export \\1=\"$MYCELIUM_RUNTIME_GIVEN_\\1\"/p')\neval \"$given\"\nexec \"$@\"\n";
pub const KEEPER_OF_TEST: &str = "KEEPER_OF_TEST";

pub fn mock_agent() -> AgentChoice {
    AgentChoice {
        harness: HarnessId::new("mock"),
        model: None,
    }
}

/// Folders that outlive any one server.
pub struct Folders {
    root: TempDir,
    data: PathBuf,
    runtime: PathBuf,
    are_agents_real: bool,
    proxy: Option<PathBuf>,
    /// The programs `runtime_sandbox` and `nono`. The server looks for `nono` in
    /// its path if there is none here.
    sandbox: (PathBuf, Option<PathBuf>),
    /// The program `runtime_mcp`.
    mcp: Option<PathBuf>,
    server: PathBuf,
}

impl Folders {
    pub fn new() -> Self {
        Self::with_script(json!({}))
    }

    /// Folders whose agents do what `script` says, see `acp_mock`.
    pub fn with_script(script: Value) -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("script.json"), script.to_string()).unwrap();
        fs::create_dir(root.path().join("sessions")).unwrap();
        fs::create_dir(root.path().join("bin")).unwrap();
        let run_mock = format!(
            "#!/bin/sh\nexec '{}' --script '{root}/script.json' --sessions '{root}/sessions'\n",
            acp_mock::binary().display(),
            root = root.path().display(),
        );
        let open_sandbox = root.path().join("bin").join(OPEN_SANDBOX);
        let folders = Self {
            data: root.path().join("data"),
            runtime: root.path().join("run"),
            root,
            are_agents_real: false,
            proxy: None,
            sandbox: (open_sandbox.clone(), Some(open_sandbox)),
            mcp: None,
            server: env!("CARGO_BIN_EXE_runtime_server").into(),
        };
        folders.link("git");
        folders.install("acp_mock", &run_mock);
        folders.install(OPEN_SANDBOX, ENFORCES_NOTHING);
        folders
    }

    /// Folders whose agents are those installed on this machine, with their logins.
    pub fn with_real_agents() -> Self {
        let mut folders = Self::new();
        folders.are_agents_real = true;
        folders
    }

    pub fn kill_proxies(&self) {
        kill("-KILL", &self.proxies());
        let deadline = Instant::now() + ANSWER_DEADLINE;
        while !self.proxies().is_empty() {
            assert!(Instant::now() < deadline, "a proxy is still running");
            thread::yield_now();
        }
    }

    /// Runs the program's `join` for a running server of these folders, and types
    /// the code.
    pub fn join(&self, code: &str) -> Child {
        let mut command = self.command();
        command.arg("join");
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut joining = command.spawn().unwrap();
        let typed = joining.stdin.as_mut().unwrap();
        writeln!(typed, "{code}").unwrap();
        joining
    }

    /// Folders whose server finds the `runtime_proxy` program.
    pub fn with_proxy() -> Self {
        static PROXY: OnceLock<PathBuf> = OnceLock::new();
        let mut folders = Self::new();
        folders.proxy = Some(PROXY.get_or_init(|| built("runtime_proxy")).clone());
        folders
    }

    /// The `runtime_proxy` program that a server of these folders is given.
    pub fn proxy(&self) -> &Path {
        self.proxy.as_deref().unwrap()
    }

    /// Has a server that starts from now on use this program as `runtime_proxy`.
    pub fn set_proxy(&mut self, program: PathBuf) {
        self.proxy = Some(program);
    }

    /// Has a server that starts from now on inherit that this host is reached without a proxy.
    pub fn go_past_proxies_to(&mut self, host: &str) {
        let server = self.server.display();
        let script =
            format!("#!/bin/sh\nexport no_proxy={host} NO_PROXY={host}\nexec '{server}' \"$@\"\n");
        self.install("runtime_server", &script);
        self.server = self.root.path().join("bin/runtime_server");
    }

    /// Has a server of these folders really enforce policies.
    pub fn with_sandbox(mut self) -> Self {
        let path = env::var_os("PATH").unwrap();
        let mut places = env::split_paths(&path).map(|folder| folder.join("nono"));
        let nono = places.find(|nono| nono.is_file());
        let nono = nono.expect("nono 0.84.0 is on the path");
        self.sandbox = (built_sandbox(), Some(nono));
        self
    }

    /// Puts the server where `install.sh` does. Returns the folder of its version, which
    /// is in the data folder.
    pub fn install_without_nix(&mut self) -> PathBuf {
        let version = self.data.join("versions/1.0.0");
        for folder in ["bin", "share/mycelium-runtime"] {
            fs::create_dir_all(version.join(folder)).unwrap();
        }

        fs::set_permissions(&self.data, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(version.join("share/mycelium-runtime/portable"), "").unwrap();
        let server = version.join("bin/runtime_server");
        let copied = Command::new("cp").arg(&self.server).arg(&server).status();
        assert!(copied.unwrap().success());
        self.server = server;
        version
    }

    /// Has a server of these folders find the `runtime_mcp` program.
    pub fn with_mcp(mut self) -> Self {
        static MCP: OnceLock<PathBuf> = OnceLock::new();
        self.mcp = Some(MCP.get_or_init(|| built("runtime_mcp")).clone());
        self
    }

    /// Has a server of these folders use this program as `runtime_mcp`.
    pub fn with_mcp_at(mut self, program: PathBuf) -> Self {
        self.mcp = Some(program);
        self
    }

    /// Like [`Folders::with_sandbox`], but the server has to find `nono` in its path.
    pub fn with_nono_on_path(self) -> Self {
        let mut folders = self.with_sandbox();
        let nono = folders.sandbox.1.take().unwrap();
        symlink(nono, folders.home().join("bin/nono")).unwrap();
        folders
    }

    /// Makes a program in the first folder of the server's path, where nothing is
    /// before. It writes a line to the file that is returned each time it runs.
    pub fn plant(&self, name: &str, script: &str) -> PathBuf {
        let folder = self.first_on_path();
        fs::create_dir_all(&folder).unwrap();
        let runs = self.home().join(format!("runs_of_{name}"));
        let script = format!("#!/bin/sh\necho run >> '{}'\n{script}", runs.display());
        let program = folder.join(name);
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        runs
    }

    fn first_on_path(&self) -> PathBuf {
        self.home().join("first")
    }

    /// Leaves a server of these folders without the programs that enforce policies.
    pub fn without_sandbox(mut self) -> Self {
        let missing = self.home().join("missing");
        self.sandbox = (missing.clone(), Some(missing));
        self
    }

    /// Gives a server of these folders a version of `nono` that it cannot use.
    pub fn with_other_nono(mut self) -> Self {
        self.install("nono", "#!/bin/sh\necho nono 0.1.0\n");
        self.sandbox = (built_sandbox(), Some(self.home().join("bin/nono")));
        self
    }

    /// Installs an app whose server is this script. Returns the app's own folder.
    pub fn install_app(&self, app: &str, script: &str) -> PathBuf {
        self.install_app_with(app, script, false)
    }

    pub fn install_app_with(&self, app: &str, script: &str, opens_desktops: bool) -> PathBuf {
        let program = format!("{app}_server");
        self.install(&program, script);
        let manifest = json!({
            "app": app, "name": app, "server": self.home().join("bin").join(program),
            "opens_desktops": opens_desktops,
        });
        fs::create_dir_all(self.apps()).unwrap();
        let file = self.apps().join(format!("{app}.json"));
        fs::write(file, manifest.to_string()).unwrap();
        self.data.join("apps").join(app)
    }

    pub fn apps(&self) -> PathBuf {
        self.home().join("installed_apps")
    }

    /// Lets a server of these folders find a program that this machine has.
    pub fn link(&self, name: &str) {
        let path = env::var_os("PATH").unwrap();
        let mut places = env::split_paths(&path).map(|folder| folder.join(name));
        let program = places.find(|program| program.is_file());
        let program = program.unwrap_or_else(|| panic!("{name} is not installed"));
        symlink(program, self.home().join("bin").join(name)).unwrap();
    }

    /// Makes a program that a server of these folders finds.
    pub fn install(&self, name: &str, script: &str) {
        let programs = self.root.path().join("bin");
        let new = programs.join(format!("{name}.new"));
        fs::write(&new, script).unwrap();
        fs::set_permissions(&new, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(new, programs.join(name)).unwrap();
    }

    /// Runs an ignored test of this program where only these agents are found.
    pub fn run_test(&self, name: &str) {
        let status = Command::new(env::current_exe().unwrap())
            .args(["--exact", name, "--ignored", "--nocapture"])
            .env_clear()
            .env("PATH", self.root.path().join("bin"))
            .env(DATA_OF_TEST, &self.data)
            .env(KEEPER_OF_TEST, keeper())
            .status()
            .unwrap();
        assert!(status.success());
    }

    pub fn home(&self) -> &Path {
        self.root.path()
    }

    pub fn data(&self) -> &Path {
        &self.data
    }

    pub fn runtime(&self) -> &Path {
        &self.runtime
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("server.sock")
    }

    /// The keepers and agents that a server of these folders started.
    pub fn agents(&self) -> Vec<u32> {
        self.processes(|command| {
            !command.contains("--runtime-dir") && !command.contains("runtime_proxy")
        })
    }

    /// Like `agents`, without the keepers: one stays for a minute after its
    /// agent has ended, so that a server can still ask how. Without what copies a
    /// folder too, which can take a moment longer than the agent in it.
    pub fn agents_at_work(&self) -> Vec<u32> {
        let others = [
            "--runtime-dir",
            "runtime_proxy",
            "runtime_keeper",
            "take-copy",
            "send-copy",
            "/bin/git\0",
        ];
        self.processes(|command| !others.iter().any(|other| command.contains(other)))
    }

    /// The proxies that a server of these folders started. They outlive it.
    pub fn proxies(&self) -> Vec<u32> {
        self.processes(|command| {
            command.contains("runtime_proxy") && !command.contains("--runtime-dir")
        })
    }

    fn processes(&self, is_wanted: impl Fn(&str) -> bool) -> Vec<u32> {
        let root = self.root.path().to_str().unwrap();
        let processes = fs::read_dir("/proc").unwrap().filter_map(|entry| {
            let entry = entry.ok()?;
            let id: u32 = entry.file_name().to_str()?.parse().ok()?;
            let read = |name| fs::read(entry.path().join(name)).ok();
            let environment = read("environ")?;
            let is_ours = String::from_utf8_lossy(&environment).contains(root);
            let command = read("cmdline")?;
            (is_ours && is_wanted(&String::from_utf8_lossy(&command))).then_some(id)
        });
        processes.collect()
    }

    /// Ends them all at once, as a power cut does: none sees another one end. A server
    /// that still runs may start others right away.
    pub fn kill_agents(&self) {
        kill("-STOP", &self.agents());
        let killed = self.agents();
        kill("-KILL", &killed);
        self.wait_until_gone(|agent| killed.contains(agent));
    }

    /// Waits for what an agent wrote to be in its keeper's journal.
    pub fn wait_until_agent_wrote(&self, chat: ChatId, text: &str) {
        let agent = self.data.join("agents").join(chat.to_string());
        let journal = agent.join("journal");
        let deadline = Instant::now() + ANSWER_DEADLINE;
        let has_text = || {
            let files = fs::read_dir(&journal).into_iter().flatten();
            let mut contents = files.filter_map(|file| fs::read(file.unwrap().path()).ok());
            contents.any(|content| String::from_utf8_lossy(&content).contains(text))
        };
        while !has_text() {
            assert!(Instant::now() < deadline, "the agent never wrote {text}");
            thread::yield_now();
        }
    }

    pub fn wait_until_agents_are_gone(&self) {
        self.wait_until_gone(|_| true);
    }

    fn wait_until_gone(&self, is_one: impl Fn(&u32) -> bool) {
        let deadline = Instant::now() + ANSWER_DEADLINE;
        while self.agents().iter().any(&is_one) {
            assert!(Instant::now() < deadline, "agents are still running");
            thread::yield_now();
        }
    }

    /// Prints each start and exit of an agent, and how the log of each chat ends, to show
    /// what a failed test waited for.
    fn print_chats(&self) {
        let Ok(log) = Log::open(self.data.join("chats.db")) else {
            return;
        };
        for (chat, _) in log.chats(&BTreeSet::new()).unwrap_or_default() {
            eprintln!("Chat {chat} in {}:", self.data.display());
            let mut from = FollowFrom::Start;
            while let Ok(page) = log.read(chat, from, 100)
                && let Some(last) = page.entries.last()
            {
                from = FollowFrom::After(last.mark());
                for entry in &page.entries {
                    let event = entry.read();
                    let is_of_agent = matches!(
                        event,
                        Ok(Some(
                            Event::AgentStarting(_)
                                | Event::AgentExited(_)
                                | Event::SessionReady(_)
                        ))
                    );
                    if is_of_agent || entry.position.0 + 12 > page.newest.position.0 {
                        eprintln!("  {} {event:?}", entry.at.0);
                    }
                }
            }
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.server);
        if !self.are_agents_real {
            let path = [self.first_on_path(), self.home().join("bin")];
            command
                .env_clear()
                .env("HOME", self.root.path())
                .env("WAYLAND_DISPLAY", DISPLAY_OF_MACHINE)
                .env("PATH", env::join_paths(path).unwrap());
        }

        command
            .args(["--default-harness", "mock", "--no-public-relays"])
            .args(["--releases", "http://127.0.0.1:1"])
            .arg("--keeper")
            .arg(keeper())
            .arg("--data-dir")
            .arg(&self.data)
            .arg("--runtime-dir")
            .arg(&self.runtime);
        if let Some(proxy) = &self.proxy {
            command.arg("--proxy").arg(proxy);
        }

        let (sandbox, nono) = &self.sandbox;
        command.arg("--sandbox").arg(sandbox);
        if let Some(nono) = nono {
            command.arg("--nono").arg(nono);
        }

        let mcp = self.mcp.clone();
        let mcp = mcp.unwrap_or_else(|| self.home().join("missing"));
        command.arg("--mcp").arg(mcp);
        if self.apps().is_dir() {
            command.arg("--apps").arg(self.apps());
        }

        command
    }
}

impl Drop for Folders {
    fn drop(&mut self) {
        if thread::panicking() {
            self.print_chats();
        }

        self.kill_agents();
        self.kill_proxies();
    }
}

pub fn kill(signal: &str, processes: &[u32]) {
    let _ = Command::new("kill")
        .arg(signal)
        .args(processes.iter().map(u32::to_string))
        .stderr(Stdio::null())
        .status();
}

fn keeper() -> PathBuf {
    static KEEPER: OnceLock<PathBuf> = OnceLock::new();
    KEEPER.get_or_init(|| built("runtime_keeper")).clone()
}

fn built_sandbox() -> PathBuf {
    static SANDBOX: OnceLock<PathBuf> = OnceLock::new();
    SANDBOX.get_or_init(|| built("runtime_sandbox")).clone()
}

/// The path of another crate's program, built first if needed.
fn built(program: &str) -> PathBuf {
    let output = Command::new("cargo")
        .args(["build", "--quiet", "--offline", "--message-format=json"])
        .args(["--package", program, "--bin", program])
        .output()
        .unwrap();
    assert!(output.status.success());
    let messages = output.stdout.split(|byte| *byte == b'\n');
    messages
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .unwrap()
}

/// A running server. It is killed when dropped.
pub struct Server {
    process: Child,
    socket: PathBuf,
}

impl Server {
    pub fn start(folders: &Folders) -> Self {
        Self::run(folders, folders.command())
    }

    /// Also returns the file with what the server writes to its log.
    pub fn start_with_log(folders: &Folders) -> (Self, PathBuf) {
        let log = folders.home().join("server.log");
        let mut command = folders.command();
        command.stderr(fs::File::create(&log).unwrap());
        (Self::run(folders, command), log)
    }

    pub fn start_with_variable(folders: &Folders, name: &str, value: &str) -> Self {
        Self::start_with_variables(folders, &[(name, value)])
    }

    pub fn start_with_variables(folders: &Folders, variables: &[(&str, &str)]) -> Self {
        let mut command = folders.command();
        command.envs(variables.iter().copied());
        Self::run(folders, command)
    }

    fn run(folders: &Folders, mut command: Command) -> Self {
        let mut process = command.stdout(Stdio::piped()).spawn().unwrap();
        let mut first_line = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut first_line)
            .unwrap();
        assert!(first_line.starts_with("Listening on"), "{first_line}");

        Self {
            process,
            socket: folders.socket(),
        }
    }

    /// What the server prints when it refuses to start.
    pub fn fail_to_start(folders: &Folders) -> String {
        let output = folders.command().output().unwrap();
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    }

    pub fn connect(&self) -> Client {
        let mut client = self.connect_without_hello();
        client.send(&FromClient::Hello { version: VERSION });
        assert_eq!(client.receive(), FromServer::Hello { version: VERSION });
        client
    }

    pub fn connect_without_hello(&self) -> Client {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream.set_read_timeout(Some(ANSWER_DEADLINE)).unwrap();
        Client {
            lines: BufReader::new(stream),
            last_request: 0,
            unread: VecDeque::new(),
        }
    }

    pub fn prompt(chat: ChatId, prompt: PromptId, text: &str) -> Request {
        let content = RawJson::of(&json!([{ "type": "text", "text": text }])).unwrap();
        Request::SendPrompt {
            chat,
            prompt,
            content,
        }
    }

    pub fn kill(mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
    }

    pub fn id(&self) -> u32 {
        self.process.id()
    }

    /// How many sockets it has open, to clients and to other machines.
    pub fn open_sockets(&self) -> usize {
        let files = fs::read_dir(format!("/proc/{}/fd", self.id())).unwrap();
        let targets = files.filter_map(|file| fs::read_link(file.ok()?.path()).ok());
        targets
            .filter(|target| target.to_string_lossy().starts_with("socket:"))
            .count()
    }

    pub fn stop(mut self) -> ExitStatus {
        let terminated = Command::new("kill")
            .arg(self.process.id().to_string())
            .status()
            .unwrap();
        assert!(terminated.success());
        self.process.wait().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

pub struct Client {
    lines: BufReader<UnixStream>,
    last_request: u64,
    /// What arrived before an answer.
    unread: VecDeque<FromServer>,
}

impl Client {
    pub fn wait_at_most(&self, time: Duration) {
        self.lines.get_ref().set_read_timeout(Some(time)).unwrap();
    }

    pub fn send(&mut self, message: &impl Serialize) {
        let mut line = serde_json::to_vec(message).unwrap();
        line.push(b'\n');
        self.lines.get_mut().write_all(&line).unwrap();
    }

    pub fn receive(&mut self) -> FromServer {
        serde_json::from_str(&self.receive_line()).unwrap()
    }

    /// The next line, or nothing if the server closed the connection.
    pub fn receive_line(&mut self) -> String {
        let mut line = String::new();
        self.lines.read_line(&mut line).unwrap();
        line
    }

    pub fn ask(&mut self, command: Request) -> Result<Reply, CommandError> {
        self.last_request += 1;
        let request = self.last_request;
        self.send(&FromClient::Request {
            id: request,
            command,
        });
        loop {
            match self.receive() {
                FromServer::Answer { id, result } => {
                    assert_eq!(id, request);
                    return result;
                }
                message => self.unread.push_back(message),
            }
        }
    }

    /// Starts a chat with `acp_mock`, in a folder of its own.
    /// A chat that names its agent, so that it needs no route.
    pub fn start_chat(&mut self) -> ChatId {
        self.start_chat_with(ChatId::generate(), Some(mock_agent()))
    }

    /// The same for a chat whose ID is already chosen.
    pub fn start_chat_as(&mut self, chat: ChatId) {
        self.start_chat_with(chat, Some(mock_agent()));
    }

    /// A chat that uses the default route of No Group.
    pub fn start_chat_on_route(&mut self) -> ChatId {
        self.start_chat_with(ChatId::generate(), None)
    }

    fn start_chat_with(&mut self, chat: ChatId, agent: Option<AgentChoice>) -> ChatId {
        self.ask(Request::StartChat(StartChat {
            chat,
            group: None,
            folder: ChatFolder::Throwaway,
            tags: BTreeSet::new(),
            route: None,
            limits: Default::default(),
            place: Default::default(),
            inputs: Default::default(),
            agent,
            repository: None,
        }))
        .unwrap();
        chat
    }

    pub fn list(&mut self, tags: BTreeSet<Tag>) -> Vec<ChatId> {
        match self.ask(Request::ListChats { tags }).unwrap() {
            Reply::Chats(chats) => chats.into_iter().map(|chat| chat.chat).collect(),
            reply => panic!("expected chats, got {reply:?}"),
        }
    }

    pub fn follow(&mut self, chat: ChatId, from: FollowFrom) -> Result<Reply, CommandError> {
        let answer = self.ask(Request::Follow { chat, from });
        self.unread.clear();
        answer
    }

    /// Reads the chat from its start until `is_enough`, checking that no
    /// entry is missing or repeated.
    pub fn follow_until(
        &mut self,
        chat: ChatId,
        is_enough: impl Fn(&Transcript) -> bool,
    ) -> Transcript {
        self.follow(chat, FollowFrom::Start).unwrap();
        let mut transcript = Transcript(Vec::new());
        while !is_enough(&transcript) {
            match self.next_message() {
                FromServer::Entries { chat: of, entries } if of == chat => {
                    transcript.0.extend(entries);
                }
                FromServer::Rewound { chat: of, to } if of == chat => {
                    transcript.0.retain(|entry| Some(entry.position) <= to);
                }
                FromServer::ChatGone { .. } => panic!("the chat was deleted"),
                _ => {}
            }
        }

        let positions = transcript.0.iter().map(|entry| entry.position.0);
        assert!(positions.eq(1..=transcript.0.len() as u64));
        transcript
    }

    pub fn next_entries(&mut self, chat: ChatId) -> Vec<Entry> {
        loop {
            match self.next_message() {
                FromServer::Entries { chat: of, entries } if of == chat => return entries,
                FromServer::ChatGone { .. } => panic!("the chat was deleted"),
                _ => {}
            }
        }
    }

    pub fn wait_for_status(&mut self, chat: ChatId, wanted: Status) -> Status {
        let reply = self.follow(chat, FollowFrom::Newest(1)).unwrap();
        if matches!(reply, Reply::Following { status, .. } if status == wanted) {
            return wanted;
        }

        loop {
            if let FromServer::StatusChanged { status, .. } = self.next_message()
                && status == wanted
            {
                return status;
            }
        }
    }

    /// Returns once the server says that the chat's next message waits, with the reason.
    pub fn wait_for_reason(&mut self, chat: ChatId) -> String {
        self.follow(chat, FollowFrom::Newest(1)).unwrap();
        loop {
            if let FromServer::StatusChanged {
                waits_for: Some(reason),
                ..
            } = self.next_message()
            {
                return reason;
            }
        }
    }

    /// What the chats do, in order, until `is_enough`. Each once in a row, whatever its amount.
    pub fn follow_progress(
        &mut self,
        chat: ChatId,
        is_enough: impl Fn(&[Option<String>], &[Event]) -> bool,
    ) -> Vec<Option<String>> {
        let reply = self.follow(chat, FollowFrom::Start).unwrap();
        let Reply::Following { progress, .. } = reply else {
            panic!("expected to follow, got {reply:?}");
        };
        let mut texts = vec![progress.map(|it| it.text)];
        let mut events = Vec::new();
        while !is_enough(&texts, &events) {
            match self.next_message() {
                FromServer::StatusChanged { progress, .. } => {
                    texts.push(progress.map(|it| it.text));
                }
                FromServer::Entries { entries, .. } => {
                    events.extend(entries.iter().filter_map(|entry| entry.read().unwrap()));
                }
                _ => {}
            }
        }

        texts.dedup();
        texts
    }

    /// Returns once the server says that the chat's next message no longer waits.
    pub fn wait_until_nothing_waits(&mut self) {
        loop {
            if let FromServer::StatusChanged {
                waits_for: None, ..
            } = self.next_message()
            {
                return;
            }
        }
    }

    pub fn next_change(&mut self) -> ChatSummary {
        loop {
            if let FromServer::ChatChanged(summary) = self.next_message() {
                return summary;
            }
        }
    }

    pub fn next_machine_joining(&mut self) -> (MachineId, Vec<Picture>) {
        loop {
            if let FromServer::MachineJoining {
                machine, pictures, ..
            } = self.next_message()
            {
                return (machine, pictures);
            }
        }
    }

    pub fn machines(&mut self) -> Vec<MachineSummary> {
        match self.ask(Request::ListMachines).unwrap() {
            Reply::Machines(machines) => machines,
            reply => panic!("expected machines, got {reply:?}"),
        }
    }

    pub fn wait_for_deletion(&mut self, chat: ChatId) {
        while self.next_message() != (FromServer::ChatGone { chat }) {}
    }

    pub fn next_message(&mut self) -> FromServer {
        match self.unread.pop_front() {
            Some(message) => message,
            None => self.receive(),
        }
    }
}

/// What a client has seen of a chat, from its start.
pub struct Transcript(Vec<Entry>);

impl Transcript {
    pub fn mark(&self, position: usize) -> Mark {
        self.0[position - 1].mark()
    }

    pub fn entries(&self) -> &[Entry] {
        &self.0
    }

    pub fn events(&self) -> Vec<Event> {
        let events = self.0.iter().map(|entry| entry.read().unwrap().unwrap());
        events.collect()
    }

    pub fn pick<T>(&self, choose: impl Fn(Event) -> Option<T>) -> Vec<T> {
        self.events().into_iter().filter_map(choose).collect()
    }

    /// Every piece of text the agent streamed, in order.
    pub fn spoken(&self) -> String {
        let pieces = self.pick(|event| match event {
            Event::AcpMessage(message) if message.from == AcpSide::Agent => {
                let message: Value = message.message.read().unwrap();
                let update = &message["params"]["update"];
                let is_piece = update["sessionUpdate"] == "agent_message_chunk";
                is_piece.then(|| update["content"]["text"].as_str().unwrap().to_owned())
            }
            _ => None,
        });
        pieces.concat()
    }
}

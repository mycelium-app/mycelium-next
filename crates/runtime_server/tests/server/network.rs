use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::Command as Program,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use iroh_relay::server::{RelayConfig, Server as Relay, ServerConfig};
use runtime_ledger::{Ledger, LedgerKey};
use runtime_mesh::{JoinCode, Mesh, SecretKey, Settings};
use runtime_protocol::{
    command::{Command, CommandError, ErrorReason, FromServer, MachineSummary, Reply, StartChat},
    id::{AccountId, ChatId, GroupId, HarnessId, MachineId, Mark, ModelId, PromptId, RouteId, Tag},
    log::{AcpSide, ChatFolder, Event, MoveReason},
    mcp::ServerStatus,
    raw::RawJson,
    search::Found,
    settings::{
        Account, AccountKind, Group, Machine, Relays, Role, Route, RouteChoice, RouteStep,
        SettingId,
    },
};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{runtime::Runtime, task, time::timeout};

use crate::server::{Client, Folders, Server, Transcript, mock_agent};

pub const WITHIN: Duration = Duration::from_secs(60);

pub fn create_network(client: &mut Client, name: &str) {
    let name = name.to_owned();
    client.ask(Command::CreateNetwork { name }).unwrap();
}

pub fn invite(client: &mut Client) -> String {
    match client.ask(Command::Invite).unwrap() {
        Reply::Invitation { code, .. } => code,
        reply => panic!("expected an invitation, got {reply:?}"),
    }
}

/// Joins `newcomer` to the network of `inviter`, with a person who compares the
/// pictures and confirms on both.
pub fn join(inviter: &mut Client, newcomer: &mut Client, name: &str, role: Role) -> MachineId {
    inviter.wait_at_most(WITHIN);
    newcomer.wait_at_most(WITHIN);
    let code = invite(inviter);
    let reply = newcomer
        .ask(Command::JoinNetwork { code, name: None })
        .unwrap();
    let Reply::Joining { pictures, .. } = reply else {
        panic!("expected pictures, got {reply:?}");
    };
    let (machine, pictures_there) = inviter.next_machine_joining();
    assert_eq!(pictures, pictures_there);
    assert_eq!(pictures.len(), 7);

    let confirm = Command::ConfirmMachine {
        machine: machine.clone(),
        name: name.to_owned(),
        role,
    };
    let (let_in, joined) = thread::scope(|scope| {
        let let_in = scope.spawn(|| inviter.ask(confirm));
        let joined = newcomer.ask(Command::ConfirmNetwork);
        (let_in.join().unwrap(), joined)
    });
    assert_eq!(let_in, Ok(Reply::Done));
    assert_eq!(joined, Ok(Reply::Done));
    machine
}

/// Joins a machine that is only a mesh to the network of `inviter`. Returns it
/// and the machine that let it in.
pub fn join_as(
    inviter: &mut Client,
    running: &Runtime,
    secret: SecretKey,
    name: &str,
    role: Role,
) -> (Arc<Mesh>, MachineId) {
    inviter.wait_at_most(WITHIN);
    let code: JoinCode = invite(inviter).parse().unwrap();
    let settings = Settings {
        secret,
        local_discovery: true,
    };
    let mesh = Arc::new(running.block_on(Mesh::start(settings)).unwrap());
    let finding = async { timeout(WITHIN, mesh.join(&code, None)).await };
    let joining = running.block_on(finding).unwrap().unwrap();
    let (machine, _) = inviter.next_machine_joining();
    let admission = Command::ConfirmMachine {
        machine,
        name: name.to_owned(),
        role,
    };
    let (let_in, there) = thread::scope(|scope| {
        let let_in = scope.spawn(|| inviter.ask(admission));
        let confirming = async {
            let confirmed = timeout(WITHIN, joining.confirm()).await;
            let there = confirmed.unwrap().unwrap();
            mesh.set_network(runtime_mesh::Network {
                machines: [there.clone()].into(),
                ..runtime_mesh::Network::default()
            });
            let mut links = mesh.links();
            let linked = links.wait_for(|links| links.contains_key(&there));
            timeout(WITHIN, linked).await.unwrap().unwrap();
            there
        };
        let there = running.block_on(confirming);
        (let_in.join().unwrap(), there)
    });
    assert_eq!(let_in, Ok(Reply::Done));

    (mesh, there)
}

/// On port 0 it takes a free one. Also returns its address as the settings name it.
pub async fn start_relay(at: SocketAddr) -> (Relay, String) {
    let listener = TcpListener::bind(at).unwrap();
    let mut config = ServerConfig::default();
    config.relay = Some(RelayConfig::from_http_listener(listener).unwrap());
    let relay = Relay::spawn(config).await.unwrap();
    let address = format!("http://{}", relay.http_addr().unwrap());
    (relay, address)
}

/// Gives a network a relay, where a machine that starts again is found at once. On the local
/// network that can take over a minute while other tests keep starting machines.
pub fn meet_at_a_relay(clients: [&mut Client; 2]) -> (Relay, Runtime) {
    let running = Runtime::new().unwrap();
    let (relay, address) = running.block_on(start_relay((Ipv4Addr::LOCALHOST, 0).into()));
    let own = Relays {
        addresses: vec![address],
        use_public: false,
    };
    let [first, second] = clients;
    change(first, SettingId::Named("relays".to_owned()), &own).unwrap();
    for client in [first, second] {
        wait_until(
            || client.ask(Command::ListRelays),
            |answer| matches!(answer, Ok(Reply::Relays(relays)) if relays.iter().any(|it| it.is_online)),
        )
        .unwrap();
    }

    (relay, running)
}

pub fn wait_until<T>(mut read: impl FnMut() -> T, is_right: impl Fn(&T) -> bool) -> T
where
    T: std::fmt::Debug,
{
    let deadline = Instant::now() + WITHIN;
    loop {
        let now = read();
        if is_right(&now) {
            return now;
        }

        assert!(Instant::now() < deadline, "still {now:?}");
        thread::yield_now();
    }
}

/// Reads again only after the server says that something changed.
pub fn wait_for_news<T: std::fmt::Debug>(
    client: &mut Client,
    read: impl Fn(&mut Client) -> T,
    is_right: impl Fn(&T) -> bool,
) -> T {
    loop {
        while client.next_message() != FromServer::NetworkChanged {}

        let now = read(client);
        if is_right(&now) {
            return now;
        }
    }
}

pub fn are_online(names: &[&str]) -> impl Fn(&Vec<MachineSummary>) -> bool {
    move |machines| {
        let online = machines.iter().filter(|machine| machine.is_online);
        online
            .map(|machine| machine.name.as_str())
            .eq(names.iter().copied())
    }
}

pub fn settings(client: &mut Client) -> Vec<(SettingId, RawJson)> {
    match client.ask(Command::ReadSettings).unwrap() {
        Reply::Settings(settings) => settings,
        reply => panic!("expected settings, got {reply:?}"),
    }
}

pub fn mcp_servers(client: &mut Client) -> Result<Vec<ServerStatus>, CommandError> {
    let reply = client.ask(Command::ListMcpServers)?;
    match reply {
        Reply::McpServers(servers) => Ok(servers),
        reply => panic!("expected MCP servers, got {reply:?}"),
    }
}

pub fn machine_settings(client: &mut Client, machine: &MachineId) -> Machine {
    let wanted = SettingId::Machine(machine.clone());
    let all = settings(client);
    let (_, value) = all.iter().find(|(id, _)| *id == wanted).unwrap();
    value.read().unwrap()
}

pub fn no_group(client: &mut Client) -> Group {
    let all = settings(client);
    let (_, value) = all
        .iter()
        .find(|(id, _)| *id == SettingId::Group(None))
        .unwrap();
    value.read().unwrap()
}

pub fn change(
    client: &mut Client,
    id: SettingId,
    value: &impl Serialize,
) -> Result<Reply, CommandError> {
    let changes = vec![(id, Some(RawJson::of(value).unwrap()))];
    client.ask(Command::ChangeSettings {
        changes,
        based_on: Vec::new(),
    })
}

pub fn reason(answer: Result<Reply, CommandError>) -> ErrorReason {
    answer.unwrap_err().reason
}

/// Sends a prompt as soon as the chat takes one.
pub fn prompt(client: &mut Client, chat: ChatId, text: &str) {
    prompt_is_taken(client, &Server::prompt(chat, PromptId::generate(), text));
}

pub fn prompt_is_taken(client: &mut Client, prompt: &Command) {
    wait_until(
        || client.ask(prompt.clone()),
        |answer| *answer == Ok(Reply::Done),
    )
    .unwrap();
}

/// Gives this answer to a question of Runtime.
pub fn answer(client: &mut Client, chat: ChatId, request: Mark, option: &str) {
    let result = json!({ "outcome": { "outcome": "selected", "optionId": option } });
    let answer = Command::AnswerAgent {
        chat,
        request,
        result: RawJson::of(&result).unwrap(),
    };
    client.ask(answer).unwrap();
}

/// The questions that a person has not answered yet.
fn open_questions(transcript: &Transcript) -> Vec<(Mark, Value)> {
    let mut open = BTreeMap::new();
    for entry in transcript.entries() {
        let Some(Event::AcpMessage(acp)) = entry.read().unwrap() else {
            continue;
        };
        let message: Value = acp.message.read().unwrap();
        let id = message["id"].to_string();
        match acp.from {
            AcpSide::Runtime if message.get("method").is_some() => {
                open.insert(id, (entry.mark(), message));
            }
            _ => {
                open.remove(&id);
            }
        }
    }

    open.into_values().collect()
}

/// Gives this answer to the next question, and returns the question.
pub fn answer_next(client: &mut Client, chat: ChatId, option: &str) -> String {
    let asked = client.follow_until(chat, |it| !open_questions(it).is_empty());
    let (request, question) = open_questions(&asked).remove(0);
    answer(client, chat, request, option);
    question.to_string()
}

pub fn finished_turns(client: &mut Client, chat: ChatId, count: usize) -> Transcript {
    client.follow_until(chat, |transcript| {
        let ended = transcript.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
        ended.len() == count
    })
}

/// The chat's entries once it has moved to `machine` and has had `turns` turns.
pub fn moved(client: &mut Client, chat: ChatId, machine: &MachineId, turns: usize) -> Transcript {
    client.follow_until(chat, |transcript| {
        let newest = transcript.pick(|event| match event {
            Event::ChatMoved(moved) => Some(moved.machine),
            _ => None,
        });
        let ended = transcript.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
        newest.last() == Some(machine) && ended.len() >= turns
    })
}

pub fn reasons(transcript: &Transcript) -> Vec<Option<MoveReason>> {
    transcript.pick(|event| match event {
        Event::AgentStarting(starting) => Some(starting.moved),
        _ => None,
    })
}

/// Moves a chat out of a Git worktree on `atlas`, which is deleted then, to a machine
/// that is lost before it sent a copy of the folder. The files have to be on `atlas`
/// again afterwards. `prepare` gets the repository of the worktree.
pub fn a_deleted_worktree_comes_back(
    [at_atlas, at_orion]: [Folders; 2],
    prepare: impl FnOnce(&mut Client, &Path),
) {
    let real = at_orion.home().join("bin/git");
    let sends_nothing = format!(
        "case \" $* \" in *\" pack-objects \"*) exit 1;; esac\nexec '{}' \"$@\"\n",
        real.display()
    );
    at_orion.plant("git", &sends_nothing);
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let [mut on_atlas, mut on_orion] = [&atlas, &orion].map(Server::connect);
    create_network(&mut on_atlas, "atlas");
    let atlas_id = on_atlas.machines()[0].machine.clone();
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    on_atlas.wait_at_most(2 * WITHIN);

    let around = tempfile::tempdir().unwrap();
    let around = around.path().canonicalize().unwrap();
    let [project, worktree] = ["project", "worktree"].map(|name| around.join(name));
    fs::create_dir(&project).unwrap();
    fs::write(project.join("committed.txt"), "committed").unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "Project"]);
    let worktree_text = worktree.to_str().unwrap();
    git(
        &project,
        &["worktree", "add", "-q", "-b", "work", worktree_text],
    );
    fs::write(worktree.join("notes.txt"), "not committed").unwrap();
    prepare(&mut on_atlas, &project);

    let start = start_in(&worktree);
    let chat = start.chat;
    on_atlas.ask(Command::StartChat(start)).unwrap();
    prompt(&mut on_atlas, chat, "work");
    finished_turns(&mut on_atlas, chat, 1);
    let to = Some(orion_id.clone());
    on_atlas.ask(Command::MoveChat { chat, to }).unwrap();
    wait_until(
        || on_orion.list(Default::default()),
        |chats| chats.contains(&chat),
    );
    moved(&mut on_orion, chat, &orion_id, 1);

    fs::remove_dir_all(&worktree).unwrap();
    orion.kill();

    let transcript = moved(&mut on_atlas, chat, &atlas_id, 1);
    let folders = transcript.pick(|event| match event {
        Event::ChatMoved(moved) => Some(PathBuf::from(moved.folder)),
        _ => None,
    });
    let back = folders.last().unwrap();
    let read = |name| fs::read_to_string(back.join(name)).unwrap();
    assert_eq!(read("notes.txt"), "not committed");
    assert_eq!(read("committed.txt"), "committed");
    assert_eq!(git(back, &["log", "--format=%s"]), "Project");
}

/// Deletes the folder of a chat whose agent waits for the next message. `prepare` sets
/// up the network.
pub fn a_missing_folder_pauses_its_chat(folders: &Folders, prepare: impl FnOnce(&mut Client)) {
    let server = Server::start(folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    prepare(&mut client);
    let around = tempfile::tempdir().unwrap();
    let folder = around.path().canonicalize().unwrap().join("project");
    fs::create_dir(&folder).unwrap();
    let start = start_in(&folder);
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    prompt(&mut client, chat, "work");
    finished_turns(&mut client, chat, 1);

    fs::remove_dir_all(&folder).unwrap();
    prompt(&mut client, chat, "go on");

    let transcript = client.follow_until(chat, |it| !it.pick(paused).is_empty());
    let says = format!(
        "The folder {} no longer exists. Restore it, then send any message to continue.",
        folder.display()
    );
    assert_eq!(transcript.pick(paused), [says]);
    assert!(!folder.exists());

    fs::create_dir(&folder).unwrap();
    prompt(&mut client, chat, "it is back");
    client.follow_until(chat, |it| {
        let taken = it.pick(|event| matches!(event, Event::PromptAccepted(_)).then_some(()));
        let ended = it.pick(|event| matches!(event, Event::TurnEnded(_)).then_some(()));
        taken.len() == 3 && ended.len() >= 2
    });
}

pub fn start_in(folder: &Path) -> StartChat {
    StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Chosen(folder.to_str().unwrap().to_owned()),
        tags: Default::default(),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        agent: Some(mock_agent()),
        repository: None,
    }
}

/// A route to an account of the agent that the tests have.
pub fn route(client: &mut Client) -> RouteId {
    let harness = HarnessId::new("mock");
    let account = AccountId::generate();
    let settings = Account {
        name: "Everyday".to_owned(),
        kind: AccountKind::Subscription {
            harness: harness.clone(),
        },
        monthly_limit: None,
    };
    change(client, SettingId::Account(account), &settings).unwrap();
    let id = RouteId::generate();
    let route = Route {
        name: "Everyday".to_owned(),
        steps: vec![RouteStep {
            choices: vec![RouteChoice {
                harness,
                model: ModelId::new("large"),
                account,
                effort: None,
            }],
        }],
    };
    change(client, SettingId::Route(id), &route).unwrap();
    id
}

/// Starts a chat without a folder in this group.
pub fn start_in_group(client: &mut Client, group: Option<GroupId>) -> ChatId {
    let start = StartChat {
        group,
        folder: ChatFolder::Throwaway,
        ..start_in(Path::new("/"))
    };
    let chat = start.chat;
    client.ask(Command::StartChat(start)).unwrap();
    chat
}

pub fn found(client: &mut Client, text: &str) -> Vec<Found> {
    found_with_tags(client, text, BTreeSet::new(), 10)
}

pub fn found_with_tags(
    client: &mut Client,
    text: &str,
    tags: BTreeSet<Tag>,
    limit: u32,
) -> Vec<Found> {
    let search = Command::SearchChats {
        text: text.to_owned(),
        tags,
        limit,
    };
    match client.ask(search).unwrap() {
        Reply::Found(found) => found,
        reply => panic!("expected finds, got {reply:?}"),
    }
}

pub fn paused(event: Event) -> Option<String> {
    match event {
        Event::ChatPaused(paused) => Some(paused.detail),
        _ => None,
    }
}

pub fn git(folder: &Path, arguments: &[&str]) -> String {
    let mut git = Program::new("git");
    git.current_dir(folder)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=Sam", "-c", "user.email=sam@example.com"]);
    let done = git.args(arguments).output().unwrap();
    assert!(done.status.success(), "{done:?}");
    String::from_utf8(done.stdout).unwrap().trim().to_owned()
}

/// Restarts the server of `atlas` with a setting that was stored while it was stopped,
/// as a later version could save it, which no window of this one can. Returns once
/// `client`, connected anew, sees the setting.
pub fn restart_with_stored(
    folders: &Folders,
    server: Server,
    client: &mut Client,
    id: &SettingId,
    value: &Value,
) -> Server {
    let machines = client.machines();
    let atlas = machines.into_iter().find(|it| it.name == "atlas").unwrap();
    server.stop();

    let network = folders.data().join("network");
    let place = fs::read(network.join("place.json")).unwrap();
    let place: Value = serde_json::from_slice(&place).unwrap();
    let key = serde_json::from_value(place["ledger_key"].clone()).unwrap();
    let path = network.join(format!("ledger-{}.db", atlas.machine));
    let value = RawJson::of(value).unwrap();
    let changes = [(id.clone(), Some(value.clone()))];
    let runtime = Runtime::new().unwrap();
    runtime.block_on(async {
        let key = LedgerKey::from_bytes(key);
        let opened = Ledger::open(atlas.machine.clone(), key, &path).await;
        let (ledger, _delivery) = opened.unwrap();
        let stored = async {
            while ledger
                .change_settings(&changes, &[], |_, _| Ok(()))
                .await
                .is_err()
            {
                task::yield_now().await;
            }
        };
        timeout(WITHIN, stored).await.unwrap();
        ledger.close().await.unwrap();
    });

    let server = Server::start(folders);
    *client = server.connect();
    client.wait_at_most(WITHIN);
    wait_until_it_follows(client, id, &value);
    server
}

pub fn wait_until_it_follows(client: &mut Client, id: &SettingId, value: &RawJson) {
    wait_until(
        || settings(client),
        |all| all.iter().any(|(it, kept)| it == id && kept == value),
    );
}

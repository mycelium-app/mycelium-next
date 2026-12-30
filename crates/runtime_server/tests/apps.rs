#![allow(clippy::unwrap_used)]

mod server;

use std::{
    fs::{self, DirBuilder, File},
    io::{BufRead, BufReader},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
    process::{Child, Command as Program, Stdio},
    time::{Duration, SystemTime},
};

use runtime_protocol::{
    app::{self, ChannelId, Event, OpenedBy, Started, Terminal},
    client::RUNTIME_FOLDER_VARIABLE,
    command::{
        Command, CommandError, ErrorReason, FromClient, FromServer, Reply, StartChat, VERSION,
    },
    id::{AppId, ChatId, Mark, McpServerId, PromptId},
    log::{AcpSide, ChatFolder, Event as LogEvent, Status, TurnOutcome},
    raw::RawJson,
    settings::{GroupPolicy, Internet, LimitChoices, PlaceChoice, Policy, Role},
};
use serde_json::{Value, json};

use crate::server::{
    Client, DISPLAY_OF_MACHINE, Folders, Server, Transcript,
    agent::{FINISHES, agent},
    mock_agent,
    network::{WITHIN, create_network, finished_turns, join, prompt, start_in, wait_until},
    policy::{free_throwaway_chats, isolated, limit_all_chats},
};

/// Sends these requests, and then keeps every line that it gets.
fn asks(commands: impl IntoIterator<Item = Command>) -> String {
    let requests = (1..)
        .zip(commands)
        .map(|(id, command)| FromClient::Request { id, command });
    let hello = FromClient::Hello { version: VERSION };
    let lines: Vec<_> = [hello]
        .into_iter()
        .chain(requests)
        .map(|line| serde_json::to_string(&line).unwrap())
        .collect();
    format!(
        "#!/bin/sh
echo run >> runs
trap 'echo stopped > ends; exit 0' TERM
/bin/cat <<'END'
{}
END
while IFS= read -r line; do printf '%s\\n' \"$line\" >> received; done
echo stopped > ends
",
        lines.join("\n"),
    )
}

/// Sends one request again as long as it cannot be answered, and keeps what it gets.
fn insists(command: Command) -> String {
    let request = FromClient::Request { id: 1, command };
    let hello = FromClient::Hello { version: VERSION };
    let [hello, request] = [hello, request].map(|line| serde_json::to_string(&line).unwrap());
    format!(
        "#!/bin/sh
trap 'exit 0' TERM
ask() {{ printf '%s\\n' '{request}'; }}
printf '%s\\n' '{hello}'
ask
while IFS= read -r line; do
  printf '%s\\n' \"$line\" >> received
  case \"$line\" in *'\"unavailable\"'*) /bin/sleep 0.1; ask;; esac
done
"
    )
}

/// Sends every message of a channel back on it, and keeps what it gets.
fn echoes() -> String {
    let hello = serde_json::to_string(&FromClient::Hello { version: VERSION }).unwrap();
    let send = app::Command::Send {
        channel: ChannelId(7777),
        message: RawJson::parse("8888".to_owned()).unwrap(),
    };
    let command = Command::App(send);
    let send = serde_json::to_string(&FromClient::Request { id: 1, command }).unwrap();
    let (before, rest) = send.split_once("7777").unwrap();
    let (between, after) = rest.split_once("8888").unwrap();
    format!(
        "#!/bin/sh
trap 'exit 0' TERM
printf '%s\\n' '{hello}'
while IFS= read -r line; do
  printf '%s\\n' \"$line\" >> received
  case \"$line\" in '{{\"app\":{{\"message\":'*)
    rest=${{line#*'\"channel\":'}}
    message=${{rest#*'\"message\":'}}
    printf '%s%s%s%s%s\\n' '{before}' \"${{rest%%,*}}\" '{between}' \"${{message%???}}\" '{after}'
  esac
done
"
    )
}

/// Sends each message of a channel to Runtime as a request of its own, and keeps what it gets.
fn passes_on() -> String {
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
struct App {
    folder: PathBuf,
    channel: ChannelId,
    asked: u64,
}

impl App {
    fn open(folder: PathBuf, window: &mut Client) -> Self {
        let open = Command::App(app::Command::OpenChannel {
            app: AppId::new("notes"),
            machine: None,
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

    fn prepare(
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

    fn ask(&mut self, window: &mut Client, command: Command) -> Result<Reply, CommandError> {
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

fn program(terminal: Terminal) -> Program {
    let mut program = Program::new(terminal.program);
    program
        .args(terminal.arguments)
        .env_clear()
        .envs(terminal.environment)
        .current_dir(terminal.folder);
    program
}

/// Opens the site that the last part of the prompt names and says what came back.
const OPENS_A_SITE: &str = r#"answer '"messageId":"m1"'
      state '"running"'
      site=${line##*'"text":"'}
      site=${site%%'"'*}
      say "$(/usr/bin/curl -s -o /dev/null --max-time 60 -w '%{http_code}' "http://$site/");"
      state '"idle","stopReason":"end_turn"'"#;

/// Does the same in a command of an app.
fn opens(app: &mut App, window: &mut Client, chat: ChatId, site: &str) -> Child {
    let site = format!("http://{site}/");
    let code = "%{http_code}";
    let curl = [
        "/usr/bin/curl",
        "-s",
        "-o",
        "/dev/null",
        "--max-time",
        "60",
        "-w",
        code,
        &site,
    ];
    let prepared = app.prepare(window, chat, Some(&curl)).unwrap();
    program(prepared).stdout(Stdio::piped()).spawn().unwrap()
}

fn answered(command: Child) -> String {
    let output = command.wait_with_output().unwrap();
    String::from_utf8(output.stdout).unwrap()
}

/// Whether the sandbox answered. It says the same for a site that does not exist as for
/// one that a person denied.
fn was_decided(command: Child) -> bool {
    answered(command).starts_with('5')
}

/// The questions of Runtime itself, each with its place in the log and the request's ID.
fn asked(transcript: &Transcript) -> Vec<(Mark, Value)> {
    let entries = transcript.entries().iter();
    let questions = entries.filter_map(|entry| match entry.read().unwrap()? {
        LogEvent::AcpMessage(acp) if acp.from == AcpSide::Runtime => {
            let message: Value = acp.message.read().unwrap();
            let is_question = message["method"] == "session/request_permission";
            is_question.then(|| (entry.mark(), message["id"].clone()))
        }
        _ => None,
    });
    questions.collect()
}

fn answer(window: &mut Client, chat: ChatId, request: Mark, option: &str) {
    let result = json!({ "outcome": { "outcome": "selected", "optionId": option } });
    let result = RawJson::of(&result).unwrap();
    let answer = Command::AnswerAgent {
        chat,
        request,
        result,
    };
    window.ask(answer).unwrap();
}

fn agents_started(transcript: &Transcript) -> usize {
    let is_start = |event| matches!(event, LogEvent::AgentStarting(_)).then_some(());
    transcript.pick(is_start).len()
}

/// Asks a person about every site.
fn asks_about_sites() -> Policy {
    let mut policy = isolated();
    policy.limits.internet.value = Internet::Listed;
    policy
}

/// The sandboxes that were made for programs of apps.
fn sandboxes_for_apps(folders: &Folders) -> Vec<PathBuf> {
    let found = fs::read_dir(folders.runtime().join("sandbox")).unwrap();
    let paths = found.map(|sandbox| sandbox.unwrap().path());
    paths
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("app-")
        })
        .collect()
}

/// What the app's server got, once `is_enough`.
fn received(folder: &Path, is_enough: impl Fn(&[FromServer]) -> bool) -> Vec<FromServer> {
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

fn answers(messages: &[FromServer]) -> Vec<Result<Reply, CommandError>> {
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

fn started(messages: &[FromServer]) -> Vec<Started> {
    let started = messages.iter().filter_map(|message| match message {
        FromServer::App(Event::Started(started)) => Some(started.clone()),
        _ => None,
    });
    started.collect()
}

fn lines(folder: &Path, file: &str) -> usize {
    let text = fs::read_to_string(folder.join(file));
    text.map_or(0, |text| text.lines().count())
}

fn new_chat() -> StartChat {
    StartChat {
        chat: ChatId::generate(),
        group: None,
        folder: ChatFolder::Throwaway,
        tags: Default::default(),
        route: None,
        agent: Some(mock_agent()),
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
    }
}

#[test]
fn a_server_hears_first_who_it_is_and_can_run_a_chat() {
    let folders = Folders::new();
    let start = new_chat();
    let chat = start.chat;
    let prompt = Server::prompt(chat, PromptId::generate(), "work");
    let app = folders.install_app("notes", &asks([Command::StartChat(start), prompt]));

    let server = Server::start(&folders);

    let got = received(&app, |got| answers(got).len() == 2);
    assert_eq!(got[0], FromServer::Hello { version: VERSION });
    let first = Started {
        app: AppId::new("notes"),
        network: None,
    };
    assert_eq!(got[1], FromServer::App(Event::Started(first)));
    assert_eq!(answers(&got), [Ok(Reply::Done), Ok(Reply::Done)]);
    assert_eq!(server.connect().list(Default::default()), [chat]);
    let mode = fs::metadata(&app).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
}

#[test]
fn a_server_cannot_do_what_only_a_person_may() {
    let folders = Folders::new();
    let chat = ChatId::generate();
    let no_sandbox = PlaceChoice {
        machine: None,
        policy: Some(GroupPolicy::None),
    };
    let unbound = StartChat {
        place: no_sandbox.clone(),
        ..new_chat()
    };
    let limited = StartChat {
        limits: LimitChoices {
            web_search: Some(true),
            ..Default::default()
        },
        ..new_chat()
    };
    let commands = [
        Command::StartChat(unbound),
        Command::StartChat(limited),
        Command::SetPlace {
            chat,
            place: no_sandbox,
        },
        Command::SetLimits {
            chat,
            limits: Default::default(),
        },
        Command::ChangeSettings {
            changes: Default::default(),
            based_on: Vec::new(),
        },
        Command::CreateNetwork {
            name: "atlas".to_owned(),
        },
        Command::Invite,
        Command::App(app::Command::OpenPersonChannel {
            server: McpServerId::generate(),
        }),
    ];
    let wanted = commands.len();
    let app = folders.install_app("notes", &asks(commands));

    let _server = Server::start(&folders);

    let got = received(&app, |got| answers(got).len() == wanted);
    for answer in answers(&got) {
        assert_eq!(answer.unwrap_err().reason, ErrorReason::NotAllowed);
    }
}

#[test]
fn servers_on_every_machine_hear_of_the_same_network() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas_app, orion_app] =
        [&at_atlas, &at_orion].map(|folders| folders.install_app("notes", &asks([])));
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    for app in [&atlas_app, &orion_app] {
        received(app, |got| started(got).len() == 1);
    }

    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);

    let [on_atlas, on_orion] = [&atlas_app, &orion_app].map(|app| {
        let got = received(app, |got| started(got).len() == 2);
        started(&got).remove(1).network.unwrap()
    });
    assert_eq!(on_atlas.id, on_orion.id);
    assert_eq!(on_atlas.key, on_orion.key);
    assert_eq!(on_orion.machine, orion_id);

    atlas.kill();
    orion.kill();
    fs::remove_file(orion_app.join("received")).unwrap();
    let _orion = Server::start(&at_orion);
    let got = received(&orion_app, |got| started(got).len() == 1);
    assert_eq!(started(&got).remove(0).network, Some(on_orion));
}

#[test]
fn a_server_on_a_worker_hears_what_another_wrote_also_after_it_was_cut_off() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    drop((on_atlas, on_orion));
    atlas.kill();
    orion.kill();
    let writes = |value: u64| {
        insists(Command::App(app::Command::Write {
            changes: vec![app::Change {
                address: app::Address {
                    scope: app::Scope::Network,
                    key: "duty".to_owned(),
                },
                value: Some(RawJson::of(&value).unwrap()),
                expects: app::Expects::Anything,
            }],
        }))
    };
    let follows = Command::App(app::Command::Follow {
        scope: None,
        prefix: String::new(),
    });
    at_atlas.install_app("notes", &writes(1));
    let app = at_orion.install_app("notes", &insists(follows));
    let has_heard = |wanted: u64| {
        move |got: &[FromServer]| {
            got.iter().any(|message| match message {
                FromServer::App(Event::Record(record)) => {
                    record.value.read::<u64>().unwrap() == wanted
                }
                _ => false,
            })
        }
    };

    let atlas = Server::start(&at_atlas);
    let _orion = Server::start(&at_orion);
    received(&app, has_heard(1));
    atlas.kill();
    let is_cut_off = FromServer::App(Event::StoreInReach(false));
    received(&app, |got| got.last() == Some(&is_cut_off));
    at_atlas.install_app("notes", &writes(2));
    let _atlas = Server::start(&at_atlas);

    let got = received(&app, has_heard(2));
    let is_back = FromServer::App(Event::StoreInReach(true));
    assert!(got.contains(&is_back));
}

#[test]
fn a_viewer_runs_no_servers() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let app = at_orion.install_app("notes", &asks([]));
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    received(&app, |got| started(got).len() == 1);

    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Viewer);

    wait_until(|| lines(&app, "ends"), |ends| *ends == 1);
}

#[test]
fn a_server_finds_runtime_in_the_folder_that_was_chosen_for_it() {
    let folders = Folders::new();
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"${RUNTIME_FOLDER_VARIABLE}\" > told\nexec /bin/cat > /dev/null\n"
    );
    let app = folders.install_app("notes", &script);

    let _server = Server::start(&folders);

    let told = || fs::read_to_string(app.join("told")).unwrap_or_default();
    let told = wait_until(told, |told| told.ends_with('\n'));
    let chosen = folders.runtime().canonicalize().unwrap();
    assert_eq!(told.trim_end(), chosen.to_str().unwrap());
}

#[test]
fn a_server_that_ends_is_started_again() {
    let folders = Folders::new();
    let app = folders.install_app("notes", "#!/bin/sh\necho run >> runs\necho broken >&2\n");

    let _server = Server::start(&folders);

    wait_until(|| lines(&app, "runs"), |runs| *runs >= 2);
    assert!(lines(&app, "server.log") >= 1);
}

#[test]
fn what_a_server_left_running_ends_with_it() {
    let folders = Folders::new();
    let leaves_a_child = "#!/bin/sh\n/bin/sleep 600 &\necho $! >> children\n";
    let app = folders.install_app("notes", leaves_a_child);

    let _server = Server::start(&folders);

    wait_until(|| lines(&app, "children"), |children| *children >= 1);
    let children = fs::read_to_string(app.join("children")).unwrap();
    let child = Path::new("/proc").join(children.lines().next().unwrap());
    let is_running = || {
        let state = fs::read_to_string(child.join("stat")).unwrap_or_default();
        !state.is_empty() && !state.contains(") Z ")
    };
    wait_until(is_running, |is_running| !is_running);
}

#[test]
fn servers_stop_with_runtime() {
    let folders = Folders::new();
    let app = folders.install_app("notes", &asks([]));
    let server = Server::start(&folders);
    received(&app, |got| started(got).len() == 1);

    let status = server.stop();

    assert!(status.success());
    assert_eq!(lines(&app, "ends"), 1);
    assert_eq!(lines(&app, "runs"), 1);
}

#[test]
fn a_description_that_cannot_be_used_does_not_keep_runtime_from_starting() {
    let folders = Folders::new();
    let good = folders.install_app("notes", &asks([]));
    fs::write(folders.apps().join("broken.json"), "{").unwrap();
    let bad_name = r#"{ "app": "../Notes", "name": "Notes", "server": "/bin/true" }"#;
    fs::write(folders.apps().join("name.json"), bad_name).unwrap();

    let _server = Server::start(&folders);

    received(&good, |got| started(got).len() == 1);
    assert_eq!(fs::read_dir(good.parent().unwrap()).unwrap().count(), 1);
}

fn send(client: &mut Client, channel: ChannelId, message: String) -> Result<Reply, CommandError> {
    let message = RawJson::parse(message).unwrap();
    client.ask(Command::App(app::Command::Send { channel, message }))
}

fn next_event(client: &mut Client) -> Event {
    loop {
        if let FromServer::App(event) = client.next_message() {
            return event;
        }
    }
}

#[test]
fn a_window_talks_to_the_server_on_another_machine_until_one_of_them_is_gone() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let app = at_orion.install_app("notes", &echoes());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut window, mut on_orion) = (atlas.connect(), orion.connect());
    window.wait_at_most(WITHIN);
    on_orion.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    let atlas_id = window.machines()[0].machine.clone();
    let orion_id = join(&mut window, &mut on_orion, "orion", Role::Worker);
    let open = |window: &mut Client| {
        let open = Command::App(app::Command::OpenChannel {
            app: AppId::new("notes"),
            machine: Some(orion_id.clone()),
        });
        let opened = wait_until(|| window.ask(open.clone()), Result::is_ok);
        let Ok(Reply::App(app::Reply::ChannelOpened { channel })) = opened else {
            panic!("{opened:?} is not a channel");
        };
        channel
    };

    let first = open(&mut window);
    for message in ["1", r#"{ "b": 2 }"#] {
        send(&mut window, first, message.to_owned()).unwrap();
        let echo = Event::Message {
            channel: first,
            message: RawJson::parse(message.to_owned()).unwrap(),
        };
        assert_eq!(next_event(&mut window), echo);
    }

    let too_long = format!("\"{}\"", "m".repeat(1024 * 1024));
    let too_long = send(&mut window, first, too_long);
    assert_eq!(too_long.unwrap_err().reason, ErrorReason::TooLarge);
    let close = app::Command::CloseChannel { channel: first };
    window.ask(Command::App(close)).unwrap();
    assert!(send(&mut window, first, "3".to_owned()).is_err());
    let is_closed = |message: &FromServer| {
        matches!(
            message,
            FromServer::App(Event::ChannelClosed { reason: None, .. })
        )
    };
    let got = received(&app, |got| got.iter().any(is_closed));
    let by = got.iter().find_map(|message| match message {
        FromServer::App(Event::ChannelOpened { by, .. }) => Some(by.clone()),
        _ => None,
    });
    assert_eq!(by, Some(OpenedBy::Window(Some(atlas_id))));

    let second = open(&mut window);
    assert_ne!(second, first);
    orion.kill();
    let Event::ChannelClosed { channel, reason } = next_event(&mut window) else {
        panic!("the channel is still open");
    };
    assert_eq!(channel, second);
    assert!(reason.is_some());
}

#[test]
fn an_app_runs_programs_in_a_chats_folder_under_the_policy_of_that_moment() {
    let folders = Folders::new().with_sandbox();
    let outside = tempfile::tempdir().unwrap();
    let secret = outside.path().join("secret.txt");
    fs::write(&secret, "made up").unwrap();
    let work = folders.home().join("work");
    fs::create_dir(&work).unwrap();
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    let start = start_in(&work);
    let chat = start.chat;
    window.ask(Command::StartChat(start)).unwrap();
    let mut app = App::open(app, &mut window);
    let script = format!(
        "echo \"$1\" > \"$1\"; /bin/cat '{}' 2> /dev/null || echo closed",
        secret.display()
    );

    let free = ["/bin/sh", "-c", &script, "sh", "without one"];
    let free = app.prepare(&mut window, chat, Some(&free)).unwrap();
    let free = program(free).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&free.stdout), "made up");
    limit_all_chats(&mut window, &isolated());
    let limited = ["/bin/sh", "-c", &script, "sh", "with one"];
    let limited = app.prepare(&mut window, chat, Some(&limited)).unwrap();
    let limited = program(limited).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&limited.stdout), "closed\n");
    for made in ["without one", "with one"] {
        let written = fs::read_to_string(work.join(made)).unwrap();
        assert_eq!(written.trim_end(), made);
    }

    let shell = app.prepare(&mut window, chat, None).unwrap();
    assert!(shell.arguments.last().unwrap().starts_with('/'));
    assert_eq!(shell.environment["TERM"], "xterm-256color");
    assert_eq!(Path::new(&shell.folder), work);
}

#[test]
fn a_sandbox_for_an_app_stays_until_its_program_ends() {
    let folders = Folders::new().with_sandbox();
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    limit_all_chats(&mut window, &isolated());
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);
    let waits = ["/bin/sh", "-c", "echo ready; read -r line; exit 0"];
    let running = app.prepare(&mut window, chat, Some(&waits)).unwrap();
    let mut running = program(running)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut output = BufReader::new(running.stdout.take().unwrap());
    output.read_line(&mut said).unwrap();
    assert_eq!(said, "ready\n");
    let sandbox = sandboxes_for_apps(&folders).remove(0);
    let an_hour_ago = SystemTime::now() - Duration::from_secs(60 * 60);
    let in_use = File::options().write(true).open(sandbox.join("in-use"));
    in_use.unwrap().set_modified(an_hour_ago).unwrap();

    app.prepare(&mut window, chat, None).unwrap();
    assert!(sandboxes_for_apps(&folders).contains(&sandbox));
    drop(running.stdin.take());
    assert!(running.wait().unwrap().success());
    let is_gone = || {
        app.prepare(&mut window, chat, None).unwrap();
        !sandboxes_for_apps(&folders).contains(&sandbox)
    };
    wait_until(is_gone, |is_gone| *is_gone);

    let unfinished = sandboxes_for_apps(&folders).remove(0);
    fs::remove_file(unfinished.join("in-use")).unwrap();
    let folder = File::open(&unfinished).unwrap();
    folder.set_modified(an_hour_ago).unwrap();
    app.prepare(&mut window, chat, None).unwrap();
    assert!(!sandboxes_for_apps(&folders).contains(&unfinished));
}

#[test]
fn a_program_finds_the_desktop_of_its_chat_only_while_that_runs() {
    let folders = Folders::new();
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    free_throwaway_chats(&mut window);
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);
    let sandboxes = folders.runtime().join("sandbox");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&sandboxes)
        .unwrap();
    let display = sandboxes.join(format!("{chat}.wl"));
    let display = display.to_str().unwrap();
    let running = UnixListener::bind(display).unwrap();

    let free = app.prepare(&mut window, chat, None).unwrap();
    assert_eq!(free.environment["WAYLAND_DISPLAY"], display);

    limit_all_chats(&mut window, &isolated());
    let limited = app.prepare(&mut window, chat, None).unwrap();
    assert!(!limited.environment.contains_key("WAYLAND_DISPLAY"));
    let sandbox = sandboxes_for_apps(&folders).remove(0);
    let settings = fs::read(sandbox.join("settings.json")).unwrap();
    let settings: Value = serde_json::from_slice(&settings).unwrap();
    assert_eq!(settings["display"], display);

    free_throwaway_chats(&mut window);
    drop(running);
    let without = app.prepare(&mut window, chat, None).unwrap();
    assert_eq!(without.environment["WAYLAND_DISPLAY"], DISPLAY_OF_MACHINE);
}

#[test]
fn a_program_for_a_chat_is_refused_with_the_reason() {
    let folders = Folders::new();
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);

    let nothing = app.prepare(&mut window, chat, Some(&[]));
    assert_eq!(nothing.unwrap_err(), ErrorReason::InvalidRequest);
    let unknown = app.prepare(&mut window, ChatId::generate(), None);
    assert_eq!(unknown.unwrap_err(), ErrorReason::ChatNotFound);
    let by_a_window = Command::App(app::Command::PrepareTerminal {
        chat,
        command: None,
    });
    let by_a_window = window.ask(by_a_window);
    assert_eq!(by_a_window.unwrap_err().reason, ErrorReason::NotAllowed);
}

#[test]
fn a_program_for_a_chat_starts_only_on_the_machine_that_was_chosen_for_it() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let app = at_atlas.install_app("notes", &passes_on());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut window, mut on_orion) = (atlas.connect(), orion.connect());
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    let orion_id = join(&mut window, &mut on_orion, "orion", Role::Worker);
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);
    app.prepare(&mut window, chat, None).unwrap();
    orion.kill();

    let place = PlaceChoice {
        machine: Some(orion_id),
        policy: None,
    };
    window.ask(Command::SetPlace { chat, place }).unwrap();

    let elsewhere = app.prepare(&mut window, chat, None);
    assert_eq!(elsewhere.unwrap_err(), ErrorReason::Unavailable);
}

#[test]
fn an_error_after_a_restart_still_hides_what_the_app_gave_the_agent() {
    let folders = Folders::new();
    let app_folder = folders.install_app("notes", &passes_on());
    let go = app_folder.join("go");
    let quotes_its_key = r#"answer '"messageId":"m1"'
      state '"running"'
      while [ ! -e 'GO' ]; do /bin/sleep 0.1; done
      state '"idle","stopReason":"error","error":{"code":-32602,"message":"Bad key '"$NOTES_KEY"'"}'"#;
    let quotes_its_key = quotes_its_key.replace("GO", go.to_str().unwrap());
    folders.install("acp_mock", &agent(&quotes_its_key));
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    let mut app = App::open(app_folder, &mut window);
    let address = app::Address {
        scope: app::Scope::Group(None),
        key: "environment".to_owned(),
    };
    let gives = |key: &str| {
        let value = json!({ "NOTES_KEY": key });
        Command::App(app::Command::Write {
            changes: vec![app::Change {
                address: address.clone(),
                value: Some(RawJson::of(&value).unwrap()),
                expects: app::Expects::Anything,
            }],
        })
    };
    app.ask(&mut window, gives("harbour")).unwrap();
    let mut start = new_chat();
    start.inputs.environment = Some(address.clone());
    let chat = start.chat;
    app.ask(&mut window, Command::StartChat(start)).unwrap();
    prompt(&mut window, chat, "one");
    folders.wait_until_agent_wrote(chat, "running");
    app.ask(&mut window, gives("lantern")).unwrap();
    server.kill();

    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    fs::write(go, "").unwrap();

    let transcript = finished_turns(&mut window, chat, 1);
    let failures = transcript.pick(|event| match event {
        LogEvent::TurnEnded(ended) => match ended.outcome {
            TurnOutcome::Failed { message } => Some(message),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("Bad key [hidden]"), "{failures:?}");
}

#[test]
fn what_a_person_allows_for_the_chat_counts_for_its_agent_and_its_commands_alike() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &agent(OPENS_A_SITE));
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    limit_all_chats(&mut window, &asks_about_sites());
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);

    let command = opens(&mut app, &mut window, chat, "first.invalid");
    let transcript = window.follow_until(chat, |it| asked(it).len() == 1);
    assert_eq!(agents_started(&transcript), 0);
    window.wait_for_status(chat, Status::Waiting);
    answer(&mut window, chat, asked(&transcript)[0].0, "allow_for_chat");
    assert!(was_decided(command));

    prompt(&mut window, chat, "first.invalid");
    let transcript = finished_turns(&mut window, chat, 1);
    assert_eq!(asked(&transcript).len(), 1);
    prompt(&mut window, chat, "second.invalid");
    let transcript = window.follow_until(chat, |it| asked(it).len() == 2);
    answer(&mut window, chat, asked(&transcript)[1].0, "allow_for_chat");
    finished_turns(&mut window, chat, 2);

    let command = opens(&mut app, &mut window, chat, "second.invalid");
    assert!(was_decided(command));
    let command = opens(&mut app, &mut window, chat, "third.invalid");
    let transcript = window.follow_until(chat, |it| asked(it).len() == 3);
    answer(&mut window, chat, asked(&transcript)[2].0, "reject");
    assert!(was_decided(command));
    let command = opens(&mut app, &mut window, chat, "third.invalid");
    let transcript = window.follow_until(chat, |it| asked(it).len() == 4);
    answer(&mut window, chat, asked(&transcript)[3].0, "reject");
    assert!(was_decided(command));
}

#[test]
fn a_question_of_a_command_still_waits_after_an_agent_started() {
    let folders = Folders::new().with_sandbox();
    folders.install("acp_mock", &agent(FINISHES));
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    limit_all_chats(&mut window, &asks_about_sites());
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);
    let command = opens(&mut app, &mut window, chat, "first.invalid");
    window.follow_until(chat, |it| asked(it).len() == 1);

    prompt(&mut window, chat, "work");

    let transcript = window.follow_until(chat, |it| {
        let ended = it.pick(|event| matches!(event, LogEvent::TurnEnded(_)).then_some(()));
        asked(it).len() == 2 && ended.len() == 1
    });
    let asked = asked(&transcript);
    assert_eq!(asked[0].1, asked[1].1);
    window.wait_for_status(chat, Status::Waiting);
    answer(&mut window, chat, asked[0].0, "allow_once");
    assert!(was_decided(command));
}

#[test]
fn an_agent_that_cannot_start_is_tried_once_while_a_question_of_a_command_waits() {
    let folders = Folders::new().with_sandbox();
    let ready = r#"answer '"sessionId":"s1",'"$options" ;;"#;
    let never_ready = agent(FINISHES).replace(ready, "exit 3 ;;");
    folders.install("acp_mock", &never_ready);
    let app = folders.install_app("notes", &passes_on());
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    create_network(&mut window, "atlas");
    limit_all_chats(&mut window, &asks_about_sites());
    let chat = window.start_chat();
    let mut app = App::open(app, &mut window);
    let command = opens(&mut app, &mut window, chat, "first.invalid");
    window.follow_until(chat, |it| asked(it).len() == 1);

    prompt(&mut window, chat, "work");

    let transcript = window.follow_until(chat, |it| asked(it).len() == 3);
    let exits = transcript.pick(|event| matches!(event, LogEvent::AgentExited(_)).then_some(()));
    assert_eq!(exits.len(), 1);
    assert_eq!(agents_started(&transcript), 1);
    answer(&mut window, chat, asked(&transcript)[2].0, "allow_once");
    assert!(was_decided(command));
}

#[test]
fn no_app_takes_the_name_of_runtimes_own_tools() {
    let folders = Folders::new();
    let folder = folders.install_app("runtime", &asks([]));

    let (server, log) = Server::start_with_log(&folders);
    let _client = server.connect();

    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains("is Runtime's own"), "{log}");
    assert!(!folder.exists());
}

#[test]
fn a_window_cannot_speak_to_runtimes_own_tools() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut window = server.connect();
    window.wait_at_most(WITHIN);
    let open = Command::App(app::Command::OpenChannel {
        app: AppId::new("runtime"),
        machine: None,
    });
    let opened = window.ask(open).unwrap();
    let Reply::App(app::Reply::ChannelOpened { channel }) = opened else {
        panic!("{opened:?} is not a channel");
    };

    let closed = loop {
        if let FromServer::App(Event::ChannelClosed { channel, .. }) = window.next_message() {
            break channel;
        }
    };

    assert_eq!(closed, channel);
}

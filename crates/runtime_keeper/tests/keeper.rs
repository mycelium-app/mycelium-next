#![cfg(target_os = "linux")]
#![allow(clippy::unwrap_used)]

use std::{
    ffi::OsString,
    fs,
    io::Write as _,
    os::unix::process::CommandExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use runtime_keeper::{
    AttachError, Attachment, Cause, Deadline, Ended, Entry, EntryKind, Event, Exit, Keeper, Launch,
    Moment, SendError, StartError, StartFailure,
};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    net::unix::pipe,
    sync::oneshot,
    time::timeout,
};

const STUCK: Duration = Duration::from_secs(50);
const FAR_AWAY: Duration = Duration::from_secs(3600);
const NO_GRACE: Duration = Duration::ZERO;

struct Folder {
    root: TempDir,
}

impl Folder {
    fn new() -> Self {
        Self {
            root: TempDir::new().unwrap(),
        }
    }

    fn keeper(&self) -> PathBuf {
        self.root.path().join("keeper")
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn launch(&self, script: &str) -> Launch {
        Launch {
            folder: self.keeper(),
            program: "/bin/sh".into(),
            arguments: vec!["-c".into(), script.into()],
            working_folder: self.root.path().to_owned(),
            environment: vec![("PATH".into(), std::env::var_os("PATH").unwrap())],
            deadline: None,
            wait_for_previous: Duration::ZERO,
        }
    }

    async fn start(&self, script: &str) {
        keeper().start(self.launch(script)).await.unwrap();
    }

    async fn attach(&self, after: u64) -> Attachment {
        keeper().attach(&self.keeper(), after).await.unwrap()
    }

    /// The two processes that make up the keeper of this folder.
    fn guard_and_holder(&self) -> [i32; 2] {
        let mut both = lock_holders(&self.keeper().join("lock"));
        if parent(both[0]) == Some(both[1]) {
            both.reverse();
        }

        both.try_into().unwrap()
    }
}

/// Leaves no keeper behind, also when a test fails.
impl Drop for Folder {
    fn drop(&mut self) {
        let path = self.keeper().join("lock");
        if let Ok(lock) = fs::File::open(&path) {
            for pid in lock_holders(&path) {
                let _ = std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .status();
            }

            let _ = lock.lock();
        }
    }
}

fn lock_holders(lock: &Path) -> Vec<i32> {
    let lock = fs::canonicalize(lock).unwrap();
    let holds = |pid: &i32| {
        let open = fs::read_dir(format!("/proc/{pid}/fd"));
        open.into_iter()
            .flatten()
            .flatten()
            .any(|file| fs::read_link(file.path()).is_ok_and(|target| target == lock))
    };

    processes()
        .filter(|pid| *pid != std::process::id() as i32 && holds(pid))
        .collect()
}

fn keeper() -> Keeper {
    Keeper::new(env!("CARGO_BIN_EXE_runtime_keeper"))
}

fn processes() -> impl Iterator<Item = i32> {
    fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
}

fn status(pid: i32) -> Option<(char, i32)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_whitespace();

    Some((fields.next()?.chars().next()?, fields.next()?.parse().ok()?))
}

fn state(pid: i32) -> Option<char> {
    status(pid).map(|(state, _)| state)
}

fn parent(pid: i32) -> Option<i32> {
    status(pid).map(|(_, parent)| parent)
}

fn is_gone(pid: i32) -> bool {
    matches!(state(pid), None | Some('Z' | 'X'))
}

fn signal(name: &str, pid: i32) {
    let sent = std::process::Command::new("kill")
        .args(["-s", name, "--", &pid.to_string()])
        .status();
    assert!(sent.unwrap().success(), "nothing to signal");
}

/// Every process holding the other end of a named pipe closes it by ending.
struct Lifeline {
    opened: Option<oneshot::Receiver<fs::File>>,
    receiver: Option<BufReader<pipe::Receiver>>,
}

impl Lifeline {
    fn new(folder: &Folder) -> Self {
        let path = folder.file("lifeline");
        let made = std::process::Command::new("mkfifo").arg(&path).status();
        assert!(made.unwrap().success());
        let (send, opened) = oneshot::channel();
        std::thread::spawn(move || send.send(fs::File::open(path).unwrap()));

        Self {
            opened: Some(opened),
            receiver: None,
        }
    }

    /// Waits for the first process to open the other end.
    async fn receiver(&mut self) -> &mut BufReader<pipe::Receiver> {
        if let Some(opened) = self.opened.take() {
            let file = in_time(opened).await.unwrap();
            let receiver = pipe::Receiver::from_file(file).unwrap();
            self.receiver = Some(BufReader::new(receiver));
        }

        self.receiver.as_mut().unwrap()
    }

    async fn line(&mut self) -> String {
        let mut line = String::new();
        let receiver = self.receiver().await;
        in_time(receiver.read_line(&mut line)).await.unwrap();

        line.trim_end().to_owned()
    }

    async fn pid(&mut self) -> i32 {
        self.line().await.parse().unwrap()
    }

    async fn everyone_is_gone(&mut self) {
        let mut rest = Vec::new();
        let receiver = self.receiver().await;
        in_time(receiver.read_to_end(&mut rest)).await.unwrap();
    }
}

async fn in_time<T>(future: impl Future<Output = T>) -> T {
    timeout(STUCK, future).await.expect("nothing happened")
}

async fn next(attachment: &mut Attachment) -> Entry {
    match in_time(attachment.receiver.next()).await.unwrap() {
        Event::Entry(entry) => entry,
        Event::Stderr(_) => panic!("nobody asked for standard error"),
    }
}

async fn next_output(attachment: &mut Attachment) -> Vec<u8> {
    loop {
        let entry = next(attachment).await;
        if matches!(entry.kind, EntryKind::Output { .. }) {
            return entry.bytes;
        }
    }
}

async fn wait_for(attachment: &mut Attachment, kind: &EntryKind) -> Entry {
    loop {
        let entry = next(attachment).await;
        if entry.kind == *kind {
            return entry;
        }
    }
}

async fn until_end(attachment: &mut Attachment) -> (Vec<Entry>, Ended, Vec<u8>) {
    let mut before = Vec::new();
    loop {
        let entry = next(attachment).await;
        if let EntryKind::Ended(ended) = entry.kind {
            return (before, ended, entry.bytes);
        }

        before.push(entry);
    }
}

fn outputs(entries: &[Entry]) -> Vec<&[u8]> {
    entries
        .iter()
        .filter(|entry| matches!(entry.kind, EntryKind::Output { .. }))
        .map(|entry| entry.bytes.as_slice())
        .collect()
}

fn ended(exit: Exit, cause: Cause) -> Ended {
    Ended {
        exit: Some(exit),
        cause,
    }
}

const KILLED: Exit = Exit::Signal(9);

#[tokio::test]
async fn lines_pass_both_ways_byte_for_byte() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let mut client = folder.attach(0).await;

    let lines: [&[u8]; 4] = [
        br#"{"b": 1.0,  "a":"\u00e9"}"#,
        b"",
        b"\xff\0 not text\r",
        b"  ",
    ];
    for (number, line) in (1..).zip(lines) {
        client.sender.send(number, line).await.unwrap();
    }

    for line in lines {
        assert_eq!(next_output(&mut client).await, line);
    }
}

#[tokio::test]
async fn a_line_with_a_newline_is_refused() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let mut client = folder.attach(0).await;

    let sent = client.sender.send(1, b"one\ntwo").await;

    assert!(matches!(sent, Err(SendError::ContainsNewline)));
}

#[tokio::test]
async fn output_without_a_final_newline_is_marked() {
    let folder = Folder::new();
    folder.start("printf 'whole\\npart'").await;
    let mut client = folder.attach(0).await;

    let (entries, end, _) = until_end(&mut client).await;

    let kinds: Vec<_> = entries
        .into_iter()
        .map(|entry| (entry.kind, entry.bytes))
        .collect();
    assert_eq!(
        kinds,
        [
            (EntryKind::Started, b"".to_vec()),
            (EntryKind::Output { complete: true }, b"whole".to_vec()),
            (EntryKind::Output { complete: false }, b"part".to_vec()),
        ]
    );
    assert_eq!(end, ended(Exit::Code(0), Cause::Itself));
}

#[tokio::test]
async fn the_process_gets_exactly_the_environment_and_folder_asked_for() {
    let folder = Folder::new();
    let mut launch = folder.launch("");
    launch.program = "/usr/bin/env".into();
    launch.arguments = vec!["sh".into(), "-c".into(), "pwd; env".into()];
    launch.environment.push(("WILLOW".into(), "a b".into()));
    keeper().start(launch).await.unwrap();
    let mut client = folder.attach(0).await;

    let (entries, _, _) = until_end(&mut client).await;

    let lines: Vec<String> = outputs(&entries)
        .iter()
        .map(|line| String::from_utf8_lossy(line).into_owned())
        .collect();
    let root = fs::canonicalize(folder.root.path()).unwrap();
    assert_eq!(Path::new(&lines[0]), root);
    let mut names: Vec<&str> = lines[1..]
        .iter()
        .filter_map(|line| line.split('=').next())
        .filter(|name| !["_", "SHLVL", "PWD", "OLDPWD"].contains(name))
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["PATH", "RUNTIME_KEEPER_FOLDER", "WILLOW"]);
    assert!(lines.contains(&"WILLOW=a b".to_owned()));
}

#[tokio::test]
async fn a_client_that_returns_gets_every_entry_once() {
    let folder = Folder::new();
    folder
        .start("i=0; while [ $i -lt 3000 ]; do echo $i; i=$((i+1)); done; exec cat")
        .await;

    let mut seen = Vec::new();
    let mut after = 0;
    while seen.len() < 3000 {
        let mut client = folder.attach(after).await;
        for _ in 0..400 {
            let entry = next(&mut client).await;
            assert_eq!(entry.number, after + 1);
            after = entry.number;
            if entry.kind == (EntryKind::Output { complete: true }) {
                seen.push(entry.bytes);
            }

            if seen.len() == 3000 {
                break;
            }
        }
    }

    let expected: Vec<Vec<u8>> = (0..3000).map(|i| i.to_string().into_bytes()).collect();
    assert_eq!(seen, expected);
}

/// Not a test of its own: other tests run it as the program that uses the
/// keeper, to kill it.
#[tokio::test]
#[ignore = "run by other tests"]
async fn server_program() {
    let Some(folder) = std::env::var_os("SERVER_KEEPER_FOLDER") else {
        return;
    };
    let folder = PathBuf::from(folder);
    let root = folder.parent().unwrap();
    let launch = Launch {
        folder: folder.clone(),
        program: "/bin/sh".into(),
        arguments: vec!["-c".into(), "echo ready; exec cat".into()],
        working_folder: root.to_owned(),
        environment: vec![("PATH".into(), std::env::var_os("PATH").unwrap())],
        deadline: None,
        wait_for_previous: Duration::ZERO,
    };
    keeper().start(launch).await.unwrap();
    let mut client = keeper().attach(&folder, 0).await.unwrap();
    client.sender.send(1, b"from the first").await.unwrap();
    wait_for(&mut client, &EntryKind::Input { number: 1 }).await;
    let mut lifeline = fs::OpenOptions::new()
        .write(true)
        .open(root.join("lifeline"))
        .unwrap();
    lifeline.write_all(b"attached\n").unwrap();
    std::future::pending::<()>().await;
}

#[tokio::test]
async fn the_process_does_not_notice_that_the_program_using_it_was_killed() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    let mut server = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "server_program", "--ignored"])
        .env("SERVER_KEEPER_FOLDER", folder.keeper())
        .process_group(0)
        .spawn()
        .unwrap();
    assert_eq!(lifeline.line().await, "attached");
    let group = -i32::try_from(server.id()).unwrap();
    signal("KILL", group);
    server.wait().unwrap();

    let mut client = folder.attach(0).await;
    assert_eq!(client.last_input, 1);
    client.sender.send(1, b"from the first").await.unwrap();
    client.sender.send(2, b"from the second").await.unwrap();

    assert_eq!(next_output(&mut client).await, b"ready");
    assert_eq!(next_output(&mut client).await, b"from the first");
    assert_eq!(next_output(&mut client).await, b"from the second");
}

#[tokio::test]
async fn a_line_sent_just_before_leaving_arrives() {
    let folder = Folder::new();
    folder.start("read line; echo \"got $line\"").await;
    let mut client = folder.attach(0).await;
    client.sender.send(7, b"last words").await.unwrap();
    drop(client);

    let mut client = folder.attach(0).await;

    assert_eq!(next_output(&mut client).await, b"got last words");
}

#[tokio::test]
async fn a_newer_client_takes_over() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let mut older = folder.attach(1).await;
    let mut newer = folder.attach(1).await;

    assert!(in_time(older.receiver.next()).await.is_err());
    newer.sender.send(1, b"mine").await.unwrap();
    assert_eq!(next_output(&mut newer).await, b"mine");
}

#[tokio::test]
async fn very_long_lines_pass_both_ways() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let mut client = folder.attach(1).await;
    let line: Vec<u8> = (0..40_000_000_u32).map(|i| b'a' + (i % 23) as u8).collect();

    client.sender.send(1, &line).await.unwrap();

    let echoed = next_output(&mut client).await;
    assert!(echoed == line);
}

#[tokio::test]
async fn a_client_that_does_not_read_holds_nothing_up() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    folder
        .start("yes $(printf %01000d 0) | head -n 60000; echo written >lifeline; exec cat")
        .await;
    let mut client = folder.attach(1).await;

    assert_eq!(lifeline.line().await, "written");

    let [_, holder] = folder.guard_and_holder();
    let memory = fs::read_to_string(format!("/proc/{holder}/status")).unwrap();
    let most: u64 = memory
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.split_whitespace().next()?.parse().ok())
        .unwrap();
    assert!(most < 40_000, "the keeper used {most} kB");
    for number in 2..60_002 {
        assert_eq!(next(&mut client).await.number, number);
    }
}

#[tokio::test]
async fn saved_entries_are_forgotten_and_the_rest_is_kept() {
    let folder = Folder::new();
    folder
        .start("yes $(printf %01000d 0) | head -n 20000; exec cat")
        .await;
    let mut client = folder.attach(0).await;
    while next(&mut client).await.number < 20_001 {}
    let before = journal_size(&folder);

    client.sender.saved(20_000).await.unwrap();
    client.sender.send(4, b"after").await.unwrap();
    assert_eq!(next_output(&mut client).await, b"after");

    assert!(journal_size(&folder) < before / 2);
    let Err(AttachError::Trimmed { oldest_after }) = keeper().attach(&folder.keeper(), 0).await
    else {
        panic!("the first entries should be gone");
    };
    assert!(oldest_after <= 20_000);
    let mut client = folder.attach(20_000).await;
    assert_eq!(client.last_input, 4);
    assert_eq!(next(&mut client).await.number, 20_001);
}

fn journal_size(folder: &Folder) -> u64 {
    let files = fs::read_dir(folder.keeper().join("journal")).unwrap();

    files
        .map(|file| file.unwrap().metadata().unwrap().len())
        .sum()
}

#[tokio::test]
async fn asking_for_entries_the_journal_never_had_is_an_error() {
    let folder = Folder::new();
    folder.start("exec cat").await;

    let attached = keeper().attach(&folder.keeper(), 812).await;

    assert!(matches!(attached, Err(AttachError::Ahead { last: 1 })));
}

#[tokio::test]
async fn a_second_process_does_not_start_in_the_same_folder() {
    let folder = Folder::new();
    folder.start("exec cat").await;

    let second = keeper().start(folder.launch("exec cat")).await;

    assert!(matches!(
        second,
        Err(StartError::Refused(StartFailure::AlreadyRunning))
    ));
}

#[tokio::test]
async fn the_next_process_continues_the_journal() {
    let folder = Folder::new();
    folder.start("read line; echo first; exit 3").await;
    let mut client = folder.attach(0).await;
    client.sender.send(5, b"go").await.unwrap();
    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(Exit::Code(3), Cause::Itself));
    let last = entries.last().unwrap().number + 1;
    client.sender.saved(last).await.unwrap();

    let mut launch = folder.launch("echo second; exec cat");
    launch.wait_for_previous = STUCK;
    keeper().start(launch).await.unwrap();

    let mut client = folder.attach(last).await;
    assert_eq!(client.last_input, 5);
    let started = next(&mut client).await;
    assert!(started.number > last);
    assert_eq!(started.kind, EntryKind::Started);
    assert_eq!(next_output(&mut client).await, b"second");
}

#[tokio::test]
async fn a_program_that_does_not_exist_is_reported() {
    let folder = Folder::new();
    let mut launch = folder.launch("");
    launch.program = "/no/such/program".into();

    let started = keeper().start(launch).await;

    let Err(StartError::Refused(StartFailure::Process { error })) = started else {
        panic!("{started:?}");
    };
    assert!(error.contains("No such file"), "{error}");
}

#[tokio::test]
async fn attaching_where_nothing_was_started_is_an_error() {
    let folder = Folder::new();

    let attached = keeper().attach(&folder.keeper(), 0).await;

    assert!(matches!(
        attached,
        Err(AttachError::Start(StartError::Refused(
            StartFailure::NothingKept
        )))
    ));
}

#[tokio::test]
async fn the_end_and_standard_error_reach_a_client_that_comes_later() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    folder
        .start("exec 3>lifeline; echo opened >&3; yes noise | head -n 100000 >&2; echo the reason >&2; kill -SEGV $$")
        .await;
    assert_eq!(lifeline.line().await, "opened");
    lifeline.everyone_is_gone().await;

    let mut client = folder.attach(0).await;
    let (_, end, errors) = until_end(&mut client).await;

    assert_eq!(end, ended(Exit::Signal(11), Cause::Itself));
    assert_eq!(errors.len(), 64 * 1024);
    assert!(errors.ends_with(b"noise\nthe reason\n"));
}

#[tokio::test]
async fn standard_error_can_be_read_while_the_process_runs() {
    let folder = Folder::new();
    folder.start("echo hello >&2; echo written; exec cat").await;
    let mut client = folder.attach(0).await;
    next_output(&mut client).await;

    loop {
        client.sender.request_stderr().await.unwrap();
        match in_time(client.receiver.next()).await.unwrap() {
            Event::Stderr(errors) if errors.is_empty() => {}
            Event::Stderr(errors) => return assert_eq!(errors, b"hello\n"),
            Event::Entry(entry) => panic!("{entry:?}"),
        }
    }
}

/// A process with a child in its group and one that left the group and the
/// session, all ignoring polite signals.
const FAMILY: &str = r#"
    exec 3>lifeline
    trap '' TERM HUP INT
    sh -c 'echo $$ >&3; while :; do sleep 1000; done' &
    setsid sh -c 'echo $$ >&3; while :; do sleep 1000; done' &
    echo $$ >&3
    while :; do sleep 1000; done
"#;

async fn start_family(folder: &Folder, lifeline: &mut Lifeline) -> [i32; 3] {
    folder.start(FAMILY).await;

    [
        lifeline.pid().await,
        lifeline.pid().await,
        lifeline.pid().await,
    ]
}

#[tokio::test]
async fn stopping_ends_everything_the_process_started() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    start_family(&folder, &mut lifeline).await;
    let mut client = folder.attach(0).await;

    client.sender.stop(NO_GRACE).await.unwrap();

    lifeline.everyone_is_gone().await;
    let (_, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(KILLED, Cause::Stop));
}

#[tokio::test]
async fn a_process_can_finish_within_the_grace_it_is_given() {
    let folder = Folder::new();
    folder
        .start("trap 'echo bye; exit 4' TERM; echo ready; while :; do sleep 0.01; done")
        .await;
    let mut client = folder.attach(0).await;
    assert_eq!(next_output(&mut client).await, b"ready");

    client.sender.stop(Duration::MAX).await.unwrap();

    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(outputs(&entries), [b"bye"]);
    assert_eq!(end, ended(Exit::Code(4), Cause::Stop));
}

#[tokio::test]
async fn a_process_that_ignores_the_stop_is_killed_after_the_grace() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    start_family(&folder, &mut lifeline).await;
    let mut client = folder.attach(0).await;

    client.sender.stop(Duration::from_millis(50)).await.unwrap();

    lifeline.everyone_is_gone().await;
    let (_, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(KILLED, Cause::Stop));
}

#[tokio::test]
async fn what_a_process_leaves_running_ends_with_it() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    folder
        .start("exec 3>lifeline; echo started >&3; setsid sleep 1000 & exit 0")
        .await;

    assert_eq!(lifeline.line().await, "started");
    lifeline.everyone_is_gone().await;
}

#[tokio::test]
async fn killing_the_keeper_ends_everything_and_keeps_the_journal() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    start_family(&folder, &mut lifeline).await;
    let [_, holder] = folder.guard_and_holder();

    signal("KILL", holder);

    lifeline.everyone_is_gone().await;
    let mut client = folder.attach(0).await;
    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(entries[0].kind, EntryKind::Started);
    assert!(
        client.last > 1_000_000,
        "a number the client saw could be used again"
    );
    assert_eq!(
        end,
        Ended {
            exit: None,
            cause: Cause::KeeperLost
        }
    );
}

#[tokio::test]
async fn killing_the_guard_ends_everything_and_says_so() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    start_family(&folder, &mut lifeline).await;
    let mut client = folder.attach(0).await;
    let [guard, _] = folder.guard_and_holder();

    signal("KILL", guard);

    lifeline.everyone_is_gone().await;
    let (_, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(KILLED, Cause::KeeperStopped));
}

#[tokio::test]
async fn a_keeper_told_to_stop_frees_the_folder_without_waiting_for_a_client() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let [_, holder] = folder.guard_and_holder();

    signal("TERM", holder);

    let mut launch = folder.launch("exec cat");
    launch.wait_for_previous = Duration::from_secs(30);
    keeper().start(launch).await.unwrap();
    let mut client = folder.attach(1).await;
    let end = next(&mut client).await.kind;
    let expected = ended(Exit::Signal(9), Cause::KeeperStopped);
    assert_eq!(end, EntryKind::Ended(expected));
}

#[tokio::test]
async fn killing_both_parts_leaves_nothing_once_the_folder_is_used_again() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    let family = start_family(&folder, &mut lifeline).await;
    let [guard, holder] = folder.guard_and_holder();
    signal("STOP", guard);
    signal("KILL", holder);
    signal("KILL", guard);

    let mut launch = folder.launch("echo alone; exec cat");
    launch.wait_for_previous = STUCK;
    keeper().start(launch).await.unwrap();

    assert!(family.into_iter().all(is_gone));
    let mut client = folder.attach(0).await;
    assert_eq!(next_output(&mut client).await, b"alone");
}

/// A keeper that can write only so many blocks of 512 bytes to any one file.
fn keeper_with_room_for(blocks: u32) -> Keeper {
    let limited = format!(r#"trap '' XFSZ; ulimit -S -f {blocks}; exec "$0" "$@""#);
    let program = env!("CARGO_BIN_EXE_runtime_keeper");

    Keeper::with_command(["/bin/sh", "-c", &limited, program].map(OsString::from))
}

fn keeper_on_a_full_disk() -> Keeper {
    keeper_with_room_for(64)
}

#[tokio::test]
async fn an_end_that_did_not_fit_is_recorded_once_there_is_room() {
    let folder = Folder::new();
    let script = "yes noise | head -n 10000 >&2; exit 3";
    keeper_on_a_full_disk()
        .start(folder.launch(script))
        .await
        .unwrap();
    let mut client = folder.attach(0).await;
    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(end.exit, Some(Exit::Code(3)));
    assert!(matches!(end.cause, Cause::Journal { .. }));
    let last = entries.last().unwrap().number + 1;

    let [_, holder] = folder.guard_and_holder();
    let more_room = std::process::Command::new("prlimit")
        .args(["--fsize=unlimited", "--pid", &holder.to_string()])
        .status();
    assert!(more_room.unwrap().success());
    client.sender.saved(last).await.unwrap();
    while in_time(client.receiver.next()).await.is_ok() {}

    let mut client = folder.attach(last - 1).await;
    assert_eq!(client.last, last);
    assert_eq!(next(&mut client).await.kind, EntryKind::Ended(end));
}

#[tokio::test]
async fn what_a_lost_keeper_left_can_be_read_on_a_full_disk() {
    let folder = Folder::new();
    folder.start("echo kept; exec cat").await;
    let mut client = folder.attach(0).await;
    assert_eq!(next_output(&mut client).await, b"kept");
    let [guard, holder] = folder.guard_and_holder();
    signal("KILL", holder);
    signal("KILL", guard);
    while in_time(client.receiver.next()).await.is_ok() {}

    let full = keeper_with_room_for(0);
    let mut client = full.attach(&folder.keeper(), 0).await.unwrap();

    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(outputs(&entries), [b"kept"]);
    assert_eq!(end.cause, Cause::KeeperLost);
}

#[tokio::test]
async fn a_stop_is_named_as_such_when_the_process_had_closed_its_input() {
    let folder = Folder::new();
    folder
        .start("trap 'exit 4' TERM; exec 0<&-; echo closed; while :; do sleep 0.01; done")
        .await;
    let mut client = folder.attach(0).await;
    assert_eq!(next_output(&mut client).await, b"closed");

    client.sender.send(1, b"hello").await.unwrap();
    wait_for(&mut client, &EntryKind::Input { number: 1 }).await;
    client.sender.stop(FAR_AWAY).await.unwrap();

    let (_, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(Exit::Code(4), Cause::Stop));
}

#[tokio::test]
async fn a_full_disk_stops_the_process_and_says_why() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    let script = "exec 3>lifeline; echo $$ >&3; yes 0123456789; exec sleep 1000";
    keeper_on_a_full_disk()
        .start(folder.launch(script))
        .await
        .unwrap();
    lifeline.pid().await;
    lifeline.everyone_is_gone().await;

    let mut client = folder.attach(0).await;
    let (entries, end, _) = until_end(&mut client).await;

    let Cause::Journal { error } = &end.cause else {
        panic!("{end:?}");
    };
    assert!(error.contains("File too large"), "{error}");
    let numbers: Vec<u64> = entries.iter().map(|entry| entry.number).collect();
    assert_eq!(numbers, (1..=numbers.len() as u64).collect::<Vec<_>>());
}

#[tokio::test]
async fn a_line_that_cannot_be_recorded_never_reaches_the_process() {
    let folder = Folder::new();
    keeper_on_a_full_disk()
        .start(folder.launch("read line; echo reached"))
        .await
        .unwrap();
    let mut client = folder.attach(0).await;

    client.sender.send(1, &[b'x'; 100_000]).await.unwrap();

    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(entries.len(), 1);
    assert!(matches!(end.cause, Cause::Journal { .. }));
    assert_eq!(folder.attach(0).await.last_input, 0);
}

fn at(pause: Duration, stop: Duration) -> Option<Deadline> {
    let now = Moment::now();

    Some(Deadline {
        pause_at: now + pause,
        stop_at: now + stop,
    })
}

#[tokio::test]
async fn a_process_is_paused_with_all_it_started_and_resumed_in_time() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    let mut launch = folder.launch(FAMILY);
    launch.deadline = at(FAR_AWAY, FAR_AWAY);
    keeper().start(launch).await.unwrap();
    let family = [
        lifeline.pid().await,
        lifeline.pid().await,
        lifeline.pid().await,
    ];
    let mut client = folder.attach(0).await;

    client
        .sender
        .set_deadline(at(NO_GRACE, FAR_AWAY))
        .await
        .unwrap();
    wait_for(&mut client, &EntryKind::Paused).await;
    assert_eq!(family.map(state), [Some('T'); 3]);

    client
        .sender
        .set_deadline(at(FAR_AWAY, FAR_AWAY))
        .await
        .unwrap();
    wait_for(&mut client, &EntryKind::Resumed).await;
    assert!(!family.map(state).contains(&Some('T')));
}

#[tokio::test]
async fn a_process_nobody_tells_to_carry_on_is_paused_and_then_stopped() {
    let folder = Folder::new();
    let mut lifeline = Lifeline::new(&folder);
    start_family(&folder, &mut lifeline).await;
    let mut client = folder.attach(0).await;
    let deadline = at(Duration::from_millis(100), Duration::from_millis(400));

    client.sender.set_deadline(deadline).await.unwrap();

    lifeline.everyone_is_gone().await;
    assert!(Moment::now() >= deadline.unwrap().stop_at);
    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(entries.last().unwrap().kind, EntryKind::Paused);
    assert_eq!(end, ended(KILLED, Cause::Deadline));
}

#[tokio::test]
async fn a_process_told_without_a_deadline_is_resumed_for_good() {
    let folder = Folder::new();
    let mut launch = folder.launch("exec cat");
    launch.deadline = at(FAR_AWAY, FAR_AWAY);
    keeper().start(launch).await.unwrap();
    let mut client = folder.attach(0).await;
    let paused = at(NO_GRACE, FAR_AWAY);
    client.sender.set_deadline(paused).await.unwrap();
    wait_for(&mut client, &EntryKind::Paused).await;

    client.sender.set_deadline(None).await.unwrap();
    client.sender.send(1, b"awake").await.unwrap();

    assert_eq!(next_output(&mut client).await, b"awake");
}

#[tokio::test]
async fn a_process_does_not_start_after_its_deadline() {
    let folder = Folder::new();
    let mut launch = folder.launch("touch ran");
    launch.deadline = at(NO_GRACE, FAR_AWAY);

    let started = keeper().start(launch).await;

    let Err(StartError::Refused(StartFailure::Process { error })) = started else {
        panic!("{started:?}");
    };
    assert!(error.contains("deadline"), "{error}");
    assert!(!folder.file("ran").exists());
}

#[tokio::test]
async fn a_line_longer_than_allowed_stops_the_process() {
    let folder = Folder::new();
    folder
        .start("head -c 268435457 /dev/zero; echo; exec sleep 1000")
        .await;
    let mut client = folder.attach(0).await;

    let (entries, end, _) = until_end(&mut client).await;

    assert_eq!(entries.len(), 1);
    assert_eq!(end, ended(KILLED, Cause::LineTooLong));
}

#[tokio::test]
async fn a_process_that_closed_its_input_ends_when_it_is_sent_a_line() {
    let folder = Folder::new();
    folder
        .start("exec 0<&-; echo closed; exec sleep 1000")
        .await;
    let mut client = folder.attach(0).await;
    assert_eq!(next_output(&mut client).await, b"closed");

    client.sender.send(1, b"hello").await.unwrap();

    let (_, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(KILLED, Cause::Itself));
}

#[tokio::test]
async fn a_line_sent_after_the_end_keeps_its_number_free() {
    let folder = Folder::new();
    folder.start("exit 0").await;
    let mut client = folder.attach(0).await;
    until_end(&mut client).await;

    client.sender.send(1, b"too late").await.unwrap();
    drop(client);

    let mut client = folder.attach(0).await;
    assert_eq!(client.last_input, 0);
    let (entries, _, _) = until_end(&mut client).await;
    assert_eq!(entries.len(), 1);
}

#[tokio::test]
async fn two_clients_can_recover_a_folder_at_once() {
    let folder = Folder::new();
    folder.start("exec cat").await;
    let [guard, holder] = folder.guard_and_holder();
    signal("KILL", holder);
    signal("KILL", guard);

    let (one, other) = tokio::join!(
        async { keeper().attach(&folder.keeper(), 0).await },
        async { keeper().attach(&folder.keeper(), 0).await },
    );

    assert!(one.is_ok(), "{one:?}");
    assert!(other.is_ok(), "{other:?}");
}

#[tokio::test]
async fn a_folder_with_a_very_long_path_works() {
    let folder = Folder::new();
    let long = folder.file(&"willow".repeat(30));
    let mut launch = folder.launch("exec true");
    launch.folder = long.clone();
    keeper().start(launch).await.unwrap();

    let mut client = keeper().attach(&long, 0).await.unwrap();
    let (entries, end, _) = until_end(&mut client).await;
    assert_eq!(end, ended(Exit::Code(0), Cause::Itself));
    let last = entries.last().unwrap().number + 1;
    client.sender.saved(last).await.unwrap();
    while in_time(client.receiver.next()).await.is_ok() {}
}

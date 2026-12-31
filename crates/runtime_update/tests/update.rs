#![allow(clippy::unwrap_used)]

use std::{
    env,
    ffi::OsStr,
    fs::{self, Permissions},
    io::{BufRead, BufReader, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use runtime_protocol::{
    updates::{Installed, UpdateState},
    version::DEVELOPMENT,
};
use runtime_update::{Error, Installation, finish};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

const PROGRAM: &str = "runtime_server";
const ARBITER: &str = "runtime_arbiter";

/// How a stand-in program behaves when the service starts it.
#[derive(Clone, Copy, PartialEq)]
enum Starts {
    AndSaysSo,
    AndIsSilent,
    /// And makes sure that nothing can be saved about it.
    AndIsSilentOnAFullDisk,
}

/// An installation with version 1.0.0, a server of releases, and a stand-in for
/// `systemctl` that starts `current` once.
struct Machine {
    folder: TempDir,
    releases: String,
}

impl Machine {
    fn new() -> Self {
        let folder = TempDir::new().unwrap();
        let released = folder.path().join("releases");
        fs::create_dir_all(&released).unwrap();
        let machine = Self {
            releases: serve(released),
            folder,
        };
        machine.write_version(&machine.version("1.0.0"), "1.0.0", Starts::AndSaysSo);
        symlink("versions/1.0.0", machine.root().join("current")).unwrap();
        let systemctl = format!(
            "#!/bin/sh\necho \"$@\" >> '{log}'\n[ \"$3\" != restart ] || '{root}/current/bin/{PROGRAM}'\n",
            log = machine.folder.path().join("systemctl.log").display(),
            root = machine.root().display(),
        );
        write_program(&machine.folder.path().join("bin/systemctl"), &systemctl);
        machine
    }

    fn root(&self) -> PathBuf {
        self.folder.path().join("mycelium-runtime")
    }

    fn version(&self, version: &str) -> PathBuf {
        self.root().join("versions").join(version)
    }

    fn installation(&self) -> Installation {
        let program = self.root().join("current/bin").join(PROGRAM);
        Installation::of(&program, &self.releases, "1.0.0")
    }

    /// The program is a script. For what only the library can do, it runs one
    /// of the ignored tests below.
    fn write_version(&self, folder: &Path, version: &str, starts: Starts) {
        let tests = env::current_exe().unwrap();
        let start = match starts {
            Starts::AndSaysSo => format!(
                "STAND_IN_PROGRAM=\"$0\" exec '{}' --ignored --exact a_version_that_starts",
                tests.display()
            ),
            Starts::AndIsSilent => "exit 0".to_owned(),
            Starts::AndIsSilentOnAFullDisk => format!(
                "rm '{last}' && mkdir -p '{last}/in_the_way'",
                last = self.root().join("update.json").display()
            ),
        };
        let program = format!(
            "#!/bin/sh\ncase \"$1\" in\n\
             --version) echo '{PROGRAM} {version}' ;;\n\
             finish_update) shift; PATH='{bin}':$PATH HELPER_ARGUMENTS=\"$(printf '%s\\n' \"$@\")\" \
             exec '{tests}' --ignored --exact the_helper ;;\n\
             *) {start} ;;\nesac\n",
            bin = self.folder.path().join("bin").display(),
            tests = tests.display(),
        );
        write_program(&folder.join("bin").join(PROGRAM), &program);
        let arbiter = format!("#!/bin/sh\necho '{ARBITER} {version}'\n");
        write_program(&folder.join("bin").join(ARBITER), &arbiter);
        let share = folder.join("share/mycelium-runtime");
        fs::create_dir_all(&share).unwrap();
        fs::write(share.join("portable"), "").unwrap();
    }

    fn publish(&self, version: &str, starts: Starts) {
        self.publish_with(version, starts, "[]");
    }

    fn publish_with(&self, version: &str, starts: Starts, tools: &str) {
        let built = self.folder.path().join("built");
        let _ = fs::remove_dir_all(&built);
        let folder = built.join(format!("mycelium-runtime-{version}"));
        self.write_version(&folder, version, starts);
        fs::write(folder.join("share/mycelium-runtime/tools.json"), tools).unwrap();
        let archive = self.archive(version);
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        run(Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(&built)
            .arg(format!("mycelium-runtime-{version}")));
        fs::write(
            archive.with_added_extension("sha256"),
            format!("{}  the archive\n", sha256(&archive)),
        )
        .unwrap();
        self.publish_file("latest/download/latest", format!("{version}\n"));
    }

    fn publish_file(&self, path: &str, contents: impl AsRef<[u8]>) -> PathBuf {
        let path = self.folder.path().join("releases").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        path
    }

    fn archive(&self, version: &str) -> PathBuf {
        let name = format!("mycelium-runtime-{version}-portable-x86_64-linux.tar.xz");
        let release = self.folder.path().join("releases/download");
        release.join(format!("v{version}")).join(name)
    }

    async fn update(&self, version: &str) -> UpdateState {
        let installation = self.installation();
        let prepared = installation.prepare(version).await.unwrap();
        installation.switch(prepared).unwrap();
        self.ended().await
    }

    /// The helper holds the lock until it ends, after it has saved the state.
    async fn ended(&self) -> UpdateState {
        let lock = fs::File::open(self.root().join("update.lock")).unwrap();
        let ended = async {
            while lock.try_lock_shared().is_err() {
                sleep(Duration::from_millis(20)).await;
            }
        };
        timeout(Duration::from_secs(60), ended).await.unwrap();
        lock.unlock().unwrap();
        self.installation().state()
    }

    fn current(&self) -> String {
        let link = fs::read_link(self.root().join("current")).unwrap();
        link.file_name().unwrap().to_str().unwrap().to_owned()
    }

    fn versions(&self) -> Vec<String> {
        let versions = fs::read_dir(self.root().join("versions")).unwrap();
        let names = versions.map(|it| it.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }

    fn restarts(&self) -> usize {
        let log = fs::read_to_string(self.folder.path().join("systemctl.log"));
        let restart = "--user --no-block restart mycelium-runtime.service";
        let log = log.unwrap_or_default();
        log.lines().filter(|line| *line == restart).count()
    }
}

fn write_program(path: &Path, script: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, script).unwrap();
    fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
}

fn run(command: &mut Command) -> String {
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn sha256(file: &Path) -> String {
    let said = run(Command::new("sha256sum").arg(file));
    said.split_whitespace().next().unwrap().to_owned()
}

/// Serves the files of `folder` until the test ends.
fn serve(folder: PathBuf) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for connection in listener.incoming() {
            let _ = answer(connection.unwrap(), &folder);
        }
    });
    address
}

fn answer(mut connection: TcpStream, folder: &Path) -> std::io::Result<()> {
    let mut lines = BufReader::new(connection.try_clone()?).lines();
    let asked = lines.next().unwrap_or(Ok(String::new()))?;
    while lines
        .next()
        .transpose()?
        .is_some_and(|line| !line.is_empty())
    {}

    let path = asked.split(' ').nth(1).unwrap_or_default();
    let (status, body) = match fs::read(folder.join(path.trim_start_matches('/'))) {
        Ok(body) => ("200 OK", body),
        Err(_) => ("404 Not Found", Vec::new()),
    };
    let length = body.len();
    write!(
        connection,
        "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
    )?;
    connection.write_all(&body)
}

fn failure(state: UpdateState) -> (String, String) {
    match state {
        UpdateState::Failed { version, reason } => (version, reason),
        state => panic!("not failed: {state:?}"),
    }
}

/// Not a test. The program of the old version runs it as the helper.
#[test]
#[ignore = "started by the stand-in program"]
fn the_helper() {
    let Ok(arguments) = env::var("HELPER_ARGUMENTS") else {
        return;
    };
    let root = arguments.lines().next().unwrap().to_owned();
    let waits_in_vain = Path::new(&root).join("nobody_answers").exists();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(waits_in_vain)
        .build()
        .unwrap();
    let arguments = arguments.lines().map(Into::into);
    let finished = runtime.block_on(finish(arguments));
    if let Err(error) = finished {
        println!("The helper could not finish: {error}");
    }
}

/// Not a test. A version that works runs it when its service starts.
#[test]
#[ignore = "started by the stand-in program"]
fn a_version_that_starts() {
    let Ok(program) = env::var("STAND_IN_PROGRAM") else {
        return;
    };
    Installation::of(Path::new(&program), "", "1.0.0")
        .started()
        .unwrap();
}

#[tokio::test]
async fn a_newer_version_replaces_the_old_one_which_stays_beside_it() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    let installation = machine.installation();
    assert_eq!(installation.installed(), Installed::Download);
    assert_eq!(installation.newest().await.unwrap(), "1.1.0");

    let state = machine.update("1.1.0").await;

    assert_eq!(state, UpdateState::Idle);
    assert_eq!(machine.current(), "1.1.0");
    assert_eq!(machine.versions(), ["1.0.0", "1.1.0"]);
    assert_eq!(machine.restarts(), 1);
    assert!(!machine.root().join("unfinished").exists());
}

#[tokio::test]
async fn a_wrong_checksum_is_refused_and_changes_nothing() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    let mut archive = fs::OpenOptions::new()
        .append(true)
        .open(machine.archive("1.1.0"))
        .unwrap();
    archive.write_all(b"more").unwrap();

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(matches!(refused, Err(Error::Checksum(_))), "{refused:?}");
    assert_eq!(machine.versions(), ["1.0.0"]);
    assert_eq!(machine.current(), "1.0.0");
    assert_eq!(machine.restarts(), 0);
    let (version, reason) = failure(machine.installation().state());
    assert_eq!(version, "1.1.0");
    assert!(reason.contains("checksum"), "{reason}");
}

#[tokio::test]
async fn a_version_that_does_not_run_here_is_refused_before_the_restart() {
    let machine = Machine::new();
    machine.publish("1.2.0", Starts::AndSaysSo);
    let other = machine.archive("1.1.0");
    fs::create_dir_all(other.parent().unwrap()).unwrap();
    for ending in ["", ".sha256"] {
        let named = |archive: PathBuf| {
            let mut path = archive.into_os_string();
            path.push(ending);
            path
        };
        fs::copy(named(machine.archive("1.2.0")), named(other.clone())).unwrap();
    }

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(
        matches!(refused, Err(Error::DoesNotRun { .. })),
        "{refused:?}"
    );
    assert_eq!(machine.versions(), ["1.0.0"]);
    let (_, reason) = failure(machine.installation().state());
    assert!(
        reason.contains("it says it is runtime_server 1.2.0"),
        "{reason}"
    );
}

#[tokio::test]
async fn a_version_that_does_not_answer_goes_back_and_works_when_asked_again() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndIsSilent);
    let nobody_answers = machine.root().join("nobody_answers");
    fs::write(&nobody_answers, "").unwrap();

    let (version, reason) = failure(machine.update("1.1.0").await);

    assert_eq!(version, "1.1.0");
    assert_eq!(reason, "1.1.0 did not start within 60 seconds");
    assert_eq!(machine.current(), "1.0.0");
    assert_eq!(machine.restarts(), 2);
    let started = fs::read_to_string(machine.root().join("started").join(PROGRAM));
    assert_eq!(started.unwrap(), "1.0.0");

    fs::remove_file(nobody_answers).unwrap();
    machine.publish("1.1.0", Starts::AndSaysSo);
    assert_eq!(machine.update("1.1.0").await, UpdateState::Idle);
    assert_eq!(machine.current(), "1.1.0");
}

#[tokio::test]
async fn two_updates_at_once_do_not_mix() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    machine.publish("1.2.0", Starts::AndSaysSo);
    let installation = machine.installation();

    let first = installation.prepare("1.1.0");
    let running = UpdateState::Updating {
        to: "1.1.0".to_owned(),
    };
    assert_eq!(installation.state(), running);
    let second = machine.installation().prepare("1.2.0").await;

    assert!(matches!(second, Err(Error::Busy)), "{second:?}");
    let first = first.await.unwrap();
    assert_eq!(installation.state(), running);
    installation.switch(first).unwrap();
    assert_eq!(machine.ended().await, UpdateState::Idle);
    assert_eq!(machine.current(), "1.1.0");
    assert_eq!(machine.versions(), ["1.0.0", "1.1.0"]);
}

#[tokio::test]
async fn an_installation_through_nix_never_changes_itself() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    let marker = machine
        .version("1.0.0")
        .join("share/mycelium-runtime/portable");
    fs::remove_file(marker).unwrap();
    let installation = machine.installation();

    let refused = installation.prepare("1.1.0").await;

    assert_eq!(installation.installed(), Installed::Nix);
    assert_eq!(installation.newest().await.unwrap(), "1.1.0");
    assert!(matches!(refused, Err(Error::Nix)), "{refused:?}");
    installation.started().unwrap();
    assert_eq!(installation.state(), UpdateState::Idle);
    let mut left: Vec<_> = fs::read_dir(machine.root())
        .unwrap()
        .map(|it| it.unwrap().file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["current", "versions"].map(OsStr::new));
}

#[tokio::test]
async fn a_development_build_does_not_update() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    let program = machine.root().join("current/bin").join(PROGRAM);
    let installation = Installation::of(&program, &machine.releases, DEVELOPMENT);

    let refused = installation.prepare("1.1.0").await;

    assert!(matches!(refused, Err(Error::NotNewer(_))), "{refused:?}");
    assert_eq!(installation.state(), UpdateState::Idle);
    assert_eq!(machine.versions(), ["1.0.0"]);
}

#[tokio::test]
async fn a_download_that_cannot_be_fetched_does_not_count_against_the_version() {
    let machine = Machine::new();

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(
        matches!(refused, Err(Error::Download { .. })),
        "{refused:?}"
    );
    assert_eq!(machine.installation().state(), UpdateState::Idle);
    assert_eq!(machine.versions(), ["1.0.0"]);
}

#[tokio::test]
async fn an_older_version_is_refused() {
    let machine = Machine::new();
    for version in ["0.9.0", "1.0.0", "latest"] {
        let refused = machine.installation().prepare(version).await;
        assert!(matches!(refused, Err(Error::NotNewer(_))), "{refused:?}");
    }

    assert_eq!(machine.installation().state(), UpdateState::Idle);
}

#[tokio::test]
async fn an_old_version_goes_once_nothing_uses_it() {
    let machine = Machine::new();
    let agent = machine.version("1.0.0").join("tools/agent");
    write_program(&agent, "#!/bin/sh\necho on\nread stop\n");
    let mut agent: Child = Command::new("sh")
        .arg(agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut output = BufReader::new(agent.stdout.take().unwrap());
    output.read_line(&mut said).unwrap();
    for version in ["1.1.0", "1.2.0"] {
        machine.publish(version, Starts::AndSaysSo);
        machine.update(version).await;
    }

    assert_eq!(machine.versions(), ["1.0.0", "1.1.0", "1.2.0"]);

    drop(agent.stdin.take());
    agent.wait().unwrap();
    machine.publish("1.3.0", Starts::AndSaysSo);
    machine.update("1.3.0").await;

    assert_eq!(machine.versions(), ["1.2.0", "1.3.0"]);
}

#[tokio::test]
async fn a_failed_version_that_still_runs_an_agent_is_tried_again_as_it_is() {
    let machine = Machine::new();
    let nobody_answers = machine.root().join("nobody_answers");
    fs::write(&nobody_answers, "").unwrap();
    machine.publish("1.1.0", Starts::AndIsSilent);
    failure(machine.update("1.1.0").await);
    let agent = machine.version("1.1.0").join("tools/agent");
    write_program(&agent, "#!/bin/sh\necho on\nread stop\n");
    let mut running = Command::new("sh")
        .arg(&agent)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut output = BufReader::new(running.stdout.take().unwrap());
    output.read_line(&mut said).unwrap();

    machine.installation().prepare("1.1.0").await.unwrap();

    assert!(agent.exists());
    drop(running.stdin.take());
    running.wait().unwrap();
}

#[tokio::test]
async fn a_failure_that_cannot_be_saved_still_goes_back() {
    let machine = Machine::new();
    fs::write(machine.root().join("nobody_answers"), "").unwrap();
    machine.publish("1.1.0", Starts::AndIsSilentOnAFullDisk);

    machine.update("1.1.0").await;

    assert_eq!(machine.current(), "1.0.0");
    assert_eq!(machine.restarts(), 2);
}

#[tokio::test]
async fn tools_are_checked_unpacked_and_shared_with_the_next_version() {
    let machine = Machine::new();
    let plain = machine.publish_file("tools/plain", "#!/bin/sh\necho the tool runs\n");
    let mut packed = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    packed.write_all(b"packed").unwrap();
    let packed = machine.publish_file("tools/packed.bz2", packed.finish().unwrap());
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("inner/zipped", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"zipped").unwrap();
    let zip = machine.publish_file("tools/zip.zip", zip.finish().unwrap().into_inner());
    let outer = machine.publish_file("tar/package/tarred", "tarred");
    let tar = machine.folder.path().join("releases/tools/tar.tgz");
    let outer = outer.parent().unwrap().parent().unwrap();
    run(Command::new("tar")
        .arg("-czf")
        .arg(&tar)
        .arg("-C")
        .arg(outer)
        .arg("package"));
    let download = |file: &Path, more: serde_json::Value| {
        let name = file.file_name().unwrap().to_str().unwrap();
        let mut download = serde_json::json!({
            "address": format!("{}/tools/{name}", machine.releases),
            "sha256": sha256(file),
        });
        let fields = download.as_object_mut().unwrap();
        fields.extend(more.as_object().unwrap().clone());
        download
    };
    let tools = serde_json::json!([
        { "name": "one", "version": "1", "downloads": [
            download(&plain, serde_json::json!({ "form": "file", "to": "bin/plain" })),
            download(&packed, serde_json::json!({ "form": "bzip2", "to": "bin/packed" })),
        ] },
        { "name": "two", "version": "1", "downloads": [
            download(&zip, serde_json::json!({ "form": "zip" })),
            download(&tar, serde_json::json!({ "form": "tar", "to": "deep/er", "strip": 1 })),
        ] },
    ]);
    machine.publish_with("1.1.0", Starts::AndSaysSo, &tools.to_string());
    machine.update("1.1.0").await;

    let tool = |version: &str, path: &str| machine.version(version).join("tools").join(path);
    for (path, contents) in [
        ("one/bin/packed", "packed"),
        ("two/inner/zipped", "zipped"),
        ("two/deep/er/tarred", "tarred"),
    ] {
        assert_eq!(fs::read_to_string(tool("1.1.0", path)).unwrap(), contents);
    }
    let mode = fs::metadata(tool("1.1.0", "one/bin/packed"))
        .unwrap()
        .mode();
    assert_eq!(mode & 0o777, 0o755);

    fs::remove_dir_all(machine.folder.path().join("releases/tools")).unwrap();
    for version in ["1.2.0", "1.3.0"] {
        machine.publish_with(version, Starts::AndSaysSo, &tools.to_string());
        machine.update(version).await;
    }

    let file = |version| {
        fs::metadata(tool(version, "two/inner/zipped"))
            .unwrap()
            .ino()
    };
    assert_eq!(file("1.3.0"), file("1.2.0"));
    assert_eq!(machine.versions(), ["1.2.0", "1.3.0"]);
    let said = run(&mut Command::new(tool("1.3.0", "one/bin/plain")));
    assert_eq!(said, "the tool runs\n");
}

#[tokio::test]
async fn an_arbiter_updates_without_the_tools_that_only_agents_need() {
    let machine = Machine::new();
    let tools = serde_json::json!([{ "name": "one", "version": "1", "downloads": [{
        "address": format!("{}/tools/missing", machine.releases),
        "sha256": "00",
        "form": "file",
        "to": "plain",
    }] }]);
    machine.publish_with("1.1.0", Starts::AndSaysSo, &tools.to_string());
    let arbiter = machine.root().join("current/bin").join(ARBITER);
    let arbiter = Installation::of(&arbiter, &machine.releases, "1.0.0");

    let for_server = machine.installation().prepare("1.1.0").await;
    let for_arbiter = arbiter.prepare("1.1.0").await;

    assert!(
        matches!(for_server, Err(Error::Download { .. })),
        "{for_server:?}"
    );
    assert!(for_arbiter.is_ok(), "{for_arbiter:?}");
    assert!(!machine.version("1.1.0").join("tools/one").exists());
}

#[tokio::test]
async fn a_damaged_tool_is_downloaded_again() {
    let machine = Machine::new();
    let tool = machine.publish_file("tools/plain", "whole");
    let tools = serde_json::json!([{ "name": "one", "version": "1", "downloads": [{
        "address": format!("{}/tools/plain", machine.releases),
        "sha256": sha256(&tool),
        "form": "file",
        "to": "plain",
    }] }]);
    let installed = |version: &str| machine.version(version).join("tools/one/plain");
    let read = |version: &str| fs::read_to_string(installed(version)).unwrap();
    machine.publish_with("1.1.0", Starts::AndSaysSo, &tools.to_string());
    machine.update("1.1.0").await;
    fs::write(installed("1.1.0"), "damaged").unwrap();
    machine.publish_with("1.2.0", Starts::AndSaysSo, &tools.to_string());

    machine.update("1.2.0").await;

    assert_eq!(read("1.2.0"), "whole");

    fs::remove_file(installed("1.2.0")).unwrap();
    machine.installation().fetch_tools().await.unwrap();

    assert_eq!(read("1.2.0"), "whole");
}

#[tokio::test]
async fn a_lost_download_leaves_an_earlier_failure_as_it_was() {
    let machine = Machine::new();
    fs::write(machine.root().join("nobody_answers"), "").unwrap();
    machine.publish("1.1.0", Starts::AndIsSilent);
    let failed = machine.update("1.1.0").await;
    fs::remove_file(machine.archive("1.1.0")).unwrap();

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(
        matches!(refused, Err(Error::Download { .. })),
        "{refused:?}"
    );
    assert_eq!(machine.installation().state(), failed);
    failure(failed);
}

#[tokio::test]
async fn an_installer_that_holds_the_lock_is_not_taken_for_an_update() {
    let machine = Machine::new();
    machine.publish("1.1.0", Starts::AndSaysSo);
    let installer = fs::File::create(machine.root().join("update.lock")).unwrap();
    installer.lock().unwrap();

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(matches!(refused, Err(Error::Busy)), "{refused:?}");
    assert_eq!(machine.installation().state(), UpdateState::Idle);
}

#[tokio::test]
async fn a_tool_with_a_wrong_checksum_is_refused() {
    let machine = Machine::new();
    machine.publish_file("tools/plain", "plain");
    let tools = serde_json::json!([{ "name": "one", "version": "1", "downloads": [{
        "address": format!("{}/tools/plain", machine.releases),
        "sha256": "00",
        "form": "file",
        "to": "plain",
    }] }]);
    machine.publish_with("1.1.0", Starts::AndSaysSo, &tools.to_string());

    let refused = machine.installation().prepare("1.1.0").await;

    assert!(matches!(refused, Err(Error::Checksum(_))), "{refused:?}");
    assert_eq!(machine.versions(), ["1.0.0"]);
}

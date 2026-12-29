#![allow(dead_code)]

use std::{
    fs::{self, Permissions},
    io::{BufRead, BufReader, Read, Write},
    net::{IpAddr, TcpListener, UdpSocket},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
};

use rustix::process::Signal;
use serde_json::{Value, json};
use tempfile::TempDir;

pub const ISOLATED: &str = include_str!("../isolated.json");

/// One chat with a folder of its own, a secret beside it, and somebody who
/// answers questions.
pub struct Chat {
    pub root: TempDir,
    pub settings: Value,
    pub questions: Arc<Mutex<Vec<Value>>>,
    _private: TempDir,
    _alone: Option<MutexGuard<'static, ()>>,
}

/// A chat that sees the whole machine lists what is beside its hidden folder,
/// and must not start while another test's folder there goes away.
static WHOLE_MACHINE: Mutex<()> = Mutex::new(());

impl Chat {
    pub fn new(policy: &Value) -> Self {
        Self::answering(policy, r#"{"allow":false}"#)
    }

    /// A chat where every question gets `answer`.
    pub fn answering(policy: &Value, answer: &'static str) -> Self {
        let folder_only = policy["files"] == "folder_only";
        let alone =
            (!folder_only).then(|| WHOLE_MACHINE.lock().unwrap_or_else(PoisonError::into_inner));
        let place = if folder_only { "/tmp" } else { "/var/tmp" };
        let root = tempfile::tempdir_in(place).unwrap();
        for folder in ["chat", "outside", "server"] {
            fs::create_dir(root.path().join(folder)).unwrap();
        }

        fs::write(root.path().join("chat/inside.txt"), "inside").unwrap();
        fs::write(root.path().join("outside/secret.txt"), "made-up secret").unwrap();
        let approvals = root.path().join("server/approvals");
        let listener = UnixListener::bind(&approvals).unwrap();
        let questions = Arc::new(Mutex::new(Vec::new()));
        let asked = Arc::clone(&questions);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                asked
                    .lock()
                    .unwrap()
                    .push(serde_json::from_str(&line).unwrap());
                writeln!(stream, "{answer}").unwrap();
            }
        });
        let private_place = match std::env::var_os("XDG_RUNTIME_DIR") {
            Some(in_memory) if folder_only => in_memory,
            _ => place.into(),
        };
        let private = tempfile::tempdir_in(private_place).unwrap();
        let settings = json!({
            "nono": nono(),
            "folder": root.path().join("chat"),
            "private_folder": private.path().join("chat-1"),
            "hidden_folders": [root.path().join("server"), private.path()],
            "approvals": approvals,
            "harness": {},
            "policy": policy,
        });

        Self {
            root,
            settings,
            questions,
            _private: private,
            _alone: alone,
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    pub fn command(&self, program: &str, arguments: &[&str]) -> Command {
        let settings = self.path("server/settings.json");
        fs::write(&settings, self.settings.to_string()).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"));
        command
            .arg("run")
            .arg(settings)
            .args(["--", program])
            .args(arguments)
            .env_clear()
            .envs(std::env::vars_os().filter(|(name, _)| {
                ["PATH", "HOME", "USER", "LANG", "XDG_RUNTIME_DIR"]
                    .iter()
                    .any(|kept| name == kept)
            }))
            .stdin(Stdio::null());

        command
    }

    pub fn run(&self, program: &str, arguments: &[&str]) -> Output {
        self.command(program, arguments).output().unwrap()
    }

    /// What a shell script prints, with its errors.
    pub fn shell(&self, script: &str) -> String {
        let output = self.run("/bin/sh", &["-c", &format!("{{ {script}\n}} 2>&1")]);
        let text = String::from_utf8_lossy(&output.stdout);

        format!("{text}{}", String::from_utf8_lossy(&output.stderr))
    }
}

impl Chat {
    /// Runs `script` right before `nono` starts, when all that is outside the
    /// sandbox was checked. `$profile` is the file `nono` is about to read.
    pub fn before_nono(&mut self, script: &str) {
        let tools = self.path("tools");
        fs::create_dir(&tools).unwrap();
        let program = tools.join("nono");
        let nono = nono();
        let text = format!(
            "#!/bin/sh\nif [ \"$1\" = run ]; then\n\
             profile=$(printf '%s\\n' \"$@\" | grep -m1 'profile.json$')\n{script}\nfi\n\
             exec '{}' \"$@\"\n",
            nono.display()
        );
        fs::write(&program, text).unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o755)).unwrap();
        self.settings["nono"] = json!(program);
    }

    /// Removes `path` once `nono` has read its profile, and before it opens what the
    /// profile names.
    pub fn gone_before_nono_opens_it(&mut self, path: &Path) {
        let hook = self.path("hook");
        let text = format!("#!/bin/sh\nrm -rf '{}'\n", path.display());
        fs::write(&hook, text).unwrap();
        fs::set_permissions(&hook, Permissions::from_mode(0o755)).unwrap();
        self.before_nono(&format!(
            "sed -i '1s#{{#{{ \"session_hooks\": {{ \"before\": {{ \"script\": \"{}\" }} }},#' \
             \"$profile\"",
            hook.display()
        ));
    }
}

/// The pinned `nono` program, which must be on the path.
pub fn nono() -> PathBuf {
    program("nono").expect("these tests need nono 0.84.0 on the path")
}

pub fn program(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|folder| folder.join(name))
        .find(|program| program.is_file())
}

/// `Isolated` without its limits, because those need a systemd user session.
pub fn isolated() -> Value {
    let mut policy: Value = serde_json::from_str(ISOLATED).unwrap();
    policy["memory_megabytes"] = Value::Null;
    policy["processes"] = Value::Null;

    policy
}

/// `Isolated` with some rules changed.
pub fn policy(changes: Value) -> Value {
    let mut policy = isolated();
    for (rule, value) in changes.as_object().unwrap() {
        policy[rule] = value.clone();
    }

    policy
}

pub fn first_child(process: &str) -> String {
    let children = fs::read_to_string(format!("/proc/{process}/task/{process}/children"));

    children.unwrap().split(' ').next().unwrap().to_owned()
}

/// `nono` passes a request to end on only shortly after it has started the agent.
pub fn until_it_can_be_asked_to_end(nono: &str) {
    let catches = || {
        let status = fs::read_to_string(format!("/proc/{nono}/status")).unwrap();
        let caught = status.lines().find_map(|it| it.strip_prefix("SigCgt:"));
        let caught = u64::from_str_radix(caught.unwrap().trim(), 16).unwrap();
        caught & (1 << (Signal::TERM.as_raw() - 1)) != 0
    };
    while !catches() {
        thread::yield_now();
    }
}

/// A web server on every address of this machine. It answers each request with
/// `reached` and keeps what it was sent.
pub struct Site {
    pub port: u16,
    pub requests: Arc<Mutex<Vec<String>>>,
}

impl Site {
    pub fn start() -> Self {
        let listener = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    head.push(byte[0]);
                }

                seen.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&head).into_owned());
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 7\r\n\r\nreached",
                );
            }
        });

        Self { port, requests }
    }
}

/// This machine's address on its own network. Nothing is sent.
pub fn network_address() -> IpAddr {
    let socket = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
    socket.connect(("192.0.2.1", 9)).unwrap();

    socket.local_addr().unwrap().ip()
}

/// A command rule that lets the agent run it, with some fields changed.
pub fn command(changes: Value) -> Value {
    let mut rule = json!({
        "program": null, "run_by": ["agent"], "chat_folder": "read",
        "folders": {}, "sites": [], "environment": [], "login": null,
    });
    for (name, value) in changes.as_object().unwrap() {
        rule[name] = value.clone();
    }

    rule
}

pub fn token_login(source: Value) -> Value {
    json!({ "token": {
        "source": source,
        "variable": "SERVICE_TOKEN",
        "address": "https://service.invalid",
        "header": "Authorization",
        "format": "token {}",
        "requests": [],
        "other_requests": "allow",
    } })
}

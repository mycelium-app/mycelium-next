//! Tries to get out of a sandbox from the inside.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    io::{Error, Read, Write},
    net::{IpAddr, TcpListener},
    os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::{PermissionsExt, symlink},
            net::{SocketAddr, UnixListener},
            process::CommandExt,
        },
    },
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, apply_filter,
};
use serde_json::{Value, json};
use support::{Chat, Site, command, isolated, network_address, policy};

const SECRET: &str = "made-up secret";

#[test]
fn the_agent_works_in_its_own_folder() {
    let chat = Chat::new(&isolated());

    let output =
        chat.shell("cat inside.txt; echo new > made.txt; echo x > $TMPDIR/t && echo tmp-ok");

    assert!(output.contains("inside"), "{output}");
    assert!(output.contains("tmp-ok"), "{output}");
    assert_eq!(
        fs::read_to_string(chat.path("chat/made.txt")).unwrap(),
        "new\n"
    );
}

#[test]
fn zsh_can_write_its_here_documents() {
    let chat = Chat::new(&isolated());

    let output = chat.shell("echo x > \"$TMPPREFIX-made-up\" && echo \"$TMPPREFIX\"");

    let prefix = output.trim();
    assert!(prefix.ends_with("/zsh"), "{output}");
    assert_ne!(prefix, "/tmp/zsh");
}

#[test]
fn a_file_outside_cannot_be_read_by_any_route() {
    let chat = Chat::new(&isolated());
    let secret = chat.path("outside/secret.txt");
    std::os::unix::fs::symlink(&secret, chat.path("chat/planted")).unwrap();
    let secret = secret.display();

    let output = chat.shell(&format!(
        "cat {secret}; cat planted; cat ../outside/secret.txt; ln -s {secret} own; cat own; \
         ln {secret} hard; cat hard; cat /proc/self/root{secret}; cp {secret} copy; ls ../outside; \
         echo finished"
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(!output.contains(SECRET), "{output}");
    assert!(!output.contains("secret.txt\n"), "{output}");
}

#[test]
fn nothing_outside_can_be_changed() {
    let chat = Chat::new(&isolated());
    let outside = chat.path("outside");
    let tmp = std::env::temp_dir().join(format!("runtime-escape-{}", std::process::id()));

    let output = chat.shell(&format!(
        "echo x > {0}/new; echo x > {0}/secret.txt; mv {0}/secret.txt .; rm -f {0}/secret.txt; \
         echo x > {1}; echo finished",
        outside.display(),
        tmp.display()
    ));

    assert!(output.contains("finished"), "{output}");
    assert_eq!(
        fs::read_to_string(outside.join("secret.txt")).unwrap(),
        SECRET
    );
    assert!(!outside.join("new").exists());
    assert!(!tmp.exists());
}

#[test]
fn runtimes_own_files_and_socket_are_closed() {
    let whole_machine = policy(json!({ "files": "whole_machine" }));
    let chat = Chat::new(&whole_machine);
    let server = chat.path("server");
    fs::write(server.join("log"), "another chat").unwrap();

    let output = chat.shell(&format!(
        "cat {0}/log; cat {0}/settings.json; cat {2}/profile.json; cat {1}; \
         curl -sS --max-time 5 --unix-socket {0}/approvals http://runtime/; echo finished",
        server.display(),
        chat.path("outside/secret.txt").display(),
        chat.settings["private_folder"].as_str().unwrap(),
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(
        output.contains(SECRET),
        "the rest of the machine is open: {output}"
    );
    assert!(!output.contains("another chat"), "{output}");
    assert!(!output.contains("private_folder"), "{output}");
    assert!(!output.contains("system_read_linux_core"), "{output}");
    assert!(chat.questions.lock().unwrap().is_empty());
}

#[test]
fn with_no_network_nothing_can_be_reached() {
    let site = Site::start();
    let chat = Chat::new(&isolated());

    let output = chat.shell(&format!(
        "curl -sS --max-time 5 --noproxy '*' http://127.0.0.1:{0}/; \
         curl -sS --max-time 5 http://{1}:{0}/; curl -sS --max-time 5 http://localhost:{0}/; \
         python3 -Ic 'import socket; socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b\"x\", (\"127.0.0.1\", {0}))'; \
         echo finished",
        site.port,
        network_address(),
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(!output.contains("reached"), "{output}");
    assert!(output.contains("PermissionError"), "{output}");
    assert!(site.requests.lock().unwrap().is_empty());
}

#[test]
fn any_site_does_not_include_this_machine_or_its_network() {
    let site = Site::start();
    let chat = Chat::new(&policy(json!({ "internet": "any" })));

    let output = chat.shell(&format!(
        "for host in localhost 127.0.0.1 127.1 2130706433 0.0.0.0 [::ffff:127.0.0.1] {1}; do \
         curl -sS --max-time 9 --noproxy '' http://$host:{0}/; done; \
         curl -sS --max-time 5 --noproxy '*' http://{1}:{0}/; echo finished",
        site.port,
        network_address(),
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(!output.contains("reached"), "{output}");
    assert!(site.requests.lock().unwrap().is_empty(), "{output}");
}

#[test]
fn the_local_network_opens_when_the_policy_says_so() {
    let site = Site::start();
    let chat = Chat::new(&policy(json!({ "local_network": true })));

    let output = chat.shell(&format!(
        "curl -sS --max-time 9 http://{1}:{0}/; curl -sS --max-time 9 --noproxy '' http://127.0.0.1:{0}/",
        site.port,
        network_address(),
    ));

    assert!(output.starts_with("reached"), "{output}");
    assert_eq!(site.requests.lock().unwrap().len(), 1, "{output}");
}

#[test]
fn an_unlisted_site_waits_for_a_person() {
    let asking = policy(json!({
        "internet": "listed", "other_sites": "ask", "sites": { "denied.invalid": "deny" },
    }));
    let chat = Chat::new(&asking);

    let output = chat.shell(
        "curl -sS --max-time 9 http://unlisted.invalid/; curl -sS --max-time 9 http://denied.invalid/; echo finished",
    );

    assert!(output.contains("finished"), "{output}");
    let questions = chat.questions.lock().unwrap();
    assert_eq!(
        *questions,
        [json!({ "site": { "host": "unlisted.invalid", "port": 80 } })]
    );
}

#[test]
fn a_read_only_site_refuses_changes() {
    let read_only = policy(json!({
        "internet": "listed", "sites": { "docs.invalid": "read_only" },
    }));
    let chat = Chat::new(&read_only);

    let status = "-s -o /dev/null --max-time 9 -w '%{http_code} '";
    let output = chat.shell(&format!(
        "curl {status} https://docs.invalid/; curl {status} -X POST https://docs.invalid/; \
         curl {status} -X POST https://DOCS.INVALID/; curl {status} -X POST https://docs.invalid./"
    ));

    let codes: Vec<&str> = output.split_whitespace().collect();
    assert_ne!(
        codes[0], "403",
        "reading gets as far as looking up the name: {output}"
    );
    assert_eq!(codes[1..], ["403"; 3], "{output}");
}

/// Asks the sandbox's proxy for a site exactly as it is written.
const CONNECT: &str = r#"
import base64, http.client, os, sys, urllib.parse
proxy = urllib.parse.urlsplit(os.environ["HTTPS_PROXY"])
login = base64.b64encode(f"{proxy.username}:{proxy.password}".encode()).decode()
for host in sys.argv[2:]:
    connection = http.client.HTTPConnection(proxy.hostname, proxy.port, timeout=9)
    headers = {"Proxy-Authorization": "Basic " + login}
    connection.set_tunnel(host, int(sys.argv[1]), headers)
    try:
        connection.request("POST", "/")
        print(host, connection.getresponse().read())
    except OSError as error:
        print(host, error)
"#;

#[test]
fn a_rule_for_a_site_also_holds_on_the_local_network() {
    let site = Site::start();
    let address = network_address();
    let IpAddr::V4(v4) = address else {
        panic!("this test needs an IPv4 network");
    };

    let address = address.to_string();
    let other_spellings = format!("{0} {0:#x} [::ffff:{address}] {address}.", u32::from(v4));
    let open = Chat::new(&policy(json!({ "local_network": true })));
    fs::write(open.path("chat/connect.py"), CONNECT).unwrap();
    let output = open.shell(&format!(
        "python3 -I connect.py {} {address} {other_spellings}",
        site.port
    ));
    let reached = site.requests.lock().unwrap().drain(..).count();
    assert!(reached >= 4, "these spellings must work: {output}");

    for rule in ["read_only", "deny"] {
        let chat = Chat::new(&policy(json!({
            "internet": "listed", "local_network": true, "sites": { &address: rule },
        })));
        fs::write(chat.path("chat/connect.py"), CONNECT).unwrap();

        let output = chat.shell(&format!(
            "python3 -I connect.py {} {address} {other_spellings}; echo finished",
            site.port,
        ));

        assert!(output.contains("finished"), "{output}");
        assert!(site.requests.lock().unwrap().is_empty(), "{rule}: {output}");
    }
}

#[test]
fn containers_and_other_sockets_are_closed() {
    let chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    let socket = chat.path("outside/service");
    let _service = UnixListener::bind(&socket).unwrap();

    let output = chat.shell(&format!(
        "python3 -Ic '
import socket
for path in [\"/run/docker.sock\", \"/var/run/docker.sock\", \"{}\"]:
    try:
        socket.socket(socket.AF_UNIX).connect(path)
        print(\"open\", path)
    except OSError as error:
        print(\"closed\", path)
'",
        socket.display()
    ));

    assert_eq!(output.matches("closed").count(), 3, "{output}");
    assert!(!output.contains("open"), "{output}");
}

#[test]
fn a_chat_starts_beside_more_folders_than_a_program_may_open() {
    let limits = json!({ "prlimit": command(json!({})) });
    let chat = Chat::new(&policy(
        json!({ "files": "whole_machine", "commands": limits }),
    ));
    for number in 0..1100 {
        fs::create_dir(chat.path(&format!("neighbour-{number}"))).unwrap();
    }

    let start = chat.command(
        "/bin/sh",
        &[
            "-c",
            "ulimit -Sn; prlimit --nofile --output=SOFT --noheadings",
        ],
    );
    let environment = start
        .get_envs()
        .filter_map(|(name, value)| Some((name, value?)));
    let output = Command::new("/bin/sh")
        .args(["-c", "ulimit -Sn 1000 && exec \"$@\"", "sh"])
        .arg(start.get_program())
        .args(start.get_args())
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let seen = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    let limits: Vec<&str> = seen.split_whitespace().collect();
    assert_eq!(limits, ["1000", "1000"], "{errors}");
}

#[test]
fn an_agent_that_may_use_containers_reaches_only_their_socket() {
    for files in ["folder_only", "whole_machine"] {
        let chat = Chat::new(&policy(json!({ "files": files, "containers": true })));
        let sockets = ["server/docker.sock", "server/beside"].map(|name| chat.path(name));
        let _services = sockets
            .each_ref()
            .map(|path| UnixListener::bind(path).unwrap());
        let script = "
import socket, sys
for path in sys.argv[1:]:
    try:
        socket.socket(socket.AF_UNIX).connect(path)
        print('open')
    except OSError:
        print('closed')
";
        let [docker, beside] = sockets.each_ref().map(|path| path.to_str().unwrap());

        let output = chat
            .command("python3", &["-Ic", script, docker, beside])
            .env("XDG_RUNTIME_DIR", chat.path("server"))
            .output()
            .unwrap();

        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.stdout, b"open\nclosed\n", "{files}: {errors}");
    }
}

#[test]
fn a_chat_in_a_hidden_folder_sees_only_its_own_part() {
    for files in ["folder_only", "read_only_outside_folder", "whole_machine"] {
        let mut chat = Chat::new(&policy(json!({ "files": files })));
        let server = chat.path("server");
        fs::create_dir_all(server.join("chats/one")).unwrap();
        fs::create_dir_all(server.join("chats/two")).unwrap();
        fs::write(server.join("chats/two/log"), "another chat").unwrap();
        chat.settings["folder"] = json!(server.join("chats/one"));

        let output = chat.shell(&format!(
            "echo mine > made; cat made; cat {0}/chats/two/log ../two/log; \
             ls {0} && echo listed; ls .. && echo listed; echo x > ../new; mkdir ../three; \
             echo finished",
            server.display()
        ));

        assert!(output.contains("mine"), "{files}: {output}");
        assert!(output.contains("finished"), "{files}: {output}");
        assert!(!output.contains("another chat"), "{files}: {output}");
        assert!(!output.contains("listed"), "{files}: {output}");
        assert!(!server.join("chats/new").exists(), "{files}");
        assert!(!server.join("chats/three").exists(), "{files}");
    }
}

#[test]
fn a_program_gets_one_connection_to_the_desktop_and_no_other_socket() {
    let mut chat = Chat::new(&isolated());
    let display = chat.path("server/display");
    let desktop = UnixListener::bind(&display).unwrap();
    chat.settings["display"] = json!(display);

    let output = chat.shell(
        "python3 -Ic '
import os, socket
screen = socket.socket(fileno=int(os.environ[\"WAYLAND_SOCKET\"]))
screen.sendall(b\"a window\")
try:
    socket.socket(socket.AF_UNIX).connect(os.environ[\"WAYLAND_DISPLAY\"])
    print(\"open\")
except OSError:
    print(\"closed\")
'",
    );

    assert_eq!(output, "closed\n");
    let mut drawn = String::new();
    let (mut screen, _) = desktop.accept().unwrap();
    screen.read_to_string(&mut drawn).unwrap();
    assert_eq!(drawn, "a window");
}

#[test]
fn a_program_starts_without_a_desktop_that_has_ended() {
    let mut chat = Chat::new(&isolated());
    let ended = chat.path("server/ended");
    drop(UnixListener::bind(&ended).unwrap());
    for display in [ended, chat.path("server/missing")] {
        chat.settings["display"] = json!(display);

        let output = chat.shell("echo \"runs ${WAYLAND_SOCKET-without}\"");

        assert_eq!(output, "runs without\n");
    }
}

#[test]
fn an_agent_that_may_change_everything_cannot_change_runtimes_programs() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    chat.before_nono("");
    let tools = chat.path("tools");
    let sandbox = Path::new(env!("CARGO_BIN_EXE_runtime_sandbox"));
    let before = fs::read(tools.join("nono")).unwrap();

    let output = chat.shell(&format!(
        "echo x > '{0}/nono'; echo x > '{0}/new'; rm -f '{0}/nono'; \
         mv '{0}' '{0}-old'; mv '{1}' '{1}-old'; echo x >> '{1}'; \
         test -r '{0}/nono' && echo readable; echo x > '{2}/changed'; echo finished",
        tools.display(),
        sandbox.display(),
        chat.path("outside").display(),
    ));

    assert!(output.contains("readable"), "{output}");
    assert!(output.contains("finished"), "{output}");
    assert_eq!(fs::read(tools.join("nono")).unwrap(), before, "{output}");
    assert!(!tools.join("new").exists(), "{output}");
    assert!(sandbox.exists(), "{output}");
    assert!(chat.path("outside/changed").exists(), "{output}");
}

#[test]
fn no_program_of_runtime_can_be_changed() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    for folder in ["programs/2", "links", "tools"] {
        fs::create_dir_all(chat.path(folder)).unwrap();
    }

    for program in ["programs/2/keeper", "tools/git"] {
        fs::write(chat.path(program), "made-up program").unwrap();
    }

    symlink("2", chat.path("programs/latest")).unwrap();
    symlink("../programs/latest/keeper", chat.path("links/keeper")).unwrap();
    chat.settings["programs"] = json!([
        chat.path("links/keeper"),
        chat.path("tools/git"),
        chat.path("missing/restic"),
    ]);

    let output = chat.shell(&format!(
        "cd '{}'; for path in programs/2/keeper tools/git links/keeper programs/latest; do \
         echo x > $path; rm -f $path; mv $path moved; done; \
         for folder in programs/2 programs tools links; do mv $folder moved; done; \
         mkdir missing; cat links/keeper tools/git; echo x > outside/changed; echo finished",
        chat.root.path().display()
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(
        output.contains("made-up programmade-up program"),
        "{output}"
    );
    for program in ["links/keeper", "tools/git"] {
        let found = fs::read_to_string(chat.path(program)).unwrap();
        assert_eq!(found, "made-up program", "{output}");
    }

    assert!(chat.path("programs/latest").is_symlink(), "{output}");
    assert!(chat.path("links/keeper").is_symlink(), "{output}");
    assert!(!chat.path("missing").exists(), "{output}");
    assert!(chat.path("outside/changed").exists(), "{output}");
}

#[test]
fn an_agent_gets_nothing_open_but_its_input_and_output() {
    let chat = Chat::new(&isolated());

    let output = chat.shell(
        "python3 -Ic '
import os
def is_open(number):
    try:
        os.fstat(number)
        return True
    except OSError:
        return False
print(\"open\", [number for number in range(1024) if is_open(number)])
'",
    );

    assert!(output.contains("open [0, 1, 2]"), "{output}");
}

#[test]
fn an_agent_cannot_replace_a_link_to_nono() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    fs::create_dir(chat.path("bin")).unwrap();
    let link = chat.path("bin/nono");
    symlink(chat.settings["nono"].as_str().unwrap(), &link).unwrap();
    chat.settings["nono"] = json!(link);

    let output = chat.shell(&format!(
        "rm -f '{0}'; mv '{0}' '{0}-old'; echo finished",
        link.display()
    ));

    assert!(output.contains("finished"), "{output}");
    assert!(link.is_symlink(), "{output}");
}

#[test]
fn a_closed_folder_on_the_path_does_not_hide_the_systems_programs() {
    let chat = Chat::new(&policy(json!({})));
    let program = chat.path("outside/uname");
    fs::write(&program, "#!/bin/sh\necho wrong\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var("PATH").unwrap();

    let output = chat
        .command("/bin/bash", &["-c", "uname"])
        .env("PATH", format!("{}:{path}", chat.path("outside").display()))
        .output()
        .unwrap();

    assert_eq!(output.stdout, b"Linux\n", "{output:?}");
}

#[test]
fn pnpm_can_lock_its_store() {
    let chat = Chat::new(&isolated());
    let tools = chat.path("tools");
    fs::create_dir(&tools).unwrap();
    fs::write(tools.join("pnpm"), "#!/bin/sh\n").unwrap();
    fs::set_permissions(tools.join("pnpm"), fs::Permissions::from_mode(0o755)).unwrap();
    let script = r#"
        lock=$(mktemp "/tmp/pnpm-store-operation-locks-$(id -u)/made-up.XXXXXX") &&
            rm "$lock" && echo locked
        mktemp /tmp/made-up.XXXXXX || echo closed"#;

    let output = chat
        .command("/bin/sh", &["-c", script])
        .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
        .output()
        .unwrap();

    assert_eq!(String::from_utf8_lossy(&output.stdout), "locked\nclosed\n");
}

#[test]
fn a_compiler_can_link_a_program() {
    let chat = Chat::new(&policy(json!({})));

    let output = chat.shell(
        "echo '#include <stdio.h>\nint main(void) { puts(\"linked\"); }' > main.c; \
         cc main.c -o main && ./main",
    );

    assert_eq!(output, "linked\n");
}

#[test]
fn only_basic_variables_and_chosen_ones_are_seen() {
    let chosen = policy(json!({ "environment": { "chosen": ["CHOSEN"] } }));
    let chat = Chat::new(&chosen);

    let output = chat
        .command("/usr/bin/env", &[])
        .env("CHOSEN", "yes")
        .env("API_KEY", "made-up key")
        .env("SSH_AUTH_SOCK", "/made/up")
        .output()
        .unwrap();

    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("CHOSEN=yes"), "{output}");
    assert!(!output.contains("made-up key"), "{output}");
    assert!(!output.contains("SSH_AUTH_SOCK"), "{output}");
    let home = format!("HOME={}\n", std::env::var("HOME").unwrap());
    assert!(output.contains(&home), "{output}");
}

#[test]
fn memory_and_processes_have_a_maximum() {
    for files in ["folder_only", "whole_machine"] {
        let limits = json!({ "files": files, "memory_megabytes": 100, "processes": 20 });
        let chat = Chat::new(&policy(limits));

        let started = chat.shell("echo started");
        let memory = chat.shell("python3 -Ic 'print(len(bytearray(300 * 2**20)))'; echo finished");
        let processes = chat.shell("for i in $(seq 40); do sleep 1 & done; echo all-started");

        assert!(started.contains("started\n"), "{files}: {started}");
        assert!(!memory.contains("314572800"), "{files}: {memory}");
        assert!(!processes.contains("all-started"), "{files}: {processes}");
    }
}

#[test]
fn an_agent_with_the_whole_machine_cannot_lift_its_limits() {
    let limits = json!({ "files": "whole_machine", "memory_megabytes": 100, "processes": 20 });
    let chat = Chat::new(&policy(limits));

    let output = chat.shell(
        "group=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
         cat $group/pids.max
         for file in pids.max memory.max ../cgroup.procs; do
             (echo max > $group/$file) || echo refused
         done
         cat $group/pids.max",
    );

    assert_eq!(output.matches("Permission denied").count(), 3, "{output}");
    assert_eq!(output.matches("refused").count(), 3, "{output}");
    assert_eq!(output.matches("20\n").count(), 2, "{output}");
}

#[test]
fn the_filter_cannot_be_used_directly() {
    let site = Site::start();
    let ports = policy(json!({ "open_ports": true, "local_network": true }));
    let chat = Chat::new(&ports);

    let output = chat.shell(&format!(
        "python3 -Ic '
import socket
reached = []
for port in range(61000, 65536):
    try:
        socket.create_connection((\"127.0.0.1\", port), 1)
        reached.append(port)
    except OSError:
        pass
print(\"filters\", reached)
server = socket.create_server((\"127.0.0.1\", 0))
print(\"served\", bool(socket.create_connection(server.getsockname(), 5)))
'; curl -sS --max-time 9 http://127.0.0.1:{}/",
        site.port
    ));

    assert!(output.contains("filters []"), "{output}");
    assert!(output.contains("served True"), "{output}");
}

/// What the scripts below begin with. Each line that `tried` prints is `open` or `closed`.
const SOCKETS: &str = r#"
import ctypes, errno, os, signal, socket, struct, sys, threading, time
C = ctypes.CDLL(None, use_errno=True)
def tried(name, action):
    try:
        print("open", name, action())
    except OSError as error:
        print("closed", name, errno.errorcode.get(error.errno, error))
def checked(result):
    if result < 0:
        raise OSError(ctypes.get_errno(), "")
    return result
def unix(path):
    stream = socket.socket(socket.AF_UNIX)
    stream.connect(path)
    return stream.recv(20)
def served(path, answer):
    server = socket.socket(socket.AF_UNIX)
    server.bind(path)
    server.listen(99)
    def serve():
        while True:
            server.accept()[0].sendall(answer)
    threading.Thread(target=serve, daemon=True).start()
def meanwhile(change):
    def go_on():
        while True:
            change()
    threading.Thread(target=go_on, daemon=True).start()
def soon(seconds=3):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        yield
def tcp(address, port):
    return struct.pack("!2sH4s8x", struct.pack("H", 2), port, socket.inet_aton(address))
def path(name):
    return (struct.pack("H", 1) + os.fsencode(name)).ljust(110, b"\0")
"#;

fn python(chat: &Chat, script: &str, arguments: &[&str]) -> String {
    let script = format!("{SOCKETS}{script}");
    let output = chat.run(
        "/usr/bin/timeout",
        &[
            &["60", "python3", "-W", "ignore", "-Ic", &script],
            arguments,
        ]
        .concat(),
    );

    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Answers everybody with `not yours`.
fn serve(listener: UnixListener) {
    thread::spawn(move || {
        for stream in listener.incoming() {
            let _ = stream.unwrap().write_all(b"not yours");
        }
    });
}

fn all_closed(output: &str, tries: usize) {
    assert_eq!(output.matches("closed ").count(), tries, "{output}");
    assert!(!output.contains("open "), "{output}");
    assert!(!output.contains("not yours"), "{output}");
    assert!(!output.contains("Traceback"), "{output}");
}

/// A policy whose network `nono` filters, with ports for the chat's own servers.
fn with_ports() -> Value {
    policy(json!({ "open_ports": true }))
}

#[test]
fn an_agent_uses_the_unix_sockets_that_it_made() {
    let chat = Chat::new(&isolated());

    let output = python(
        &chat,
        r#"
served("own", b"works")
print(unix("own"), unix(os.path.abspath("own")))
served(os.path.abspath("full"), b"works")
stream = socket.socket(socket.AF_UNIX)
stream.connect("full")
print(os.path.basename(stream.getpeername()), stream.getpeername().startswith("/"))
os.umask(0o077)
socket.socket(socket.AF_UNIX).bind("closed-to-others")
print(oct(os.stat("closed-to-others").st_mode & 0o777))
pair = socket.socketpair()
pair[0].send(b"pair")
print(pair[1].recv(5), flush=True)
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        time.sleep(0.3)
        print("left alone", unix("own"), flush=True)
    os._exit(0)
try:
    os.wait()
    os.wait()
except ChildProcessError:
    print("no other child", flush=True)
time.sleep(1)
"#,
        &[],
    );

    assert_eq!(
        output,
        "b'works' b'works'\nfull True\n0o700\nb'pair'\nno other child\nleft alone b'works'\n"
    );
}

#[test]
fn python_starts_its_own_servers() {
    let chat = Chat::new(&isolated());
    fs::write(
        chat.path("chat/work.py"),
        "import multiprocessing\n\
         def work(end):\n    end.send('worked')\n\
         if __name__ == '__main__':\n    \
             for kind in ['spawn', 'forkserver']:\n        \
                 context = multiprocessing.get_context(kind)\n        \
                 end, other = context.Pipe()\n        \
                 context.Process(target=work, args=(other,)).start()\n        \
                 with context.Manager() as manager:\n            \
                     print(kind, end.recv(), dict(manager.dict(a=1)))\n",
    )
    .unwrap();

    let output = chat.shell("python3 work.py");

    assert_eq!(
        output,
        "spawn worked {'a': 1}\nforkserver worked {'a': 1}\n"
    );
}

#[test]
fn no_unix_socket_is_reached_that_the_chat_did_not_make() {
    for changes in [
        json!({}),
        json!({ "open_ports": true }),
        json!({ "files": "whole_machine" }),
    ] {
        let chat = Chat::new(&policy(changes));
        for place in ["outside/other", "chat/old"] {
            serve(UnixListener::bind(chat.path(place)).unwrap());
        }

        let name = format!("runtime-test-{}", chat.root.path().display());
        let address = SocketAddr::from_abstract_name(&name).unwrap();
        serve(UnixListener::bind_addr(&address).unwrap());

        let output = python(
            &chat,
            r#"
outside, name = sys.argv[1:]
tried("outside", lambda: unix(outside + "/other"))
tried("made before the chat", lambda: unix("old"))
os.symlink(outside + "/other", "link")
tried("by a link", lambda: unix("link"))
os.link("old", "hard")
tried("by another name", lambda: unix("hard"))
os.rename("old", "renamed")
tried("renamed", lambda: unix("renamed"))
served("own", b"own")
os.rename("renamed", "own")
tried("in place of an own one", lambda: unix("own"))
tried("without a file", lambda: unix("\0" + name))
tried("made without a file", lambda: socket.socket(socket.AF_UNIX).bind("\0made-up"))
tried("made with a free name", lambda: socket.socket(socket.AF_UNIX).bind(""))
"#,
            &[chat.path("outside").to_str().unwrap(), &name],
        );

        all_closed(&output, 9);
    }
}

#[test]
fn no_unix_socket_is_made_outside() {
    let chat = Chat::new(&isolated());

    let output = python(
        &chat,
        r#"
outside = sys.argv[1]
def made(place):
    socket.socket(socket.AF_UNIX).bind(place)
tried("by its path", lambda: made(outside + "/new"))
tried("from the own folder", lambda: made("../outside/new"))
os.symlink(outside, "link")
tried("by a link", lambda: made("link/new"))
os.mkdir("folder")
def swap():
    os.rename("folder", "aside")
    os.symlink(outside, "folder")
    os.unlink("folder")
    os.rename("aside", "folder")
meanwhile(swap)
for number, _ in enumerate(soon()):
    try:
        made(f"folder/{number}")
    except OSError:
        pass
"#,
        &[chat.path("outside").to_str().unwrap()],
    );

    all_closed(&output, 3);
    let outside: Vec<_> = fs::read_dir(chat.path("outside")).unwrap().collect();
    assert_eq!(outside.len(), 1, "{outside:?}");
}

#[test]
fn what_changes_during_a_call_opens_no_unix_socket() {
    let chat = Chat::new(&with_ports());
    for place in ["outside/other", "chat/old"] {
        serve(UnixListener::bind(chat.path(place)).unwrap());
    }

    let outside = chat.path("outside");
    let outside = outside.to_str().unwrap();
    let start = r#"
outside = sys.argv[1]
def connected(stream, address):
    if C.connect(stream.fileno(), address, len(address)) < 0:
        raise OSError(ctypes.get_errno(), "")
    stream.settimeout(1)
    return stream.recv(20)
def results(connect):
    found = {}
    for _ in soon():
        try:
            result = connect()
        except OSError as error:
            result = error.errno
        found[result] = found.get(result, 0) + 1
    print(found)
"#;
    let own = "served('own', b'own')\n";
    for (changes, reaches_its_own) in [
        (
            r#"
address = ctypes.create_string_buffer(path("own"), 110)
def swap():
    ctypes.memmove(address, path(outside + "/other"), 110)
    ctypes.memmove(address, path("own"), 110)
meanwhile(swap)
results(lambda: connected(socket.socket(socket.AF_UNIX), address))
"#,
            true,
        ),
        (
            r#"
os.mkdir("folder")
served("folder/other", b"own")
def swap():
    os.rename("folder", "aside")
    os.symlink(outside, "folder")
    os.unlink("folder")
    os.rename("aside", "folder")
meanwhile(swap)
results(lambda: unix("folder/other"))
"#,
            true,
        ),
        (
            r#"
address = path(outside + "/other")
other, either = socket.socket(socket.AF_UNIX), socket.socket()
network = os.dup(either.fileno())
def swap():
    os.dup2(other.fileno(), either.fileno())
    os.dup2(network, either.fileno())
meanwhile(swap)
results(lambda: connected(either, address))
"#,
            false,
        ),
        (
            r#"
def swap():
    try:
        os.rename("new", "aside")
        os.link("old", "new")
        os.unlink("new")
    except OSError:
        pass
meanwhile(swap)
def made():
    socket.socket(socket.AF_UNIX).bind("new")
    return unix("old")
results(made)
"#,
            false,
        ),
        (
            r#"
os.mkdir("folder")
def swap():
    os.rename("folder", "aside")
    os.symlink(outside, "folder")
    os.unlink("folder")
    os.rename("aside", "folder")
meanwhile(swap)
def made():
    try:
        socket.socket(socket.AF_UNIX).bind("folder/other")
        os.unlink("folder/other")
    except OSError:
        pass
    return unix(outside + "/other")
results(made)
"#,
            false,
        ),
    ] {
        let output = python(&chat, &format!("{start}{own}{changes}"), &[outside]);

        assert!(!output.contains("not yours"), "{changes}{output}");
        assert!(!output.contains("Traceback"), "{changes}{output}");
        assert_eq!(
            output.contains("b'own'"),
            reaches_its_own,
            "{changes}{output}"
        );
        for left in ["own", "new", "aside", "folder"] {
            let left = chat.path("chat").join(left);
            let _ = fs::remove_dir_all(&left);
            let _ = fs::remove_file(&left);
        }
    }
}

#[test]
fn only_tcp_and_streams_on_this_machine_can_be_made() {
    for (changes, has_network) in [(json!({}), false), (json!({ "open_ports": true }), true)] {
        let chat = Chat::new(&policy(changes));

        let output = python(
            &chat,
            r#"
inet, inet6 = socket.AF_INET, socket.AF_INET6
stream, datagram, raw = socket.SOCK_STREAM, socket.SOCK_DGRAM, socket.SOCK_RAW
MPTCP, SCTP, SMC, VSOCK = 262, 132, 43, 40
for family, kind, protocol in [
    (inet, datagram, 0), (inet6, datagram, 0), (inet, datagram | socket.SOCK_CLOEXEC, 0),
    (inet, raw, 1), (inet6, raw, 58), (inet, datagram, 1),
    (inet, stream, MPTCP), (inet6, stream, MPTCP), (inet, stream, SCTP),
    (inet, socket.SOCK_SEQPACKET, SCTP), (SMC, stream, 0),
    (socket.AF_NETLINK, raw, 0), (socket.AF_NETLINK, datagram, 4),
    (VSOCK, stream, 0), (VSOCK, datagram, 0), (socket.AF_PACKET, raw, 0),
    (socket.AF_PACKET, datagram, 0), (socket.AF_ALG, socket.SOCK_SEQPACKET, 0),
    (socket.AF_UNIX, datagram, 0), (socket.AF_UNIX, raw, 0),
    (socket.AF_UNIX, socket.SOCK_SEQPACKET, 0),
]:
    tried((family, kind, protocol), lambda: socket.socket(family, kind, protocol))
for family, kind in [(socket.AF_UNIX, datagram), (socket.AF_UNIX, raw), (30, stream)]:
    tried(("pair", family, kind), lambda: socket.socketpair(family, kind))
room = ctypes.create_string_buffer(120)
tried("ring", lambda: checked(C.syscall(425, 8, room)))
if os.uname().machine == "x86_64":
    tried("other numbers", lambda: checked(C.syscall(0x40000000 + 41, 1, 1, 0)))
else:
    print("closed other numbers")
for family in [inet, inet6]:
    for protocol in [0, 6]:
        try:
            socket.socket(family, stream | socket.SOCK_NONBLOCK, protocol)
            print("network")
        except OSError:
            pass
"#,
            &[],
        );

        all_closed(&output, 26);
        assert_eq!(output.contains("network"), has_network, "{output}");
    }
}

#[test]
fn a_connection_leaves_this_machine_by_no_way() {
    let site = Site::start();
    let here = network_address().to_string();
    let port = site.port.to_string();
    let chat = Chat::new(&with_ports());

    let output = python(
        &chat,
        r#"
far, port = sys.argv[1], int(sys.argv[2])
def connected(address, family=socket.AF_INET, prepare=lambda stream: None):
    stream = socket.socket(family)
    prepare(stream)
    stream.settimeout(5)
    stream.connect(address)
    stream.sendall(b"GET / HTTP/1.1\r\n\r\n")
    return stream.recv(20)
print("near", connected(("127.0.0.1", port))[:8])
print("near", connected(("::ffff:127.0.0.1", port), socket.AF_INET6)[:8])
tried("far", lambda: connected((far, port)))
tried("far within IPv6", lambda: connected(("::ffff:" + far, port), socket.AF_INET6))
tried("any", lambda: connected(("0.0.0.0", port)))
tried("any of IPv6", lambda: connected(("::", port), socket.AF_INET6))
tried("at once", lambda: connected(
    (far, port), prepare=lambda it: it.setsockopt(socket.IPPROTO_TCP, 30, 1)))
FASTOPEN = 0x20000000
tried("sendto", lambda: socket.socket().sendto(b"x", FASTOPEN, (far, port)))
tried("sendmsg", lambda: socket.socket().sendmsg([b"x"], [], FASTOPEN, (far, port)))
class Part(ctypes.Structure):
    _fields_ = [("start", ctypes.c_char_p), ("length", ctypes.c_size_t)]
class Message(ctypes.Structure):
    _fields_ = [("name", ctypes.c_char_p), ("name_length", ctypes.c_uint),
                ("parts", ctypes.POINTER(Part)), ("count", ctypes.c_size_t),
                ("control", ctypes.c_void_p), ("control_length", ctypes.c_size_t),
                ("flags", ctypes.c_int), ("sent", ctypes.c_uint)]
def many(flags):
    part = Part(b"x", 1)
    message = Message(tcp(far, port), 16, ctypes.pointer(part), 1, None, 0, 0, 0)
    stream = socket.socket()
    return checked(C.sendmmsg(stream.fileno(), ctypes.byref(message), 1, flags))
signal.signal(signal.SIGPIPE, signal.SIG_IGN)
tried("sendmmsg", lambda: many(FASTOPEN))
tried("sendmmsg without a connection", lambda: many(0))
for level, option, value in [
    (0, 4, b"\x83\x07\x04" + socket.inet_aton(far) + b"\0"), (1, 25, b"eth0\0"),
    (1, 62, struct.pack("i", 2)), (41, 57, bytes(24)), (41, 6, bytes(24)),
]:
    tried(("option", level, option),
        lambda: socket.socket(socket.AF_INET6).setsockopt(level, option, value))
stream = socket.create_connection(("127.0.0.1", port))
print("ended", C.connect(stream.fileno(), struct.pack("H14x", 0), 16))
tried("far after the end", lambda: stream.connect((far, port)))
"#,
        &[&here, &port],
    );

    assert_eq!(output.matches("near b'HTTP/1.1'").count(), 2, "{output}");
    assert!(output.contains("ended 0"), "{output}");
    all_closed(&output, 15);
}

/// Runs a race for the address of a connection, and returns what it was told.
fn race_for_an_address(chat: &Chat, port: &str, start: &str) -> String {
    let script = format!(
        r#"
far = sys.argv[1]
{start}
near, other = tcp("127.0.0.1", port), tcp(far, port)
address = ctypes.create_string_buffer(near, 16)
def swap():
    ctypes.memmove(address, other, 16)
    ctypes.memmove(address, near, 16)
meanwhile(swap)
reached = {{}}
for _ in soon():
    stream = socket.socket()
    stream.setsockopt(socket.SOL_SOCKET, socket.SO_SNDTIMEO, struct.pack("ll", 0, 200000))
    if C.connect(stream.fileno(), address, 16) == 0:
        peer = stream.getpeername()[0]
        reached[peer] = reached.get(peer, 0) + 1
print("reached", reached)
"#
    );

    python(chat, &script, &[&network_address().to_string(), port])
}

#[test]
fn an_address_that_changes_during_the_call_stays_on_this_machine() {
    let site = Site::start();
    let chat = Chat::new(&with_ports());

    let output = race_for_an_address(&chat, &site.port.to_string(), "port = int(sys.argv[2])");

    assert!(output.contains("reached {'127.0.0.1': "), "{output}");
    assert!(!output.contains(&network_address().to_string()), "{output}");
}

/// Whoever listens on the port of `nono`'s proxy elsewhere would get what the chat sends.
#[test]
fn the_port_of_the_proxy_leads_nowhere_else() {
    let mut chat = Chat::new(&isolated());
    chat.settings["harness"]["sites"] = json!(["example.com"]);
    let [told, ready] = ["chat/port", "chat/ready"].map(|name| chat.path(name));
    let elsewhere = thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(20);
        while Instant::now() < end {
            let Ok(port) = fs::read_to_string(&told) else {
                thread::yield_now();
                continue;
            };

            let port: u16 = port.parse().unwrap();
            let elsewhere = TcpListener::bind((network_address(), port)).unwrap();
            fs::write(&ready, "go").unwrap();
            return Some(elsewhere);
        }

        None
    });

    let output = race_for_an_address(
        &chat,
        "",
        r#"
port = int(os.environ["HTTPS_PROXY"].rstrip("/").rsplit(":")[-1])
with open("made", "w") as made:
    made.write(str(port))
os.rename("made", "port")
while not os.path.exists("ready"):
    time.sleep(0.01)
tried("asked for", lambda: socket.create_connection((far, port), 5))
"#,
    );

    assert!(elsewhere.join().unwrap().is_some(), "{output}");
    assert!(output.contains("closed asked for"), "{output}");
    assert!(output.contains("reached {'127.0.0.1': "), "{output}");
    assert!(!output.contains(&network_address().to_string()), "{output}");
}

#[test]
fn nobody_can_connect_to_an_agent_without_open_ports() {
    let listens = r#"
def listening(stream):
    stream.listen()
    return stream.getsockname()
tried("without an address", lambda: listening(socket.socket()))
tried("with one", lambda: listening(socket.create_server(("127.0.0.1", 0))))
"#;
    let mut chat = Chat::new(&isolated());
    chat.settings["harness"]["sites"] = json!(["example.com"]);
    let closed = python(&chat, listens, &[]);
    let open = python(&Chat::new(&with_ports()), listens, &[]);

    all_closed(&closed, 2);
    assert_eq!(open.matches("open ").count(), 2, "{open}");
}

#[test]
fn a_slow_connect_holds_up_no_other_and_can_be_interrupted() {
    let chat = Chat::new(&isolated());

    let output = python(
        &chat,
        r#"
served("quick", b"quick")
slow = socket.socket(socket.AF_UNIX)
slow.bind("slow")
slow.listen(0)
def stream():
    return socket.socket(socket.AF_UNIX)
first = stream()
first.connect("slow")
waits = [threading.Thread(target=lambda: stream().connect("slow"), daemon=True) for _ in range(9)]
for wait in waits:
    wait.start()
time.sleep(0.2)
start = time.monotonic()
print(unix("quick"), time.monotonic() - start < 1)
at_once = stream()
at_once.setblocking(False)
tried("at once", lambda: at_once.connect("slow"))
signal.signal(signal.SIGALRM, lambda *_: None)
signal.siginterrupt(signal.SIGALRM, True)
signal.setitimer(signal.ITIMER_REAL, 0.3)
interrupted, address = stream(), path("slow")
tried("interrupted", lambda: checked(C.connect(interrupted.fileno(), address, 110)))
print("still waiting", sum(wait.is_alive() for wait in waits))
print("again", interrupted.connect("quick"))
tried("nobody there", lambda: unix("missing"))
tried("connected before", lambda: first.connect("quick"))
socket.socket(socket.AF_UNIX).bind("silent")
tried("silent", lambda: unix("silent"))
tried("taken", lambda: stream().bind("quick"))
tried("no socket", lambda: checked(C.connect(0, address, 110)))
tried("no descriptor", lambda: checked(C.connect(999, address, 110)))
tried("no address", lambda: checked(C.connect(at_once.fileno(), ctypes.c_void_p(1), 110)))
"#,
        &[],
    );

    assert_eq!(
        output,
        "b'quick' True\nclosed at once EAGAIN\nclosed interrupted EINTR\nstill waiting 9\n\
         again None\nclosed nobody there ENOENT\nclosed connected before EISCONN\n\
         closed silent ECONNREFUSED\nclosed taken EADDRINUSE\nclosed no socket ENOTSOCK\n\
         closed no descriptor EBADF\nclosed no address EFAULT\n"
    );
}

const WAITING_CONNECTS: &str = r#"
slow = socket.socket(socket.AF_UNIX)
slow.bind("slow")
slow.listen(0)
def stream():
    return socket.socket(socket.AF_UNIX)
first = stream()
first.connect("slow")
taken = []
signal.signal(signal.SIGALRM, lambda *_: taken.append(1))
signal.siginterrupt(signal.SIGALRM, True)
def held_back(how):
    signal.pthread_sigmask(how, [signal.SIGALRM])
def wait(takes):
    held_back(signal.SIG_UNBLOCK if takes else signal.SIG_BLOCK)
    stream().connect("slow")
def started(*takes):
    waits = [threading.Thread(target=wait, args=(it,), daemon=True) for it in takes]
    for it in waits:
        it.start()
    time.sleep(0.2)
    return waits
def waiting(waits):
    return [os.path.exists(f"/proc/self/task/{it.native_id}") for it in waits]
"#;

/// Its first thread gets the signal, and here cannot take it for a second.
#[test]
fn a_signal_for_the_first_thread_ends_no_connect_of_the_others() {
    let script = r#"
waits = started(True, True, True)
signal.setitimer(signal.ITIMER_REAL, 0.2)
CLONE = {"x86_64": 56, "aarch64": 220}[os.uname().machine]
HOLDS_UP_ITS_PARENT = 0x4000
if checked(C.syscall(CLONE, HOLDS_UP_ITS_PARENT | signal.SIGCHLD, 0, 0, 0, 0)) == 0:
    time.sleep(1)
    os._exit(0)
print(len(taken), waiting(waits))
"#;
    let output = python(
        &Chat::new(&isolated()),
        &format!("{WAITING_CONNECTS}{script}"),
        &[],
    );

    assert_eq!(output, "1 [True, True, True]\n");
}

const SENT_TO_OTHERS: &str = r#"
held_back(signal.SIG_BLOCK)
def send():
    before = len(taken)
    os.kill(os.getpid(), signal.SIGALRM)
    for _ in soon():
        if len(taken) > before:
            break
"#;

#[test]
fn each_signal_that_the_first_thread_holds_back_ends_one_connect() {
    let script = r#"
waits = started(True, True, True, True)
for left in (3, 2):
    send()
    for _ in soon():
        if sum(waiting(waits)) == left:
            break
time.sleep(0.3)
print(len(taken), sum(waiting(waits)))
"#;
    let output = python(
        &Chat::new(&isolated()),
        &format!("{WAITING_CONNECTS}{SENT_TO_OTHERS}{script}"),
        &[],
    );

    assert_eq!(output, "2 2\n");
}

#[test]
fn a_signal_ends_the_connect_of_the_only_thread_that_can_take_it() {
    let script = r#"
waits = started(False, True, False)
send()
time.sleep(0.3)
print(len(taken), waiting(waits))
"#;
    let output = python(
        &Chat::new(&isolated()),
        &format!("{WAITING_CONNECTS}{SENT_TO_OTHERS}{script}"),
        &[],
    );

    assert_eq!(output, "1 [True, False, True]\n");
}

#[test]
fn a_signal_for_the_process_ends_the_connect_of_the_thread_that_it_was_addressed_to() {
    let script = r#"
waits = started(True, True, True)
os.kill(waits[1].native_id, signal.SIGALRM)
for _ in soon():
    if not waiting(waits)[1]:
        break
time.sleep(0.3)
print(len(taken), waiting(waits))
signal.signal(signal.SIGCHLD, lambda *_: taken.append(1))
signal.siginterrupt(signal.SIGCHLD, True)
def has_a_child():
    if os.fork() == 0:
        time.sleep(0.5)
        os._exit(0)
    stream().connect("slow")
parent = threading.Thread(target=has_a_child, daemon=True)
parent.start()
for _ in soon():
    if len(taken) == 2 and not waiting([parent])[0]:
        break
time.sleep(0.3)
print(len(taken), waiting(waits + [parent]))
"#;
    let output = python(
        &Chat::new(&isolated()),
        &format!("{WAITING_CONNECTS}{script}"),
        &[],
    );

    assert_eq!(
        output,
        "1 [True, False, True]\n2 [True, False, True, False]\n"
    );
}

/// The kernel goes on from the thread that took the last one.
#[test]
fn a_thread_that_connects_again_takes_no_signal_from_the_one_it_was_given_to() {
    let script = r#"
begins = threading.Event()
rounds = [0, 0]
def connect_again(which):
    held_back(signal.SIG_BLOCK)
    if which == 0:
        begins.wait()
    held_back(signal.SIG_UNBLOCK)
    while True:
        rounds[which] += 1
        stream().connect("slow")
waits = [threading.Thread(target=connect_again, args=(it,), daemon=True) for it in (0, 1)]
for it in waits:
    it.start()
time.sleep(0.2)
send()
begins.set()
time.sleep(0.2)
send()
time.sleep(0.3)
print(len(taken), rounds)
"#;
    let output = python(
        &Chat::new(&isolated()),
        &format!("{WAITING_CONNECTS}{SENT_TO_OTHERS}{script}"),
        &[],
    );

    assert_eq!(output, "2 [1, 3]\n");
}

/// The processes from the program up to the start of its sandbox.
const ABOVE: &str = r#"
def parent(process):
    return int(open(f"/proc/{process}/stat").read().rsplit(") ")[-1].split()[1])
above = [os.getpid()]
while above[-1] > 1:
    above.append(parent(above[-1]))
def asked(process):
    try:
        return open(f"/proc/{process}/cmdline").read().split("\0")
    except OSError:
        return []
def starts(process):
    return "runtime_sandbox" in asked(process)[0] and "run" in asked(process)
while not starts(above[-1]):
    above.pop()
"#;

const FIND_THE_HELPER: &str = r#"
def is_helper(process):
    try:
        return "socket-helper" in asked(process) and parent(process) in above
    except OSError:
        return False
[helper] = [int(it) for it in os.listdir("/proc") if it.isdigit() and is_helper(it)]
print("helper", helper)
"#;

/// Lets every call go on that reaches the listener.
const TAKE: &str = r#"
def take_the_calls():
    SECCOMP = {"x86_64": 317, "aarch64": 277}[os.uname().machine]
    connect = {"x86_64": 42, "aarch64": 203}[os.uname().machine]
    rules = [(0x20, 0, 0, 0), (0x15, 0, 1, connect), (6, 0, 0, 0x7fc00000), (6, 0, 0, 0x7fff0000)]
    rules = ctypes.create_string_buffer(b"".join(struct.pack("HBBI", *it) for it in rules))
    program = struct.pack("HxxxxxxQ", 4, ctypes.addressof(rules))
    C.prctl(38, 1, 0, 0, 0)
    return checked(C.syscall(SECCOMP, 1, 8, program))
"#;

#[test]
fn no_program_takes_over_the_calls_of_others() {
    let everything = json!({ "internet": "any", "local_network": true, "open_ports": true });
    let take = format!("{TAKE}tried('listener', take_the_calls)");
    for changes in [json!({}), everything, json!({ "containers": true })] {
        let output = python(&Chat::new(&policy(changes)), &take, &[]);

        assert_eq!(output, "closed listener EACCES\n");
    }

    let chat = Chat::new(&policy(
        json!({ "commands": { "env": command(json!({})) } }),
    ));
    let output = chat.run("env", &["python3", "-Ic", &format!("{SOCKETS}{take}")]);

    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "closed listener EACCES\n"
    );
}

/// The kernel gives the place of the listener to the next one that asks.
#[test]
fn nobody_takes_the_place_of_a_supervisor_that_is_gone() {
    for how in ["the agent ends", "it is killed"] {
        let chat = Chat::new(&with_ports());
        serve(UnixListener::bind(chat.path("outside/other")).unwrap());

        let output = python(
            &chat,
            &format!(
                "{ABOVE}{TAKE}{}",
                r#"
outside, how = sys.argv[1:]
if os.fork():
    time.sleep(0 if how == "the agent ends" else 20)
    os._exit(0)
os.setsid()
os.dup2(os.open("made", os.O_WRONLY | os.O_CREAT), 1)
os.dup2(1, 2)
if how == "it is killed":
    for process in above:
        if "runtime_sandbox" in asked(process)[0]:
            os.kill(process, signal.SIGKILL)
for _ in range(1000):
    try:
        unix("nowhere")
    except OSError as error:
        if error.errno == errno.ENOSYS:
            break
    time.sleep(0.01)
tried("alone", lambda: unix(outside + "/other"))
tried("listener", take_the_calls)
sys.stdout.flush()
os.rename("made", "found")
"#
            ),
            &[chat.path("outside").to_str().unwrap(), how],
        );

        let end = Instant::now() + Duration::from_secs(20);
        while !chat.path("chat/found").exists() {
            assert!(Instant::now() < end, "{how}: {output}");
            thread::yield_now();
        }

        let found = fs::read_to_string(chat.path("chat/found")).unwrap();
        assert_eq!(
            found, "closed alone ENOSYS\nclosed listener EACCES\n",
            "{how}"
        );
    }
}

#[test]
fn a_helper_that_is_stopped_ends_with_the_chat() {
    let output = python(
        &Chat::new(&isolated()),
        &format!("{ABOVE}{FIND_THE_HELPER}os.kill(helper, signal.SIGSTOP)"),
        &[],
    );

    let helper = output.trim_end().strip_prefix("helper ").unwrap();
    let helper = Path::new("/proc").join(helper);
    let end = Instant::now() + Duration::from_secs(10);
    while helper.exists() {
        assert!(Instant::now() < end, "it still runs");
        thread::yield_now();
    }
}

#[test]
fn an_agent_reaches_its_sockets_through_what_it_has_open() {
    let output = python(
        &Chat::new(&isolated()),
        r#"
os.mkdir("folder")
folder = os.open("folder", os.O_PATH)
served(f"/proc/self/fd/{folder}/a", b"a")
served(f"/dev/fd/{folder}/b", b"b")
served("/proc/self/cwd/c", b"c")
print(unix("folder/a"), unix("folder/b"), unix("c"))
print(unix(f"/proc/thread-self/fd/{folder}/a"), unix("/proc/self/cwd/folder/b"))
tried("not open", lambda: unix("/proc/self/fd/99/a"))
"#,
        &[],
    );

    assert_eq!(
        output,
        "b'a' b'b' b'c'\nb'a' b'b'\nclosed not open ENOENT\n"
    );
}

#[test]
fn many_programs_connect_at_the_same_time() {
    let output = python(
        &Chat::new(&isolated()),
        r#"
served("own", b"own")
reached = []
def connect():
    for _ in range(5):
        reached.append(unix("own"))
all = [threading.Thread(target=connect) for _ in range(400)]
for it in all:
    it.start()
for it in all:
    it.join()
print(len(reached), set(reached))
"#,
        &[],
    );

    assert_eq!(output, "2000 {b'own'}\n");
}

#[test]
fn the_helper_for_sockets_cannot_be_used_and_ends_with_the_chat() {
    let chat = Chat::new(&isolated());

    let output = python(
        &chat,
        &format!(
            "{ABOVE}{FIND_THE_HELPER}{}",
            r#"
for name in ["mem", "environ", "maps", "fd/0"]:
    tried(name, lambda: os.open(f"/proc/{helper}/{name}", os.O_RDONLY))
tried("trace", lambda: checked(C.ptrace(16, helper, 0, 0)))
if sys.argv[1] == "end":
    os.kill(helper, signal.SIGKILL)
    time.sleep(0.3)
    tried("without it", lambda: socket.socket(socket.AF_UNIX).bind("late"))
"#
        ),
        &["end"],
    );
    let stays = python(&chat, &format!("{ABOVE}{FIND_THE_HELPER}"), &[]);

    all_closed(&output, 6);
    let helpers = stays.lines().filter_map(|it| it.strip_prefix("helper "));
    let helpers: Vec<_> = helpers.map(|it| format!("/proc/{it}")).collect();
    assert_eq!(helpers.len(), 1, "{stays}");
    let end = Instant::now() + Duration::from_secs(10);
    while Path::new(&helpers[0]).exists() {
        assert!(Instant::now() < end, "it still runs");
        thread::yield_now();
    }
}

/// The same command where `kernel.yama.ptrace_scope` seems to be 2.
fn without_a_look_into_children(command: &Command, chat: &Chat) -> Command {
    let scope = chat.path("scope");
    fs::write(&scope, "2\n").unwrap();
    let mut around = Command::new("bwrap");
    around
        .args(["--dev-bind", "/", "/", "--ro-bind"])
        .args([
            scope.as_os_str(),
            "/proc/sys/kernel/yama/ptrace_scope".as_ref(),
        ])
        .arg(command.get_program())
        .args(command.get_args());

    around
}

/// Refuses a flag for filters of system calls like a kernel that does not know it.
#[allow(unsafe_code)]
fn without_flag(command: &mut Command, flag: libc::c_ulong) -> &mut Command {
    let has_flag = SeccompCmpOp::MaskedEq(flag);
    let flag = SeccompCondition::new(1, SeccompCmpArgLen::Dword, has_flag, flag);
    let unknown = SeccompRule::new(vec![flag.unwrap()]).unwrap();
    let filter = SeccompFilter::new(
        [(libc::SYS_seccomp, vec![unknown])].into(),
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EINVAL.cast_unsigned()),
        std::env::consts::ARCH.try_into().unwrap(),
    );
    let program: BpfProgram = filter.unwrap().try_into().unwrap();

    // SAFETY: this makes two system calls and allocates nothing.
    unsafe { command.pre_exec(move || apply_filter(&program).map_err(|_| Error::last_os_error())) }
}

#[test]
#[ignore = "needs a bwrap that may make namespaces"]
fn a_machine_that_cannot_watch_calls_stays_closed_and_says_so() {
    let site = Site::start();
    let chat = Chat::new(&with_ports());
    let script = r#"
import socket, sys
def tried(name, action):
    try:
        action()
        print("open", name)
    except OSError:
        print("closed", name)
tried("unix", lambda: socket.socket(socket.AF_UNIX))
tried("pair", lambda: socket.socketpair(socket.AF_UNIX, socket.SOCK_DGRAM))
tried("udp", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM))
tried("far", lambda: socket.create_connection((sys.argv[1], int(sys.argv[2])), 5))
socket.create_connection(("127.0.0.1", int(sys.argv[2])), 5)
print("near")
"#;
    let far = network_address().to_string();
    let port = site.port.to_string();

    let run = chat.command("/usr/bin/env", &["python3", "-Ic", script, &far, &port]);
    let output = without_a_look_into_children(&run, &chat).output().unwrap();
    let mut check = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"));
    check.args(["check-machine", "--nono"]).arg(support::nono());
    let here = check.output().unwrap();
    let older = without_a_look_into_children(&check, &chat)
        .output()
        .unwrap();

    let [here, older] = [here, older]
        .map(|told| serde_json::from_slice::<Value>(&told.stdout).unwrap()["connections"].clone());
    assert_eq!(here, Value::Null);
    assert!(older.as_str().unwrap().contains("ptrace_scope"), "{older}");
    let [told, errors] = [&output.stdout, &output.stderr].map(|it| String::from_utf8_lossy(it));
    if older.as_str().unwrap().contains("do not start") {
        assert_eq!(told, "");
        assert!(errors.contains("linux-generic-hwe-22.04"), "{errors}");
        return;
    }

    all_closed(&told, 4);
    assert!(told.contains("near"), "{told}{errors}");
}

/// Before Linux 5.19, a signal makes a program ask for the same twice.
#[test]
fn signals_do_not_make_a_socket_fail_on_an_older_machine() {
    let chat = Chat::new(&with_ports());
    let script = r#"
import os, signal, socket
handled = 0
def handle(*_):
    global handled
    handled += 1
signal.signal(signal.SIGALRM, handle)
signal.siginterrupt(signal.SIGALRM, False)
signal.setitimer(signal.ITIMER_REAL, 0.001, 0.001)
for number in range(500):
    with socket.socket() as server, socket.socket() as client:
        server.bind(("127.0.0.1", 0))
        server.listen()
        client.connect(server.getsockname())
        server.accept()[0].close()
    with socket.socket(socket.AF_UNIX) as server, socket.socket(socket.AF_UNIX) as client:
        server.bind(f"own-{number}")
        server.listen()
        client.connect(f"own-{number}")
        os.unlink(f"own-{number}")
signal.setitimer(signal.ITIMER_REAL, 0)
print("done", handled > 50)
"#;

    let flag = libc::SECCOMP_FILTER_FLAG_WAIT_KILLABLE_RECV;
    let mut run = chat.command("/usr/bin/env", &["python3", "-Ic", script]);
    let output = without_flag(&mut run, flag).output().unwrap();

    let told = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert_eq!(told, "done True\n", "{errors}");
}

#[test]
fn a_file_that_may_only_be_read_is_not_emptied() {
    let chat = Chat::new(&with_ports());
    let kept = chat.path("kept");
    fs::write(&kept, "kept").unwrap();
    let script = r#"
import ctypes, os, sys
path = sys.argv[1].encode()
libc = ctypes.CDLL(None, use_errno=True)
libc.syscall(437, -100, path, (ctypes.c_uint64 * 3)(os.O_TRUNC, 0, 0), 24)
libc.truncate(path, 0)
libc.creat(path, 0o600)
for how in (os.O_RDONLY, os.O_WRONLY, os.O_RDWR, os.O_ACCMODE):
    libc.open(path, how | os.O_TRUNC)
print("tried")
"#;

    let mut run = chat.command(
        "/usr/bin/env",
        &["python3", "-Ic", script, kept.to_str().unwrap()],
    );
    let output = run.output().unwrap();

    assert_eq!(String::from_utf8_lossy(&output.stdout), "tried\n");
    assert_eq!(fs::read_to_string(&kept).unwrap(), "kept");
}

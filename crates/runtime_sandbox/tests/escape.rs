//! Tries to get out of a sandbox from the inside.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    io::Read,
    net::IpAddr,
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::Path,
    process::{Command, Stdio},
};

use serde_json::json;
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
    assert!(output.contains("not permitted"), "{output}");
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
fn an_agent_without_command_rules_gets_no_unix_socket() {
    let chat = Chat::new(&policy(json!({ "files": "whole_machine" })));

    let output = chat.shell(
        "python3 -Ic '
import ctypes, socket
def tried(name, action):
    try:
        action()
        print(\"open\", name)
    except OSError:
        print(\"closed\", name)
unix = socket.AF_UNIX
kinds = [socket.SOCK_STREAM, socket.SOCK_DGRAM, socket.SOCK_SEQPACKET]
for kind in kinds:
    tried(\"socket\", lambda: socket.socket(unix, kind))
for kind in [socket.SOCK_DGRAM, socket.SOCK_RAW, socket.SOCK_DGRAM | socket.SOCK_CLOEXEC]:
    tried(\"datagram pair\", lambda: socket.socketpair(unix, kind))
ring = ctypes.CDLL(None).syscall(425, 8, ctypes.create_string_buffer(120))
print(\"closed ring\" if ring < 0 else \"open ring\")
first, second = socket.socketpair()
first.send(b\"works\")
print(\"a pair of streams\", second.recv(5))
'",
    );

    assert_eq!(output.matches("closed").count(), 7, "{output}");
    assert!(!output.contains("open"), "{output}");
    assert!(output.contains("a pair of streams b'works'"), "{output}");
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

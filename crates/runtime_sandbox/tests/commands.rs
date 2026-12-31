//! What a command rule gives its command, and keeps from the agent.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs::{self, Permissions},
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use support::{Chat, command, isolated, network_address, policy, token_login};

const TOKEN: &str = "ghp_0123456789madeup";

/// Answers with the headers it was sent.
const ECHO: &str = "https://postman-echo.com";

#[test]
#[ignore = "sends a made-up login to a public echo service"]
fn a_command_uses_a_login_that_the_agent_cannot_see() {
    let folder = tempfile::tempdir().unwrap();
    let token = folder.path().join("token");
    fs::write(&token, TOKEN).unwrap();
    let mut login = token_login(json!({ "file": token }));
    login["token"]["address"] = json!(ECHO);
    login["token"]["other_requests"] = json!("deny");
    login["token"]["requests"] = json!([
        { "method": "GET", "path": "/**", "rule": "allow" },
        { "method": "POST", "path": "/post", "rule": "ask" },
    ]);
    let curl = command(json!({ "login": login }));
    let policy = policy(json!({ "commands": { "curl": curl } }));
    let chat = Chat::answering(&policy, r#"{"allow":true}"#);
    // curl reads its own configuration, so the placeholder never crosses a command line.
    fs::write(
        chat.path("chat/login"),
        "variable = %SERVICE_TOKEN\nexpand-header = \"Authorization: token {{SERVICE_TOKEN}}\"\n",
    )
    .unwrap();

    let agent = chat.shell(&format!(
        "echo seen=[$SERVICE_TOKEN]; cat {}; /usr/bin/curl --version; \
         python3 -Ic 'import urllib.request; print(urllib.request.urlopen(\"{ECHO}/get\").read())'",
        token.display(),
    ));
    assert!(agent.contains("seen=[]"), "{agent}");
    assert!(!agent.contains(TOKEN), "{agent}");
    assert!(
        !agent.contains("libcurl"),
        "the full path is closed: {agent}"
    );
    assert!(!agent.contains(r#""headers""#), "{agent}");

    let request = |method: &str, path: &str| {
        chat.shell(&format!(
            "curl -sS --max-time 20 -K login -w ' %{{http_code}}' -X {method} {ECHO}{path}"
        ))
    };
    let allowed = request("GET", "/get");
    assert!(allowed.contains(&format!("token {TOKEN}")), "{allowed}");
    assert!(chat.questions.lock().unwrap().is_empty());
    let asked = request("POST", "/post");
    assert!(asked.contains(&format!("token {TOKEN}")), "{asked}");
    let denied = request("DELETE", "/delete");
    assert!(denied.contains("403"), "{denied}");
    assert_eq!(
        *chat.questions.lock().unwrap(),
        [json!({ "login": {
            "command": "curl", "method": "POST", "address": ECHO, "path": "/post",
        } })]
    );
}

#[test]
fn a_login_that_is_missing_does_not_stop_the_chat() {
    let login = token_login(json!({ "file": "/nowhere/token" }));
    let curl = command(json!({ "login": login }));
    let chat = Chat::new(&policy(json!({ "commands": { "curl": curl } })));

    let output = chat.shell("curl -sS --max-time 9 https://service.invalid/; echo still-here");

    assert!(output.contains("still-here"), "{output}");
}

/// The program runs once when the chat starts, and once when the command needs the login.
#[test]
fn a_login_program_loads_nothing_that_an_agent_planted() {
    let mut chat = Chat::new(&policy(json!({})));
    let ran_in = chat.path("outside/ran_in");
    let attacked = chat.path("outside/attacked");
    let script = format!(
        "pwd >> '{}'; if [ -e planted ]; then . ./planted; fi; echo {TOKEN}",
        ran_in.display()
    );
    let login = token_login(json!({ "command": ["sh", "-c", script] }));
    chat.settings["policy"]["commands"] = json!({ "curl": command(json!({ "login": login })) });
    let in_the_chats_folder = |script: &str| {
        chat.command("/bin/sh", &["-c", script])
            .current_dir(chat.path("chat"))
            .output()
            .unwrap()
    };

    let planting = format!("echo \"touch '{}'\" > planted", attacked.display());
    in_the_chats_folder(&planting);
    assert!(chat.path("chat/planted").exists());
    fs::remove_file(&ran_in).unwrap();
    let output = in_the_chats_folder("curl -sS --max-time 9 https://service.invalid/");

    let ran_in = fs::read_to_string(ran_in).unwrap();
    let folders: Vec<&str> = ran_in.lines().collect();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!attacked.exists(), "{folders:?}");
    assert!(folders.len() > 1, "{folders:?} {errors}");
    assert!(folders.iter().all(|folder| *folder == "/"), "{folders:?}");
}

#[test]
fn a_program_for_the_agents_own_login_loads_nothing_that_it_planted() {
    let mut chat = Chat::new(&isolated());
    let ran_in = chat.path("outside/ran_in");
    let attacked = chat.path("outside/attacked");
    let script = format!(
        "pwd >> '{}'; if [ -e planted ]; then . ./planted; fi; echo {TOKEN}",
        ran_in.display()
    );
    let login = token_login(json!({ "command": ["/bin/sh", "-c", script] }));
    chat.settings["harness"]["logins"] = json!([login["token"]]);

    let output = chat.shell(&format!(
        "echo \"touch '{}'\" > planted; curl -sS --max-time 9 https://service.invalid/",
        attacked.display()
    ));

    let ran_in = fs::read_to_string(ran_in).unwrap_or_default();
    assert!(chat.path("chat/planted").exists(), "{output}");
    assert!(!attacked.exists(), "{ran_in}");
    assert!(!ran_in.is_empty(), "{output}");
    assert!(ran_in.lines().all(|folder| folder == "/"), "{ran_in}");
}

#[test]
fn an_agent_that_sees_everything_does_not_see_a_login() {
    let mut chat = Chat::new(&policy(json!({
        "files": "read_only_outside_folder", "environment": "all",
    })));
    let from_file = command(json!({
        "login": token_login(json!({ "file": chat.path("outside/secret.txt") })),
    }));
    let from_variable = command(json!({
        "environment": ["REAL_TOKEN"],
        "login": token_login(json!({ "variable": "REAL_TOKEN" })),
    }));
    chat.settings["policy"]["commands"] = json!({ "curl": from_file, "env": from_variable });
    fs::write(chat.path("outside/other.txt"), "visible").unwrap();

    let script = format!(
        "cat {0}/other.txt; cat {0}/secret.txt; export; env",
        chat.path("outside").display()
    );
    let output = chat
        .command("/bin/sh", &["-c", &script])
        .env("REAL_TOKEN", TOKEN)
        .env("OTHER", "shown")
        .output()
        .unwrap();

    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("visible"), "{output}");
    assert!(output.contains("shown"), "{output}");
    assert!(!output.contains("made-up secret"), "{output}");
    assert!(!output.contains(TOKEN), "{output}");
}

#[test]
fn only_the_agent_sees_what_its_harness_sets() {
    let mut chat = Chat::new(&policy(
        json!({ "commands": { "env": command(json!({})) } }),
    ));
    chat.settings["harness"] = json!({ "environment": ["MADE_UP_SETTING"] });

    let output = chat
        .command("/bin/sh", &["-c", "export; echo --; env"])
        .env("MADE_UP_SETTING", r#"{"key":"for the agent"}"#)
        .env("MADE_UP_SETTING_TOO", "for nobody")
        .output()
        .unwrap();

    let output = String::from_utf8_lossy(&output.stdout);
    let (agent, command) = output.split_once("--\n").unwrap();
    assert!(agent.contains(r#"{"key":"for the agent"}"#), "{output}");
    assert!(command.contains("PATH="), "{output}");
    assert!(!command.contains("for the agent"), "{output}");
    assert!(!output.contains("for nobody"), "{output}");
}

#[test]
fn an_apps_variables_reach_the_agent_and_the_commands_that_name_them() {
    let mut chat = Chat::new(&policy(json!({ "commands": {
        "env": command(json!({})),
        "printenv": command(json!({ "environment": ["FROM_APP"] })),
    } })));
    chat.settings["harness"] = json!({ "environment": ["MADE_UP_SETTING"] });
    let tools = chat.path("chat/tools");
    fs::create_dir(&tools).unwrap();
    fs::write(
        tools.join("greet"),
        "#!/bin/sh\necho from the path of the app\n",
    )
    .unwrap();
    fs::set_permissions(tools.join("greet"), Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:/usr/bin:/bin", tools.display());

    let output = chat
        .command(
            "/bin/sh",
            &["-c", "export; greet; echo --; env; echo --; printenv"],
        )
        .env("MADE_UP_SETTING", "of the machine")
        .env("MYCELIUM_RUNTIME_GIVEN_MADE_UP_SETTING", "of the app")
        .env("MYCELIUM_RUNTIME_GIVEN_FROM_APP", TOKEN)
        .env("MYCELIUM_RUNTIME_GIVEN_PATH", path)
        .output()
        .unwrap();

    let output = String::from_utf8_lossy(&output.stdout);
    let [agent, unnamed, named] = output.split("--\n").collect::<Vec<_>>()[..] else {
        panic!("{output}");
    };
    assert!(agent.contains(TOKEN), "{output}");
    assert!(agent.contains("of the app"), "{output}");
    assert!(agent.contains("from the path of the app"), "{output}");
    assert!(!output.contains("of the machine"), "{output}");
    assert!(!output.contains("MYCELIUM_RUNTIME_GIVEN_"), "{output}");
    assert!(unnamed.contains("PATH="), "{output}");
    assert!(!unnamed.contains(TOKEN), "{output}");
    assert!(!unnamed.contains("tools"), "{output}");
    assert!(named.contains(TOKEN), "{output}");
    let private = chat.settings["private_folder"].as_str().unwrap();
    let written = Command::new("grep").args(["-rqF", TOKEN, private]).status();
    assert_eq!(written.unwrap().code(), Some(1));
}

#[test]
fn ssh_reaches_only_the_sites_in_its_rule() {
    let listener = TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, greetings) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut greeting = [0; 7];
            stream.unwrap().read_exact(&mut greeting).unwrap();
            sender.send(greeting).unwrap();
        }
    });
    let host = network_address();
    let ssh = |sites: Value| {
        let commands = json!({ "ssh": command(json!({ "sites": sites })) });
        let chat = Chat::new(&policy(
            json!({ "local_network": true, "commands": commands }),
        ));

        chat.shell(&format!("ssh -F none -p {port} {host} true; echo finished"))
    };

    let other = ssh(json!(["git.example.com"]));
    assert!(other.contains("finished"), "{other}");
    assert!(greetings.try_recv().is_err(), "{other}");

    let listed = ssh(json!([host.to_string()]));
    let greeting = greetings.recv_timeout(Duration::from_secs(5));
    assert_eq!(greeting.ok().as_ref(), Some(b"SSH-2.0"), "{listed}");
}

#[test]
fn a_command_runs_only_for_those_its_rule_names() {
    let commands = json!({
        "id": command(json!({ "run_by": [] })),
        "whoami": command(json!({ "run_by": [{ "command": "env" }] })),
        "env": command(json!({})),
    });
    let chat = Chat::new(&policy(json!({ "commands": commands })));

    let output = chat.shell("id; whoami; echo --; env whoami; uname; env id");

    let name = String::from_utf8(Command::new("whoami").output().unwrap().stdout).unwrap();
    let (direct, through_env) = output.split_once("--\n").unwrap();
    assert!(!direct.contains("uid="), "{output}");
    assert!(!direct.lines().any(|line| line == name.trim()), "{output}");
    assert!(through_env.contains(name.trim()), "{output}");
    assert!(!through_env.contains("uid="), "{output}");
    assert!(
        through_env.contains("Linux"),
        "a command without a rule runs: {output}"
    );
}

#[test]
fn a_command_works_like_the_real_one() {
    let chat = Chat::new(&policy(json!({ "commands": {
        "cat": command(json!({ "chat_folder": "change" })),
        "printf": command(json!({})),
        "python3": command(json!({ "environment": ["GREETING"] })),
        "sh": command(json!({})),
    } })));
    fs::create_dir(chat.path("chat/sub")).unwrap();

    let output = chat.shell(
        r#"
        cd sub
        echo 'from a file' > file
        cat file
        printf '1\n2\n3\n' | while read number; do printf "line %s\n" $number; done
        printf '%s|' 'two words' '' -- "it's"; echo
        echo piped | cat - | tr a-z A-Z
        cat -- ../inside.txt > copy; cat < copy; echo
        cat missing 2> errors; echo "code $?"; wc -l < errors
        GREETING=hello OTHER=no python3 -Ic 'import os, sys
print(os.environ.get("GREETING"), os.environ.get("OTHER"), os.path.basename(os.getcwd()))
sys.exit(7)'
        echo "code $?"
        umask 027; python3 -Ic 'import os; print(oct(os.umask(0)))'
        sh -c 'kill -9 $$'; echo "code $?"
        "#,
    );

    assert_eq!(
        output,
        "from a file\nline 1\nline 2\nline 3\ntwo words||--|it's|\nPIPED\ninside\n\
         code 1\n1\nhello None sub\ncode 7\n0o27\ncode 137\n"
    );
}

#[test]
fn a_command_with_a_rule_gets_no_unix_socket() {
    let chat = Chat::new(&policy(
        json!({ "commands": { "env": command(json!({})) } }),
    ));

    let output = chat.shell(
        "try='python3 -Ic \"import socket; socket.socket(socket.AF_UNIX); print(\\\"open\\\")\"'; \
         eval $try; eval env $try",
    );

    assert_eq!(output.matches("PermissionError").count(), 1, "{output}");
    assert_eq!(output.matches("open\n").count(), 1, "{output}");
}

#[test]
fn a_command_ends_with_whoever_started_it() {
    let read = json!({ "chat_folder": "read" });
    let with_a_site = json!({ "chat_folder": "read", "sites": ["example.com"] });
    let direct = "cat input > /dev/null";
    let detached = "env sh -c 'setsid cat input > /dev/null & wait'";
    let below_another = "env sh -c 'setsid sh -c \"cat input > /dev/null & wait\" & wait'";
    // Each process starts the next one and ends: 200 in all, for four seconds.
    let chain = r#"env python3 -Ic '
import os, time
os.open("input", os.O_RDONLY)
if os.fork(): time.sleep(9); os._exit(0)
os.setsid()
for _ in range(200):
    time.sleep(0.02)
    if os.fork(): os._exit(0)
open("survived", "w")
'"#;
    let killed = "kill -9 $!; read line < done";
    let chat_ends = "read line < done";
    for (rule, command_line, end) in [
        (&read, direct, killed),
        (&read, direct, chat_ends),
        (&with_a_site, direct, killed),
        (&with_a_site, direct, chat_ends),
        (&read, detached, killed),
        (&with_a_site, detached, chat_ends),
        (&read, below_another, killed),
        (&json!({ "chat_folder": "change" }), chain, killed),
    ] {
        let name = command_line.split(' ').next().unwrap();
        let chat = Chat::new(&policy(
            json!({ "commands": { name: command(rule.clone()) } }),
        ));
        let folder = chat.path("chat");
        let made = Command::new("mkfifo")
            .args(["input", "started", "done"].map(|name| folder.join(name)))
            .status();
        assert!(made.unwrap().success());
        // The subshell becomes the stand-in, so that is what `kill` ends.
        let script = format!("(exec {command_line}) & read line < started; {end}");
        let mut agent = chat.command("/bin/sh", &["-c", &script]).spawn().unwrap();
        let open = |name: &str| fs::File::options().write(true).open(folder.join(name));
        let mut input = open("input").unwrap();
        writeln!(open("started").unwrap(), "go").unwrap();
        if end == chat_ends {
            agent.kill().unwrap();
        }

        while input.write_all(b"x").is_ok() {}

        if end == killed {
            writeln!(open("done").unwrap(), "go").unwrap();
        }

        agent.wait().unwrap();
        assert!(!folder.join("survived").exists());
    }
}

/// Defines `ask` for a script that talks to the commands as a stand-in does.
const ASK: &str = r#"
import ctypes, json, os, shutil, socket
folder = os.path.dirname(shutil.which("uname"))
access = json.load(open(folder + "/access.json"))
ctypes.CDLL(None).prctl(0x59616d61, ctypes.c_ulong(access["server"]), 0, 0, 0)
def ask(token, process):
    connection = socket.create_connection(("127.0.0.1", access["port"]))
    call = {"arguments": [], "folder": "/", "environment": [], "umask": 18}
    request = {"token": token, "command": "uname", "process": process,
               "connection": connection.fileno(), "call": call}
    connection.sendall(json.dumps(request).encode() + b"\n")
    print(connection.makefile().readline().strip(), flush=True)
"#;

#[test]
fn only_a_stand_in_lends_its_files() {
    let chat = Chat::new(&policy(
        json!({ "commands": { "uname": command(json!({})) } }),
    ));
    let asks = format!(
        r#"{ASK}
ask(access["token"], os.getpid())
ask(access["token"], os.getppid())
ask(access["token"], access["server"])
ask("0" * 64, os.getpid())
"#
    );
    fs::write(chat.path("chat/ask.py"), asks).unwrap();

    let output = chat.shell("python3 -I ask.py; echo --; uname");

    let (asked, stand_in) = output.split_once("--\n").unwrap();
    assert_eq!(asked.matches("uname cannot use").count(), 3, "{output}");
    assert!(asked.contains("unknown caller"), "{output}");
    assert!(!asked.contains("Linux"), "{output}");
    assert_eq!(stand_in, "Linux\n");
}

#[test]
fn a_command_cannot_lend_its_place_to_the_agent() {
    let chat = Chat::new(&policy(json!({ "commands": {
        "env": command(json!({})),
        "whoami": command(json!({ "run_by": [{ "command": "env" }] })),
    } })));
    let name = String::from_utf8(Command::new("whoami").output().unwrap().stdout).unwrap();
    let program = env!("CARGO_BIN_EXE_runtime_sandbox");

    let output = chat.shell(&format!(
        "env whoami; echo --; mkdir stolen; \
         env sh -c 'cat \"${{PATH%%:*}}/access.json\"' > stolen/access.json; \
         echo tokens $(grep -c token stolen/access.json); \
         '{program}' stand-in stolen whoami --"
    ));

    let (through_env, stolen) = output.split_once("--\n").unwrap();
    assert_eq!(through_env, name, "{output}");
    assert!(stolen.contains("tokens 1"), "{output}");
    assert!(stolen.contains("only env itself"), "{output}");
    assert!(!stolen.contains(name.trim()), "{output}");
}

#[test]
fn a_chat_starts_again_in_the_same_private_folder() {
    let chat = Chat::new(&policy(
        json!({ "commands": { "uname": command(json!({})) } }),
    ));

    assert_eq!(chat.shell("uname"), "Linux\n");
    assert_eq!(chat.shell("uname"), "Linux\n");
}

#[test]
fn a_rule_that_is_gone_leaves_the_ordinary_program() {
    let mut chat = Chat::new(&policy(
        json!({ "commands": { "uname": command(json!({})) } }),
    ));
    let private = chat.settings["private_folder"].as_str().unwrap().to_owned();
    let stand_in = Path::new(&private).join("agent/uname");

    chat.shell("uname");
    assert!(stand_in.exists());
    chat.settings["policy"]["commands"] = json!({ "id": command(json!({})) });

    assert_eq!(chat.shell("uname"), "Linux\n");
    assert!(!stand_in.exists());
}

#[test]
fn a_command_that_was_given_a_connection_does_not_vouch_for_it() {
    let chat = Chat::new(&policy(json!({ "commands": {
        "env": command(json!({})),
        "uname": command(json!({ "run_by": [{ "command": "env" }] })),
        "bash": command(json!({ "run_by": [{ "command": "env" }] })),
    } })));
    let asks = r#"
import json, os, shutil, socket, subprocess
token = subprocess.run(["env", "sh", "-c", "cat \"${PATH%%:*}/access.json\""],
                       stdout=subprocess.PIPE).stdout
access = json.loads(token)
for holds, number in [
    ("exec 9<&0; echo $$; echo ready; exec sleep 5", 9),
    ("echo $$; exec bash -c 'echo ready; sleep 5'", 0),
]:
    connection = socket.create_connection(("127.0.0.1", access["port"]))
    holder = subprocess.Popen(["env", "sh", "-c", holds],
                              stdin=connection, stdout=subprocess.PIPE)
    process = int(holder.stdout.readline())
    print(holder.stdout.readline().decode().strip())
    call = {"arguments": [], "folder": "/", "environment": [], "umask": 18}
    request = {"token": access["token"], "command": "uname", "process": process,
               "connection": number, "call": call}
    connection.sendall(json.dumps(request).encode() + b"\n")
    print(connection.makefile().readline().strip())
    holder.kill()
"#;
    fs::write(chat.path("chat/ask.py"), asks).unwrap();

    let output = chat.shell("env uname; echo --; python3 -I ask.py");

    let (through_env, given) = output.split_once("--\n").unwrap();
    assert_eq!(through_env, "Linux\n", "{output}");
    assert_eq!(given.matches("ready").count(), 2, "{output}");
    assert_eq!(given.matches("uname cannot use").count(), 2, "{output}");
}

#[test]
fn the_agent_does_not_see_how_a_command_asks_for_another() {
    let chat = Chat::new(&policy(json!({ "commands": {
        "env": command(json!({})),
        "whoami": command(json!({ "run_by": [{ "command": "env" }] })),
    } })));
    let commands = Path::new(chat.settings["private_folder"].as_str().unwrap()).join("commands");

    let output = chat.shell(&format!(
        "cat '{}/env/access.json'; env cat '{0}/whoami/access.json'; echo finished",
        commands.display()
    ));

    assert!(commands.join("env/access.json").exists());
    assert!(!output.contains("token"), "{output}");
    assert!(output.contains("finished"), "{output}");
}

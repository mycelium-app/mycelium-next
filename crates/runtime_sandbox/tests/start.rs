//! What stands between a caller and the agent it starts.
#![allow(clippy::unwrap_used)]

mod support;

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{fs::symlink, net::UnixListener, process::ExitStatusExt},
    process::{Command, Stdio},
};

use serde_json::json;
use support::{
    Chat, command, first_child, isolated, policy, program, token_login,
    until_it_can_be_asked_to_end,
};

fn refused(chat: &Chat, reason: &str) {
    let output = chat.run("/bin/echo", &["started"]);

    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{error}");
    assert!(output.stdout.is_empty(), "{error}");
    assert!(error.contains(reason), "{error}");
}

#[test]
fn an_unknown_rule_is_named_and_nothing_starts() {
    refused(
        &Chat::new(&policy(json!({ "clipboard": false }))),
        "clipboard",
    );
}

#[test]
fn settings_are_found_from_the_callers_folder() {
    let chat = Chat::new(&isolated());
    fs::write(chat.path("server/settings.json"), chat.settings.to_string()).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_runtime_sandbox"))
        .args(["run", "settings.json", "--", "/bin/echo", "started"])
        .current_dir(chat.path("server"))
        .output()
        .unwrap();

    let error = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.stdout, b"started\n", "{error}");
}

#[test]
fn a_missing_rule_is_named_and_nothing_starts() {
    let mut incomplete = isolated();
    incomplete.as_object_mut().unwrap().remove("containers");

    refused(&Chat::new(&incomplete), "containers");

    let mut incomplete = isolated();
    incomplete.as_object_mut().unwrap().remove("processes");
    refused(&Chat::new(&incomplete), "processes");
}

#[test]
fn an_unknown_value_is_named_and_nothing_starts() {
    refused(&Chat::new(&policy(json!({ "internet": "slow" }))), "slow");
}

#[test]
fn a_site_that_would_never_match_is_refused() {
    let sites = json!({ "internet": "listed", "sites": { "https://example.com": "deny" } });

    refused(&Chat::new(&policy(sites)), "sites");
}

#[test]
fn a_folder_that_holds_runtimes_files_is_refused() {
    let mut chat = Chat::new(&isolated());
    chat.settings["policy"]["extra_folders"] =
        json!({ chat.root.path().to_str().unwrap(): "read" });

    refused(&chat, "extra_folders");
}

#[test]
fn a_chats_folder_that_holds_or_is_in_runtimes_own_is_refused() {
    let mut chat = Chat::new(&isolated());
    let private = chat.path("server/private");
    fs::create_dir_all(private.join("tmp/chat")).unwrap();
    chat.settings["private_folder"] = json!(private);
    for (folder, reason) in [
        (chat.root.path().to_owned(), "holds"),
        (chat.path("server"), "holds"),
        (private.join("tmp/chat"), "is in the private folder"),
    ] {
        chat.settings["folder"] = json!(folder);

        refused(
            &chat,
            &format!("\"folder\" cannot be enforced: {}", folder.display()),
        );
        refused(&chat, reason);
    }
}

#[test]
fn a_folder_that_is_a_link_is_refused() {
    let mut chat = Chat::new(&isolated());
    symlink(chat.path("outside"), chat.path("link")).unwrap();
    chat.settings["folder"] = json!(chat.path("link"));

    refused(&chat, "Start the chat there");
}

#[test]
fn a_folder_that_is_replaced_during_the_start_is_noticed() {
    for files in ["folder_only", "whole_machine"] {
        let policy = policy(json!({ "files": files }));
        for replaced_by in ["server", "server/logins"] {
            let mut chat = Chat::new(&policy);
            fs::create_dir(chat.path("server/logins")).unwrap();
            chat.before_nono(&format!(
                "mv '{0}/chat' '{0}/old'; ln -s '{0}/{replaced_by}' '{0}/chat'",
                chat.root.path().display()
            ));

            refused(&chat, "was replaced during the start");
        }
    }
}

#[test]
fn a_chat_starts_although_something_it_found_is_gone() {
    for files in ["whole_machine", "read_only_outside_folder"] {
        let mut chat = Chat::new(&policy(json!({ "files": files })));
        let passing = chat.path("passing");
        fs::create_dir(&passing).unwrap();
        chat.gone_before_nono_opens_it(&passing);

        let output = chat.run("/bin/cat", &["inside.txt", "../server/settings.json"]);

        assert!(!passing.exists());
        assert_eq!(output.stdout, b"inside", "{files}: {output:?}");
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.contains("Permission denied"), "{files}: {errors}");
        assert!(!errors.contains("Landlock"), "{files}: {errors}");
    }
}

#[test]
fn a_start_that_fails_for_another_reason_says_why() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    chat.before_nono("echo 'made-up reason' >&2; exit 5");

    let output = chat.run("/bin/echo", &["started"]);

    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(output.stderr, b"made-up reason\n", "{output:?}");
    assert_eq!(output.status.code(), Some(5), "{output:?}");
}

#[test]
fn a_sandbox_that_a_signal_ends_is_seen_to_end_by_it() {
    let mut chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    chat.before_nono("kill -TERM $$");

    let output = chat.run("/bin/echo", &["started"]);

    assert_eq!(output.status.signal(), Some(15), "{output:?}");
}

#[test]
fn a_folder_of_the_policy_that_is_gone_stops_the_start() {
    let mut chat = Chat::new(&isolated());
    let named = chat.path("named");
    fs::create_dir(&named).unwrap();
    chat.settings["policy"]["extra_folders"] = json!({ named.to_str().unwrap(): "read" });
    chat.gone_before_nono_opens_it(&named);

    refused(&chat, "Cannot open Landlock rule path");
}

#[test]
fn an_agent_that_ran_is_not_started_again() {
    let chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    let passing = chat.path("passing");
    fs::create_dir(&passing).unwrap();
    let mut process = chat
        .command("/bin/sh", &["-c", "echo ran; read line; exit 7"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "ran");

    fs::remove_dir(&passing).unwrap();
    drop(process.stdin.take());

    assert!(lines.next().is_none());
    assert_eq!(process.wait().unwrap().code(), Some(7));
}

#[test]
fn an_agent_with_the_whole_machine_is_asked_to_end() {
    let chat = Chat::new(&policy(json!({ "files": "whole_machine" })));
    let script = "trap 'echo asked; exit 3' TERM; echo ready; read line; echo \"no $line\"";
    let mut process = chat
        .command("/bin/bash", &["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let input = process.stdin.take().unwrap();
    let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
    assert_eq!(lines.next().unwrap().unwrap(), "ready");
    let attends = first_child(&process.id().to_string());
    until_it_can_be_asked_to_end(&attends);
    until_it_can_be_asked_to_end(&first_child(&attends));

    let kill = Command::new("/bin/kill")
        .args(["-TERM", &process.id().to_string()])
        .status()
        .unwrap();

    assert!(kill.success());
    assert_eq!(lines.next().unwrap().unwrap(), "asked");
    assert_eq!(process.wait().unwrap().code(), Some(3));
    drop(input);
}

#[test]
fn what_nono_opens_by_mistake_stays_closed() {
    for files in ["folder_only", "read_only_outside_folder"] {
        let mut chat = Chat::new(&policy(json!({ "files": files })));
        let login = chat.path("server/chats/made-up/login");
        fs::create_dir_all(login.parent().unwrap()).unwrap();
        fs::write(&login, "made-up login").unwrap();
        chat.before_nono(&format!(
            "sed -i 's#\"allow\": \\[#&\"{}\",#' \"$profile\"",
            login.parent().unwrap().display()
        ));

        let output = chat.shell(&format!("cat '{}'; cat inside.txt", login.display()));

        assert!(output.contains("Permission denied"), "{output}");
        assert!(output.ends_with("inside"), "{output}");
    }
}

#[test]
fn what_nono_opens_by_mistake_in_shared_memory_stays_closed() {
    let mut chat = Chat::new(&isolated());
    let shared = tempfile::tempdir_in("/dev/shm").unwrap();
    let login = shared.path().join("login");
    fs::write(&login, "made-up login").unwrap();
    chat.before_nono(&format!(
        "sed -i 's#\"allow\": \\[#&\"{}\",#' \"$profile\"",
        shared.path().display()
    ));

    let output = chat.shell(&format!(
        "cat '{}'; head -c 1 /dev/urandom > /dev/null && cat inside.txt",
        login.display()
    ));

    assert!(output.contains("Permission denied"), "{output}");
    assert!(output.ends_with("inside"), "{output}");
}

#[test]
fn a_harness_folder_that_leads_to_a_hidden_one_is_refused() {
    let mut chat = Chat::new(&isolated());
    symlink(chat.path("server"), chat.path("cache")).unwrap();
    chat.settings["harness"] = json!({ "change": [chat.path("cache")] });

    refused(&chat, "leads to Runtime's own data");
}

#[test]
fn an_extra_folder_that_is_a_link_is_refused() {
    let mut chat = Chat::new(&isolated());
    symlink(chat.path("outside"), chat.path("link")).unwrap();
    chat.settings["policy"]["extra_folders"] =
        json!({ chat.path("link").to_str().unwrap(): "read" });

    refused(&chat, "leads to");
}

#[test]
fn a_folder_with_runtimes_programs_cannot_be_changed() {
    let mut chat = Chat::new(&isolated());
    chat.before_nono("");
    chat.settings["policy"]["extra_folders"] =
        json!({ chat.path("tools").to_str().unwrap(): "change" });

    refused(&chat, "holds Runtime's own programs");

    chat.settings["policy"]["extra_folders"] = json!({});
    chat.settings["harness"] = json!({ "change": [chat.path("tools")] });

    refused(&chat, "holds Runtime's own programs");
}

#[test]
fn a_display_that_the_agent_could_replace_is_refused() {
    let mut chat = Chat::new(&isolated());
    chat.settings["harness"]["change"] = json!([chat.path("server/login")]);
    fs::create_dir(chat.path("server/login")).unwrap();
    symlink(chat.path("chat"), chat.path("server/link")).unwrap();
    for display in [
        "chat/display",
        "outside/display",
        "server/login/display",
        "server/link/display",
    ] {
        let _desktop = UnixListener::bind(chat.path(display)).unwrap();
        chat.settings["display"] = json!(chat.path(display));

        refused(&chat, "could replace it");
        fs::remove_file(chat.path(display)).unwrap();
    }
}

#[test]
fn a_login_the_agent_could_read_itself_is_refused() {
    let mut chat = Chat::new(&isolated());
    let token = token_login(json!({ "file": chat.path("chat/inside.txt") }));
    chat.settings["policy"]["commands"] = json!({ "curl": command(json!({ "login": token })) });
    refused(&chat, "commands.curl.login");

    let token = token_login(json!({ "file": chat.path("outside/secret.txt") }));
    chat.settings["policy"]["commands"] = json!({ "curl": command(json!({ "login": token })) });
    chat.settings["harness"]["read"] = json!([chat.path("outside")]);
    refused(&chat, "commands.curl.login");
}

#[test]
fn a_login_file_is_compared_by_where_it_would_be() {
    let mut chat = Chat::new(&isolated());
    let link = chat.path("outside/link");
    symlink(chat.path("chat/later/token"), &link).unwrap();

    for file in [link, "/usr/share/not-there/token".into()] {
        let token = token_login(json!({ "file": file }));
        chat.settings["policy"]["commands"] = json!({ "curl": command(json!({ "login": token })) });
        refused(&chat, "commands.curl.login");
    }
}

#[test]
fn a_login_file_needs_a_full_path() {
    for file in ["token", "~/.config/token", "/srv/not-there/../token"] {
        let token = token_login(json!({ "file": file }));
        let commands = json!({ "curl": command(json!({ "login": token })) });
        refused(
            &Chat::new(&policy(json!({ "commands": commands }))),
            "commands.curl.login",
        );
    }
}

#[test]
fn a_program_beside_something_secret_is_refused() {
    let mut chat = Chat::new(&isolated());
    let token = token_login(json!({ "file": chat.path("outside/secret.txt") }));
    for (program, reason) in [
        ("outside/tool", "commands.tool.login"),
        ("tool", "commands.tool.program"),
    ] {
        let program = chat.path(program);
        fs::copy("/bin/true", &program).unwrap();
        let rule = command(json!({ "program": program, "login": token }));
        chat.settings["policy"]["commands"] = json!({ "tool": rule });
        refused(&chat, reason);
    }
}

#[test]
fn a_command_rule_that_would_not_hold_is_refused() {
    let mut address = token_login(json!({ "variable": "TOKEN" }));
    address["token"]["address"] = json!("https://192.0.2.1");
    for (rule, reason) in [
        (
            json!({ "program": "/nowhere/curl" }),
            "commands.curl.program",
        ),
        (
            json!({ "environment": ["AWS_*"] }),
            "commands.curl.environment",
        ),
        (json!({ "login": address }), "commands.curl.login.address"),
        (
            json!({ "run_by": [{ "command": "make" }] }),
            "commands.curl.run_by",
        ),
    ] {
        let commands = json!({ "curl": command(rule) });
        refused(&Chat::new(&policy(json!({ "commands": commands }))), reason);
    }

    let pattern = json!({ "environment": { "chosen": ["*"] } });
    refused(&Chat::new(&policy(pattern)), "environment");
}

#[test]
fn an_app_cannot_give_a_variable_that_the_sandbox_sets() {
    let mut chat = Chat::new(&isolated());
    let login = &token_login(json!({ "variable": "TOKEN" }))["token"];
    chat.settings["harness"] = json!({ "logins": [login] });
    for name in [
        "TMPDIR",
        "GIT_CONFIG_GLOBAL",
        "https_proxy",
        "NONO_PROFILE",
        "SERVICE_TOKEN",
    ] {
        let output = chat
            .command("/bin/echo", &["started"])
            .env(format!("MYCELIUM_RUNTIME_GIVEN_{name}"), "made-up secret")
            .output()
            .unwrap();

        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.stdout.is_empty(), "{name}: {error}");
        assert!(
            error.contains(&format!("variable {name} itself")),
            "{error}"
        );
        assert!(!error.contains("made-up secret"), "{error}");
    }
}

#[test]
fn another_version_of_nono_is_refused() {
    let mut chat = Chat::new(&isolated());
    chat.settings["nono"] = json!("/bin/echo");

    refused(&chat, "nono 0.84.0");
}

#[test]
fn an_agent_talks_through_the_sandbox() {
    let mut chat = Chat::new(&isolated());
    let agent = acp_mock::binary();
    chat.settings["harness"] = json!({ "read": [agent] });
    let mut running = chat
        .command(agent.to_str().unwrap(), &[])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let request = json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": { "protocolVersion": 2, "info": { "name": "test", "version": "1" }, "capabilities": {} },
    });

    let mut input = running.stdin.take().unwrap();
    writeln!(input, "{request}").unwrap();
    let mut answer = String::new();
    BufReader::new(running.stdout.take().unwrap())
        .read_line(&mut answer)
        .unwrap();
    drop(input);

    let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(answer["id"], 1, "{answer}");
    assert!(running.wait().unwrap().success());
}

#[test]
fn the_agents_exit_code_is_passed_on() {
    let chat = Chat::new(&policy(json!({ "internet": "any" })));

    let output = chat.run("/bin/sh", &["-c", "exit 7"]);

    assert_eq!(output.status.code(), Some(7));
}

#[test]
fn killing_the_sandbox_ends_the_agent() {
    let chat = Chat::new(&policy(json!({ "internet": "any" })));
    let mut running = chat
        .command("/bin/sh", &["-c", "echo ready; exec sleep 600"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(running.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");

    running.kill().unwrap();
    running.wait().unwrap();

    line.clear();
    assert_eq!(output.read_line(&mut line).unwrap(), 0, "its output closes");
}

#[test]
fn a_killed_sandbox_leaves_nothing_in_the_temporary_folder() {
    let chat = Chat::new(&isolated());
    let temporary = chat.path("outside/tmp");
    fs::create_dir(&temporary).unwrap();
    let mut running = chat
        .command("/bin/sh", &["-c", "echo ready; exec sleep 600"])
        .env("TMPDIR", &temporary)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let mut output = BufReader::new(running.stdout.take().unwrap());
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "ready\n");

    running.kill().unwrap();
    running.wait().unwrap();

    let left = fs::read_dir(&temporary).unwrap();
    let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
    assert!(left.is_empty(), "{left:?}");
}

/// What a shell script prints in a chat of a person with these Git settings.
fn with_git_settings(chat: &mut Chat, settings: &str, script: &str) -> String {
    let home = chat.path("home");
    fs::create_dir_all(&home).unwrap();
    fs::write(home.join(".gitconfig"), settings).unwrap();
    chat.settings["programs"] = json!([program("git").expect("this test needs git")]);
    let script = format!("{{ {script}\n}} 2>&1");
    let mut command = chat.command("/bin/sh", &["-c", &script]);
    let output = command.env("HOME", home).output().unwrap();

    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn an_agent_commits_as_the_person_without_seeing_their_git_settings() {
    let mut chat = Chat::new(&isolated());
    let settings = r#"
[user]
    name = "Sam \"Orion\" \\ Willow"
    email = sam@example.com
[http "https://git.example.com"]
    extraHeader = "Authorization: made-up token"
"#;

    let output = with_git_settings(
        &mut chat,
        settings,
        "git init -q . && git add inside.txt && git commit -q -m work && \
         git log --format='%an <%ae>'; git config --list; cat \"$HOME/.gitconfig\"",
    );

    assert!(
        output.contains("Sam \"Orion\" \\ Willow <sam@example.com>\n"),
        "{output}"
    );
    assert!(output.contains("Permission denied"), "{output}");
    assert!(!output.contains("made-up token"), "{output}");
}

#[test]
fn git_works_for_a_person_who_gave_it_no_name() {
    let mut chat = Chat::new(&isolated());
    let settings = "[http]\n    extraHeader = made-up token\n";

    let output = with_git_settings(
        &mut chat,
        settings,
        "git init -q . && git status --short; git config http.extraHeader || echo unset",
    );

    assert_eq!(output, "?? inside.txt\nunset\n");
}

#[test]
fn git_settings_that_a_chat_may_read_stay_in_use() {
    let mut chat = Chat::new(&isolated());
    chat.settings["harness"] = json!({ "read": [chat.path("home")] });

    let output = with_git_settings(
        &mut chat,
        "[alias]\n    orion = status\n",
        "git config alias.orion",
    );

    assert_eq!(output, "status\n");
}

/// A folder of the person with settings for every repository that the chat cannot open.
fn with_closed_lists(chat: &Chat) {
    let folder = chat.path("home/.config/git");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("ignore"), "made-up token\n").unwrap();
    fs::write(folder.join("attributes"), "made-up token\n").unwrap();
}

const WORK: &str = "git init -q . && git add inside.txt && git commit -q -m work && \
                    git status --short && git log --format='%an <%ae>'";

#[test]
fn git_works_beside_a_list_of_ignored_files_that_the_chat_cannot_open() {
    let mut chat = Chat::new(&isolated());
    with_closed_lists(&chat);
    let settings = "[user]\n    name = Sam\n    email = sam@example.com\n";
    let script = format!("{WORK}; cat \"$HOME/.config/git/ignore\"");

    let output = with_git_settings(&mut chat, settings, &script);

    assert!(output.starts_with("Sam <sam@example.com>\n"), "{output}");
    assert!(output.contains("Permission denied"), "{output}");
    assert!(!output.contains("made-up token"), "{output}");
}

#[test]
fn a_closed_list_takes_nothing_from_settings_that_a_chat_may_read() {
    let mut chat = Chat::new(&isolated());
    with_closed_lists(&chat);
    chat.settings["harness"] = json!({ "read": [chat.path("home/.gitconfig")] });
    let settings = "[user]\n    name = Sam\n    email = sam@example.com\n\
                    [alias]\n    orion = status --short\n";
    fs::write(chat.path("home/.gitconfig"), settings).unwrap();

    let output = with_git_settings(&mut chat, settings, &format!("{WORK}; git orion"));

    assert_eq!(output, "Sam <sam@example.com>\n");
}

#[test]
fn a_list_of_ignored_files_that_a_chat_may_read_stays_in_use() {
    let mut chat = Chat::new(&isolated());
    let list = chat.path("home/shared-ignore");
    with_closed_lists(&chat);
    fs::write(&list, "*.txt\n").unwrap();
    chat.settings["harness"] = json!({ "read": [chat.path("home")] });
    let settings = format!("[core]\n    excludesFile = {}\n", list.display());

    let output = with_git_settings(&mut chat, &settings, "git init -q . && git status --short");

    assert_eq!(output, "");
}

#[test]
#[ignore = "needs an /etc/gitconfig and an /etc/gitattributes with a made-up token, such as in a container"]
fn git_works_beside_settings_of_the_machine_that_the_chat_cannot_open() {
    let mut chat = Chat::new(&isolated());
    let settings = "[user]\n    name = Sam\n    email = sam@example.com\n";
    let script = format!("{WORK}; git config --list; cat /etc/gitconfig /etc/gitattributes");

    let output = with_git_settings(&mut chat, settings, &script);

    assert!(output.starts_with("Sam <sam@example.com>\n"), "{output}");
    assert!(output.contains("Permission denied"), "{output}");
    assert!(!output.contains("made-up token"), "{output}");
}

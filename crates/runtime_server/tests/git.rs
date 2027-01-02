#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::{BTreeMap, BTreeSet},
    net::TcpListener,
    path::PathBuf,
    process::Command as Program,
};

use runtime_protocol::{
    command::{Command, ErrorReason, Reply, StartChat},
    git::{self, GitRules, GitTool, GitToolNames, PushRule, ToolState},
    id::{ChatId, GitToolId, PromptId},
    log::{ChatFolder, Event, Status},
    raw::RawJson,
    settings::{Role, Rule, SettingId},
};

use crate::server::{
    Client, Folders, Server,
    git::{clone_failures, name_tool, names_id, save, set_token, start_with, tool},
    network::{
        change, create_network, git as run_git, join, prompt, prompt_is_taken, reason, settings,
        wait_until,
    },
};

const ADDRESS: &str = "https://git.example.com";
const TOKEN: &str = "made-up-token";

/// Which of the tools have a token.
fn have_token(client: &mut Client) -> BTreeMap<GitToolId, bool> {
    match client.ask(Command::Git(git::Request::ListTools)).unwrap() {
        Reply::Git(git::Reply::Tools(tools)) => {
            let tools = tools.into_iter();
            tools
                .map(|it| (it.tool, it.state != ToolState::NoToken))
                .collect()
        }
        reply => panic!("expected tools, got {reply:?}"),
    }
}

#[test]
fn a_tool_uses_the_token_that_was_entered_before_it_and_takes_it_along_when_it_goes() {
    let (at_atlas, at_orion) = (Folders::new(), Folders::new());
    let [atlas, orion] = [&at_atlas, &at_orion].map(Server::start);
    let (mut on_atlas, mut on_orion) = (atlas.connect(), orion.connect());
    create_network(&mut on_atlas, "atlas");
    join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    let [ours, others] = [GitToolId::generate(), GitToolId::generate()];
    let both = [
        (ours, tool(ADDRESS)),
        (others, tool("https://code.example.org")),
    ];
    for id in [ours, others] {
        set_token(&mut on_atlas, id, TOKEN).unwrap();
    }

    save(&mut on_atlas, both.clone()).unwrap();
    let both_have = BTreeMap::from([(ours, true), (others, true)]);
    wait_until(|| have_token(&mut on_orion), |have| *have == both_have);

    save(&mut on_atlas, [both[1].clone()]).unwrap();
    save(&mut on_atlas, both).unwrap();
    let have = BTreeMap::from([(ours, false), (others, true)]);
    assert_eq!(have_token(&mut on_atlas), have);

    let told = format!("{:?}", settings(&mut on_orion));
    assert!(!told.contains(TOKEN));
}

#[test]
fn a_tool_stays_at_the_server_that_its_token_is_for() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let id = GitToolId::generate();
    set_token(&mut client, id, TOKEN).unwrap();
    save(&mut client, [(id, tool(ADDRESS))]).unwrap();

    let moved = save(&mut client, [(id, tool("https://other.example.com"))]);

    assert_eq!(reason(moved), ErrorReason::NotAllowed);
    assert_eq!(have_token(&mut client), BTreeMap::from([(id, true)]));
}

#[test]
fn an_address_that_could_take_a_token_elsewhere_is_refused() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let mut refused = |tool: GitTool| {
        let saved = save(&mut client, [(GitToolId::generate(), tool)]);
        reason(saved) == ErrorReason::InvalidRequest
    };

    for address in [
        "http://git.example.com",
        "https://git.example.com/",
        "https://sam@git.example.com",
        "https://git.example.com/studio",
        "https://GIT.example.com",
        "git.example.com",
        "",
    ] {
        assert!(refused(tool(address)), "{address}");
    }

    for start in [
        "",
        "https://",
        "https://code.example.org/",
        "git@",
        "ssh://git@",
    ] {
        let ssh_addresses = BTreeSet::from([start.to_owned()]);
        let wrong = GitTool {
            ssh_addresses,
            ..tool(ADDRESS)
        };
        assert!(refused(wrong), "{start}");
    }

    let with_port = GitTool {
        ssh_addresses: BTreeSet::from(["ssh://git@git.example.com:2222/".to_owned()]),
        ..tool("https://git.example.com:8443")
    };
    save(&mut client, [(GitToolId::generate(), with_port)]).unwrap();
    let spaced = set_token(&mut client, GitToolId::generate(), "made up");
    assert_eq!(reason(spaced), ErrorReason::InvalidRequest);
}

#[test]
fn a_name_for_a_tool_is_neither_empty_nor_too_long_nor_given_twice() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let id = GitToolId::generate();
    save(&mut client, [(id, tool(ADDRESS))]).unwrap();

    for name in ["", "  ", &"é".repeat(101)] {
        let named = name_tool(&mut client, id, name);
        assert_eq!(reason(named), ErrorReason::InvalidRequest, "{name:?}");
    }

    let twice = [(id, "Willow"), (GitToolId::generate(), "willow")];
    let twice = twice.map(|(id, name)| (id, name.to_owned()));
    let named = change(&mut client, names_id(), &GitToolNames(twice.into()));
    assert_eq!(reason(named), ErrorReason::InvalidRequest);

    name_tool(&mut client, id, &"é".repeat(100)).unwrap();
    let told = settings(&mut client);
    assert!(told.iter().any(|(id, _)| *id == names_id()));
}

#[test]
fn a_named_setting_that_a_machine_does_not_know_is_kept_as_it_is() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let newer = SettingId::Named("from_a_newer_version".to_owned());
    let value = BTreeMap::from([("willow", "Willow GitLab")]);

    change(&mut client, newer.clone(), &value).unwrap();

    let told = settings(&mut client);
    let (_, kept) = told.iter().find(|(id, _)| *id == newer).unwrap();
    assert_eq!(*kept, RawJson::of(&value).unwrap());
}

/// Takes connections and never answers one, so that a clone goes on until this is gone.
fn silent_server() -> (TcpListener, String) {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("https://localhost:{}", server.local_addr().unwrap().port());
    (server, address)
}

fn wait_until_cloning(client: &mut Client, chat: ChatId) {
    let cloning = Some("Cloning sam/harvest".to_owned());
    client.follow_progress(chat, |texts, _| texts.last() == Some(&cloning));
}

fn listed_status(client: &mut Client, chat: ChatId) -> Status {
    let listing = Command::ListChats {
        tags: BTreeSet::new(),
    };
    let chats = match client.ask(listing).unwrap() {
        Reply::Chats(chats) => chats,
        reply => panic!("expected chats, got {reply:?}"),
    };

    chats.iter().find(|it| it.chat == chat).unwrap().status
}

fn cloned_files(folders: &Folders, chat: ChatId) -> Vec<PathBuf> {
    let places = ["folders", "clones"].map(|it| folders.data().join(it).join(chat.to_string()));
    places.into_iter().filter(|it| it.exists()).collect()
}

#[test]
fn a_clone_is_stopped_and_tried_again_and_survives_a_restart_and_its_message_waits() {
    let folders = Folders::with_proxy();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let (silent, address) = silent_server();
    let id = GitToolId::generate();
    let open = GitTool {
        no_group_rules: GitRules {
            fetch: Rule::Ask,
            ..GitRules::DENY
        },
        ..tool(&address)
    };
    save(&mut client, [(id, open)]).unwrap();
    let start = start_with(&format!("{address}/sam/harvest.git"), id);
    let (chat, first) = (start.chat, PromptId::generate());
    client.ask(Command::StartChat(start)).unwrap();
    prompt_is_taken(&mut client, &Server::prompt(chat, first, "hello"));
    wait_until_cloning(&mut client, chat);

    let stop = Command::StopTurn {
        chat,
        prompt: first,
    };
    client.ask(stop).unwrap();
    client.wait_for_status(chat, Status::Failed);
    let stopped = client.follow_until(chat, |it| !clone_failures(&it.events()).is_empty());
    assert_eq!(clone_failures(&stopped.events()), ["You stopped it."]);
    assert_eq!(listed_status(&mut client, chat), Status::Failed);
    assert_eq!(cloned_files(&folders, chat), Vec::<PathBuf>::new());

    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_for_status(chat, Status::Failed);
    client.ask(Command::CloneAgain { chat }).unwrap();
    wait_until_cloning(&mut client, chat);
    assert_ne!(listed_status(&mut client, chat), Status::Failed);
    client.ask(Command::CloneAgain { chat }).unwrap();
    server.kill();
    let server = Server::start(&folders);
    let mut client = server.connect();
    wait_until_cloning(&mut client, chat);

    drop(silent);
    let failed = client.follow_until(chat, |it| clone_failures(&it.events()).len() == 2);
    let reason = clone_failures(&failed.events()).remove(1);
    assert!(
        reason.starts_with("Git could not clone sam/harvest. "),
        "{reason}"
    );
    client.wait_for_status(chat, Status::Failed);
    prompt(&mut client, chat, "are you there?");
    let after = client.follow_until(chat, |it| {
        let queued = it.pick(|event| matches!(event, Event::PromptQueued(_)).then_some(()));
        queued.len() == 2
    });
    let is_start = |event: &Event| matches!(event, Event::AgentStarting(_));
    assert!(!after.events().iter().any(is_start));
    let chosen = after.pick(|event| match event {
        Event::RepositoryChosen(chosen) => Some(chosen.repository),
        _ => None,
    });
    assert_eq!(chosen.len(), 2);
    assert_eq!(cloned_files(&folders, chat), Vec::<PathBuf>::new());

    client.ask(Command::DeleteChat { chat }).unwrap();
}

#[test]
fn the_pass_of_a_clone_never_pushes_and_ends_with_the_clone() {
    let folders = Folders::with_proxy();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let (_silent, address) = silent_server();
    let id = GitToolId::generate();
    let open = GitTool {
        no_group_rules: GitRules {
            fetch: Rule::Allow,
            push: PushRule::Allow,
            delete: Rule::Allow,
        },
        ..tool(&address)
    };
    save(&mut client, [(id, open)]).unwrap();
    let harvest = format!("{address}/sam/harvest.git");
    let start = start_with(&harvest, id);
    let (chat, first) = (start.chat, PromptId::generate());
    client.ask(Command::StartChat(start)).unwrap();
    prompt_is_taken(&mut client, &Server::prompt(chat, first, "hello"));
    wait_until_cloning(&mut client, chat);
    let settings = folders.data().join("git").join(chat.to_string());
    let settings = settings.join("clone/settings");
    let work = tempfile::tempdir().unwrap();
    run_git(work.path(), &["init", "-q"]);
    run_git(
        work.path(),
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    let refused = |arguments: &[&str]| {
        let done = Program::new("git")
            .current_dir(work.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", &settings)
            .env_remove("no_proxy")
            .env_remove("NO_PROXY")
            .args(arguments)
            .output()
            .unwrap();
        assert!(!done.status.success());
        String::from_utf8(done.stderr).unwrap()
    };

    let pushed = refused(&["push", &harvest, "HEAD:refs/heads/main"]);
    assert!(pushed.contains("may not use the Git servers"), "{pushed}");

    let stop = Command::StopTurn {
        chat,
        prompt: first,
    };
    client.ask(stop).unwrap();
    client.wait_for_status(chat, Status::Failed);
    let read = refused(&["ls-remote", &harvest]);
    assert!(read.contains("may not use the Git servers"), "{read}");
}

#[test]
fn a_chat_starts_only_with_a_repository_that_its_group_may_clone() {
    let folders = Folders::new();
    let server = Server::start(&folders);
    let mut client = server.connect();
    create_network(&mut client, "atlas");
    let [open, closed] = [GitToolId::generate(), GitToolId::generate()];
    let may_clone = GitTool {
        no_group_rules: GitRules {
            fetch: Rule::Allow,
            ..GitRules::DENY
        },
        ..tool(ADDRESS)
    };
    let tools = [
        (open, may_clone),
        (closed, tool("https://code.example.org")),
    ];
    save(&mut client, tools).unwrap();
    let harvest = format!("{ADDRESS}/sam/harvest");
    let mut refused = |start: StartChat| reason(client.ask(Command::StartChat(start)));

    let not_a_tool = start_with(&harvest, GitToolId::generate());
    assert_eq!(refused(not_a_tool), ErrorReason::NotAllowed);
    let denied = start_with("https://code.example.org/sam/harvest", closed);
    assert_eq!(refused(denied), ErrorReason::NotAllowed);
    let in_a_folder = StartChat {
        folder: ChatFolder::Chosen(folders.home().to_str().unwrap().to_owned()),
        ..start_with(&harvest, open)
    };
    assert_eq!(refused(in_a_folder), ErrorReason::InvalidRequest);
    for address in [
        "https://code.example.org/sam/harvest",
        "https://git.example.com.example.org/sam/harvest",
        "https://sam:made-up@git.example.com/sam/harvest",
        "https://git.example.com/sam/harvest?token=made-up",
        "https://git.example.com/sam/../harvest",
        "https://git.example.com/",
        "file:///etc",
    ] {
        let start = start_with(address, open);
        assert_eq!(refused(start), ErrorReason::InvalidRequest, "{address}");
    }
}

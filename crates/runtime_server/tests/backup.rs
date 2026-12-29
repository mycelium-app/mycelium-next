#![allow(clippy::unwrap_used)]

mod server;

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command as Program,
    thread,
    time::{Duration, Instant},
};

use runtime_protocol::{
    backup::{Request, Restore, Run, RunResult, Settings, Snapshot, Status, Storage},
    command::{Command, CommandError, ErrorReason, Reply, StartChat},
    id::{AccountId, ChatId, GroupId, HarnessId, MachineId, ModelId, RouteId, Timestamp},
    log::ChatFolder,
    mcp::Secret,
    settings::{Account, AccountKind, Group, Role, Route, RouteChoice, RouteStep, SettingId},
};
use serde_json::json;

use crate::server::{
    Client, Folders, Server,
    agent::{FINISHES, agent},
    network::{
        WITHIN, change, create_network, finished_turns, join, moved, no_group, prompt, reason,
        wait_until,
    },
};

/// restic needs several seconds for each command on a machine with much to do.
const BACKUPS_WITHIN: Duration = Duration::from_secs(240);
const KEY: &str = "made-up-key";

fn with_restic() -> Folders {
    let folders = Folders::new();
    folders.link("restic");
    folders
}

fn with_restic_and_sandbox() -> Folders {
    let folders = with_restic().with_sandbox();
    let answers = r#"answer '"messageId":"m1"'
      state '"running"'
      state '"idle","stopReason":"end_turn"'"#;
    folders.install("acp_mock", &agent(answers));
    folders
}

fn connect(server: &Server) -> Client {
    let client = server.connect();
    client.wait_at_most(BACKUPS_WITHIN);
    client
}

fn settings(repository: &Path) -> Settings {
    Settings {
        repository: repository.to_str().unwrap().to_owned(),
        login_name: None,
        login_secret: None,
        encryption_key: Some(Secret::new(KEY)),
        every_hours: 24,
        keep: 30,
    }
}

fn storage(repository: &Path, key: &str) -> Storage {
    Storage {
        repository: repository.to_str().unwrap().to_owned(),
        login: None,
        encryption_key: Secret::new(key),
    }
}

fn ask(client: &mut Client, request: Request) -> Result<Reply, CommandError> {
    client.ask(Command::Backup(request))
}

fn status(client: &mut Client) -> Status {
    match ask(client, Request::Read).unwrap() {
        Reply::Backup(status) => status,
        reply => panic!("expected the state of the backup, got {reply:?}"),
    }
}

fn snapshots(client: &mut Client, storage: Storage) -> Vec<Snapshot> {
    match ask(client, Request::FindSnapshots(storage)).unwrap() {
        Reply::Snapshots(snapshots) => snapshots,
        reply => panic!("expected snapshots, got {reply:?}"),
    }
}

fn is_saved(run: &Run) -> bool {
    matches!(run.result, RunResult::Saved { .. })
}

/// Waits until the runs, newest first, are as they should be.
fn runs(client: &mut Client, are_right: impl Fn(&[Run]) -> bool) -> Vec<Run> {
    let deadline = Instant::now() + BACKUPS_WITHIN;
    loop {
        let status = status(client);
        if are_right(&status.runs) {
            return status.runs;
        }

        assert!(Instant::now() < deadline, "still {status:?}");
        thread::yield_now();
    }
}

/// Backs up again and waits until every one of `machines` has done so.
fn back_up_now(client: &mut Client, machines: usize) {
    let newest = |runs: &[Run]| runs.first().map_or(Timestamp(0), |run| run.at);
    let before = newest(&status(client).runs);
    assert_eq!(ask(client, Request::BackUpNow), Ok(Reply::Done));
    runs(client, |runs| {
        let later = runs.iter().filter(|run| is_saved(run) && run.at > before);
        let backed_up: BTreeSet<_> = later.map(|run| &run.machine).collect();
        backed_up.len() == machines
    });
}

fn restore(name: &str, storage: Storage, network: &str, until: Timestamp) -> Request {
    Request::Restore(Restore {
        name: name.to_owned(),
        storage,
        network: network.to_owned(),
        until,
    })
}

/// Restores the network that made the newest snapshot, as this machine now is.
fn restore_newest(client: &mut Client, name: &str, repository: &Path) {
    let found = snapshots(client, storage(repository, KEY));
    let newest = found.iter().max_by_key(|snapshot| snapshot.at).unwrap();
    let wanted = restore(name, storage(repository, KEY), &newest.network, NEWEST);
    assert_eq!(ask(client, wanted), Ok(Reply::Done));
}

const NEWEST: Timestamp = Timestamp(u64::MAX);

fn own_id(client: &mut Client) -> MachineId {
    let machines = client.machines();
    let own = machines.into_iter().find(|it| it.is_this_machine);
    own.unwrap().machine
}

fn start_in_group(client: &mut Client, group: GroupId) -> ChatId {
    let chat = ChatId::generate();
    let start = StartChat {
        chat,
        group: Some(group),
        folder: ChatFolder::Throwaway,
        tags: BTreeSet::new(),
        route: None,
        limits: Default::default(),
        place: Default::default(),
        inputs: Default::default(),
        agent: None,
    };
    client.ask(Command::StartChat(start)).unwrap();
    chat
}

/// A route to an account of the agent that the tests have.
fn route(client: &mut Client) -> RouteId {
    let harness = HarnessId::new("mock");
    let account = AccountId::generate();
    let settings = Account {
        name: "Everyday".to_owned(),
        kind: AccountKind::Subscription {
            harness: harness.clone(),
        },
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

/// A group whose chats can only be on this machine.
fn group_of(client: &mut Client, name: &str, machine: &MachineId, route: RouteId) -> GroupId {
    let id = GroupId::generate();
    let group = Group {
        name: name.to_owned(),
        machines: BTreeSet::from([machine.clone()]),
        routes: BTreeSet::from([route]),
        default_route: Some(route),
        ..no_group(client)
    };
    change(client, SettingId::Group(Some(id)), &group).unwrap();
    id
}

fn folder_of(folders: &Folders, chat: ChatId) -> PathBuf {
    folders.data().join("folders").join(chat.to_string())
}

fn store_of(folders: &Folders, chat: ChatId) -> String {
    let store = folders.data().join("copies").join(chat.to_string());
    store.to_str().unwrap().to_owned()
}

/// What Git says, or nothing if it fails.
fn git(arguments: &[&str]) -> Option<String> {
    let mut git = Program::new("git");
    git.env("GIT_CONFIG_GLOBAL", "/dev/null").args([
        "-c",
        "user.name=Sam",
        "-c",
        "user.email=sam@example.com",
    ]);
    let done = git.args(arguments).output().unwrap();
    let said = String::from_utf8(done.stdout).unwrap();
    done.status.success().then(|| said.trim().to_owned())
}

#[test]
fn one_new_machine_restores_the_different_chats_of_two_lost_nodes() {
    let [at_atlas, at_orion, at_willow] = [(), (), ()].map(|()| {
        let folders = with_restic();
        folders.install("acp_mock", &agent(FINISHES));
        folders
    });
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (connect(&atlas), connect(&orion));
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::ControlPlane);
    on_atlas.wait_at_most(BACKUPS_WITHIN);
    on_orion.wait_at_most(BACKUPS_WITHIN);
    let atlas_id = own_id(&mut on_atlas);
    let route = route(&mut on_atlas);
    let only_atlas = group_of(&mut on_atlas, "Only atlas", &atlas_id, route);
    let only_orion = group_of(&mut on_atlas, "Only orion", &orion_id, route);
    let group = SettingId::Group(Some(only_orion));
    wait_until(
        || server::network::settings(&mut on_orion),
        |settings| settings.iter().any(|(id, _)| *id == group),
    );
    let of_atlas = start_in_group(&mut on_atlas, only_atlas);
    let of_orion = start_in_group(&mut on_orion, only_orion);
    for (client, folders, chat, notes) in [
        (&mut on_atlas, &at_atlas, of_atlas, "from atlas"),
        (&mut on_orion, &at_orion, of_orion, "from orion"),
    ] {
        prompt(client, chat, "work");
        finished_turns(client, chat, 1);
        fs::write(folder_of(folders, chat).join("notes.txt"), notes).unwrap();
    }

    let saved = ask(&mut on_atlas, Request::Save(settings(&repository)));
    assert_eq!(saved, Ok(Reply::Done));
    let backed_up = runs(&mut on_atlas, |runs| {
        runs.len() == 2 && runs.iter().all(is_saved)
    });
    let names: BTreeSet<_> = backed_up.iter().map(|run| &*run.machine_name).collect();
    assert_eq!(names, BTreeSet::from(["atlas", "orion"]));
    drop((atlas, orion));

    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    let found = snapshots(&mut on_willow, storage(&repository, KEY));
    assert_eq!(found.len(), 2);
    restore_newest(&mut on_willow, "willow", &repository);

    let machines = on_willow.machines();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0].name, "willow");
    let willow_id = machines[0].machine.clone();
    let chats: BTreeSet<_> = on_willow.list(BTreeSet::new()).into_iter().collect();
    assert_eq!(chats, BTreeSet::from([of_atlas, of_orion]));
    for (chat, notes) in [(of_atlas, "from atlas"), (of_orion, "from orion")] {
        prompt(&mut on_willow, chat, "go on");
        moved(&mut on_willow, chat, &willow_id, 2);
        let mut moved_folders = vec![at_willow.data().to_owned()];
        let mut kept = Vec::new();
        while let Some(folder) = moved_folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    moved_folders.push(path);
                } else if path.ends_with("notes.txt") {
                    kept.push(fs::read_to_string(path).unwrap());
                }
            }
        }
        assert!(kept.iter().any(|kept| kept == notes), "{kept:?}");
    }

    let plan = status(&mut on_willow).settings.unwrap();
    assert_eq!((plan.every_hours, plan.keep), (24, 30));
}

#[test]
fn a_machine_of_the_old_network_is_refused_by_the_restored_one() {
    let (at_atlas, at_orion) = (with_restic(), Folders::new());
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (connect(&atlas), connect(&orion));
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    ask(&mut on_atlas, Request::Save(settings(&repository))).unwrap();
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));
    drop(atlas);

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    restore_newest(&mut on_willow, "willow", &repository);

    let machines = on_willow.machines();
    assert_eq!(machines.len(), 1);
    assert_ne!(machines[0].machine, orion_id);
    let settings = server::network::settings(&mut on_willow);
    let is_known = |id: &MachineId| {
        let id = SettingId::Machine(id.clone());
        settings.iter().any(|(known, _)| *known == id)
    };
    assert!(is_known(&machines[0].machine));
    assert!(!is_known(&orion_id));
}

#[test]
fn a_backup_taken_while_a_chat_is_written_restores() {
    let words = "word ".repeat(400);
    let script = json!({ "turns": [[{ "say": { "text": words, "pause_ms": 50 } }]] });
    let at_atlas = Folders::with_script(script);
    at_atlas.link("restic");
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = connect(&atlas);
    create_network(&mut on_atlas, "atlas");
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "write a lot");
    on_atlas.follow_until(chat, |seen| !seen.spoken().is_empty());

    ask(&mut on_atlas, Request::Save(settings(&repository))).unwrap();
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));
    drop(atlas);
    at_atlas.kill_agents();

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    restore_newest(&mut on_willow, "willow", &repository);
    assert_eq!(on_willow.list(BTreeSet::new()), [chat]);
    let read = on_willow.follow_until(chat, |seen| !seen.spoken().is_empty());
    assert!(read.spoken().starts_with("word word"));
}

#[test]
fn what_changed_in_a_folder_after_the_last_turn_is_backed_up() {
    let at_atlas = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = connect(&atlas);
    create_network(&mut on_atlas, "atlas");
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "work");
    finished_turns(&mut on_atlas, chat, 1);
    let notes = folder_of(&at_atlas, chat).join("notes.txt");
    fs::write(&notes, "before").unwrap();
    ask(&mut on_atlas, Request::Save(settings(&repository))).unwrap();
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));

    fs::write(&notes, "after").unwrap();
    back_up_now(&mut on_atlas, 1);
    drop(atlas);

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    restore_newest(&mut connect(&willow), "willow", &repository);
    let store = store_of(&at_willow, chat);
    let restored = git(&["--git-dir", &store, "show", "refs/runtime/copy:notes.txt"]);
    assert_eq!(restored.as_deref(), Some("after"));
}

#[test]
fn of_two_restores_at_once_one_is_refused_and_the_other_is_whole() {
    let at_atlas = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = connect(&atlas);
    create_network(&mut on_atlas, "atlas");
    let chat = on_atlas.start_chat();
    prompt(&mut on_atlas, chat, "work");
    finished_turns(&mut on_atlas, chat, 1);
    ask(&mut on_atlas, Request::Save(settings(&repository))).unwrap();
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));
    drop(atlas);

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    let found = snapshots(&mut on_willow, storage(&repository, KEY));
    let wanted = restore(
        "willow",
        storage(&repository, KEY),
        &found[0].network,
        NEWEST,
    );
    let answers = thread::scope(|scope| {
        let asked = [(), ()].map(|()| scope.spawn(|| ask(&mut connect(&willow), wanted.clone())));
        asked.map(|asked| asked.join().unwrap())
    });

    let refused = answers.iter().filter_map(|answer| answer.as_ref().err());
    let reasons: Vec<_> = refused.map(|refused| refused.reason).collect();
    assert_eq!(reasons, [ErrorReason::Conflict]);
    assert_eq!(on_willow.list(BTreeSet::new()), [chat]);
}

#[test]
fn a_commit_that_names_another_chats_copy_brings_nothing_of_it_into_the_backup() {
    let at_atlas = with_restic_and_sandbox();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = connect(&atlas);
    create_network(&mut on_atlas, "atlas");
    let [others, planted] = [(), ()].map(|()| {
        let chat = on_atlas.start_chat();
        prompt(&mut on_atlas, chat, "work");
        finished_turns(&mut on_atlas, chat, 1);
        chat
    });
    fs::write(folder_of(&at_atlas, others).join("notes.txt"), "of others").unwrap();
    let saved = ask(&mut on_atlas, Request::Save(settings(&repository)));
    assert_eq!(saved, Ok(Reply::Done));
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));

    let store = store_of(&at_atlas, others);
    let copy = git(&["--git-dir", &store, "rev-parse", "refs/runtime/copy"]).unwrap();
    let folder = folder_of(&at_atlas, planted);
    let folder = folder.to_str().unwrap();
    git(&["-C", folder, "init", "-q", "-b", "main"]).unwrap();
    let lent = Path::new(folder).join(".git/objects/info/alternates");
    fs::write(lent, format!("{store}/objects\n")).unwrap();
    let tree = git(&["-C", folder, "write-tree"]).unwrap();
    let commit = ["commit-tree", &tree, "-p", &copy, "-m", "planted"];
    let commit = git(&[&["-C", folder][..], &commit].concat()).unwrap();
    git(&["-C", folder, "update-ref", "refs/heads/main", &commit]).unwrap();
    back_up_now(&mut on_atlas, 1);
    drop(atlas);

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    restore_newest(&mut on_willow, "willow", &repository);

    let has_copy = |chat| {
        let store = store_of(&at_willow, chat);
        git(&["--git-dir", &store, "cat-file", "-e", &copy]).is_some()
    };
    assert!(has_copy(others));
    assert!(!has_copy(planted));
}

#[test]
fn a_folder_that_is_gone_is_still_backed_up_if_its_copy_is_whole() {
    let at_atlas = with_restic_and_sandbox();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let mut on_atlas = connect(&atlas);
    create_network(&mut on_atlas, "atlas");
    let [plain, with_commits] = [(), ()].map(|()| {
        let chat = on_atlas.start_chat();
        prompt(&mut on_atlas, chat, "work");
        finished_turns(&mut on_atlas, chat, 1);
        fs::write(folder_of(&at_atlas, chat).join("notes.txt"), "kept").unwrap();
        chat
    });
    let folder = folder_of(&at_atlas, with_commits);
    let folder = folder.to_str().unwrap();
    git(&["-C", folder, "init", "-q"]).unwrap();
    git(&["-C", folder, "add", "notes.txt"]).unwrap();
    git(&["-C", folder, "commit", "-q", "-m", "notes"]).unwrap();
    ask(&mut on_atlas, Request::Save(settings(&repository))).unwrap();
    runs(&mut on_atlas, |runs| runs.iter().any(is_saved));

    for chat in [plain, with_commits] {
        fs::remove_dir_all(folder_of(&at_atlas, chat)).unwrap();
    }

    back_up_now(&mut on_atlas, 1);
    drop(atlas);

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    restore_newest(&mut on_willow, "willow", &repository);
    let chats: BTreeSet<_> = on_willow.list(BTreeSet::new()).into_iter().collect();
    assert_eq!(chats, BTreeSet::from([plain, with_commits]));
    let notes = |chat| {
        let store = store_of(&at_willow, chat);
        git(&["--git-dir", &store, "show", "refs/runtime/copy:notes.txt"])
    };
    assert_eq!(notes(plain).as_deref(), Some("kept"));
    assert_eq!(notes(with_commits), None);
}

#[test]
fn a_backup_that_failed_is_shown_and_works_once_the_storage_returns() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let away = place.path().join("away");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    let first = runs(&mut client, |runs| runs.iter().any(is_saved));

    fs::rename(&repository, &away).unwrap();
    ask(&mut client, Request::BackUpNow).unwrap();
    let failed = runs(&mut client, |runs| runs.iter().any(|run| !is_saved(run)));
    let RunResult::Failed { summary, detail } = &failed[0].result else {
        panic!("the newest one did not fail: {failed:?}");
    };
    assert_eq!(summary, "The repository is gone");
    assert!(!detail.contains(KEY));

    fs::rename(&away, &repository).unwrap();
    runs(&mut client, |runs| {
        runs.len() > first.len() && runs.iter().all(is_saved)
    });
}

#[test]
fn a_wrong_key_is_refused_and_leaves_everything_as_it_was() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    runs(&mut client, |runs| runs.iter().any(is_saved));

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    let wrong = storage(&repository, "another-key");
    for request in [
        Request::FindSnapshots(wrong.clone()),
        restore("willow", wrong, "any", NEWEST),
    ] {
        let refused = ask(&mut on_willow, request).unwrap_err();
        assert_eq!(refused.reason, ErrorReason::InvalidRequest);
        assert!(refused.message.contains("does not open the repository"));
        assert!(on_willow.machines().is_empty());
    }

    create_network(&mut on_willow, "willow");
    let wrong = Settings {
        encryption_key: Some(Secret::new("another-key")),
        ..settings(&repository)
    };
    let refused = ask(&mut on_willow, Request::Save(wrong));
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    assert_eq!(status(&mut on_willow), Status::default());
}

#[test]
fn a_time_before_the_first_snapshot_starts_no_network() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    runs(&mut client, |runs| runs.iter().any(is_saved));

    let at_willow = with_restic();
    let willow = Server::start(&at_willow);
    let mut on_willow = connect(&willow);
    let found = snapshots(&mut on_willow, storage(&repository, KEY));
    let network = &found[0].network;
    let too_early = restore("willow", storage(&repository, KEY), network, Timestamp(1));
    let refused = ask(&mut on_willow, too_early);
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    assert!(on_willow.machines().is_empty());

    let already_in_one = restore("atlas", storage(&repository, KEY), network, NEWEST);
    let refused = ask(&mut client, already_in_one);
    assert_eq!(reason(refused), ErrorReason::Conflict);
}

#[test]
fn only_the_chosen_number_of_snapshots_stays() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    let two = Settings {
        keep: 2,
        ..settings(&repository)
    };
    ask(&mut client, Request::Save(two)).unwrap();
    let first = runs(&mut client, |runs| runs.iter().any(is_saved));

    back_up_now(&mut client, 1);
    back_up_now(&mut client, 1);

    let left = runs(&mut client, |runs| runs.len() == 2);
    assert!(left.iter().all(|run| is_saved(run) && run.at > first[0].at));
    let found = snapshots(&mut client, storage(&repository, KEY));
    assert_eq!(found.len(), 2);
}

#[test]
fn after_the_key_is_replaced_only_the_new_one_opens_the_backup() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    runs(&mut client, |runs| runs.iter().any(is_saved));

    let replaced = Settings {
        encryption_key: Some(Secret::new("a-new-key")),
        ..settings(&repository)
    };
    assert_eq!(ask(&mut client, Request::Save(replaced)), Ok(Reply::Done));

    let old = Request::FindSnapshots(storage(&repository, KEY));
    let refused = ask(&mut client, old);
    assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    let found = snapshots(&mut client, storage(&repository, "a-new-key"));
    assert_eq!(found.len(), 1);

    let without_key = Settings {
        encryption_key: None,
        keep: 5,
        ..settings(&repository)
    };
    assert_eq!(
        ask(&mut client, Request::Save(without_key)),
        Ok(Reply::Done)
    );
    back_up_now(&mut client, 1);
    assert_eq!(status(&mut client).settings.unwrap().keep, 5);
}

#[test]
fn a_key_that_was_replaced_with_restic_itself_can_be_entered() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    runs(&mut client, |runs| runs.iter().any(is_saved));
    let new_key = place.path().join("new-key");
    fs::write(&new_key, "a-new-key").unwrap();
    let replaced = Program::new("restic")
        .args(["key", "passwd", "--no-cache", "--new-password-file"])
        .arg(&new_key)
        .env("RESTIC_REPOSITORY", &repository)
        .env("RESTIC_PASSWORD", KEY)
        .status();
    assert!(replaced.unwrap().success());

    let entered = Settings {
        encryption_key: Some(Secret::new("a-new-key")),
        ..settings(&repository)
    };
    assert_eq!(ask(&mut client, Request::Save(entered)), Ok(Reply::Done));
    back_up_now(&mut client, 1);
}

#[test]
fn a_worker_sets_up_backup_only_if_it_may_change_settings() {
    let (at_atlas, at_orion) = (with_restic(), Folders::new());
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let atlas = Server::start(&at_atlas);
    let orion = Server::start(&at_orion);
    let (mut on_atlas, mut on_orion) = (connect(&atlas), connect(&orion));
    create_network(&mut on_atlas, "atlas");
    let orion_id = join(&mut on_atlas, &mut on_orion, "orion", Role::Worker);
    on_orion.wait_at_most(BACKUPS_WITHIN);

    let refused = ask(&mut on_orion, Request::Save(settings(&repository)));
    assert_eq!(reason(refused), ErrorReason::NotAllowed);
    assert_eq!(status(&mut on_orion), Status::default());
    assert!(!repository.exists());

    let mut machine = server::network::machine_settings(&mut on_atlas, &orion_id);
    machine.can_change_settings = true;
    change(&mut on_atlas, SettingId::Machine(orion_id), &machine).unwrap();

    let saved = ask(&mut on_orion, Request::Save(settings(&repository)));
    assert_eq!(saved, Ok(Reply::Done));
    let done = runs(&mut on_orion, |runs| runs.iter().any(is_saved));
    assert_eq!(done[0].machine_name, "atlas");
}

#[test]
fn backup_that_is_turned_off_says_so_and_leaves_the_snapshots() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");
    ask(&mut client, Request::Save(settings(&repository))).unwrap();
    runs(&mut client, |runs| runs.iter().any(is_saved));

    assert_eq!(ask(&mut client, Request::TurnOff), Ok(Reply::Done));

    assert_eq!(status(&mut client), Status::default());
    let refused = ask(&mut client, Request::BackUpNow);
    assert_eq!(reason(refused), ErrorReason::Conflict);
    let found = snapshots(&mut client, storage(&repository, KEY));
    assert_eq!(found.len(), 1);
}

#[test]
fn settings_that_cannot_work_are_refused_before_anything_is_made() {
    let folders = with_restic();
    let place = tempfile::tempdir().unwrap();
    let repository = place.path().join("repository");
    let server = Server::start(&folders);
    let mut client = server.connect();
    client.wait_at_most(WITHIN);
    create_network(&mut client, "atlas");
    let right = settings(&repository);

    for wrong in [
        Settings {
            every_hours: 5,
            ..right.clone()
        },
        Settings {
            keep: 0,
            ..right.clone()
        },
        Settings {
            encryption_key: None,
            ..right.clone()
        },
        Settings {
            encryption_key: Some(Secret::new("made-up ")),
            ..right.clone()
        },
        Settings {
            repository: "s3:http://127.0.0.1:1/backup".to_owned(),
            ..right.clone()
        },
        Settings {
            repository: "rest:http://sam:secret@127.0.0.1:1/".to_owned(),
            ..right.clone()
        },
    ] {
        let refused = ask(&mut client, Request::Save(wrong));
        assert_eq!(reason(refused), ErrorReason::InvalidRequest);
    }

    assert!(!repository.exists());
    assert_eq!(status(&mut client), Status::default());
}

#[test]
fn a_machine_without_restic_says_what_is_missing() {
    let folders = Folders::new();
    let place = tempfile::tempdir().unwrap();
    folders.install("restic", "#!/missing/interpreter\n");
    let server = Server::start(&folders);
    let mut client = connect(&server);
    create_network(&mut client, "atlas");

    let refused = ask(
        &mut client,
        Request::Save(settings(&place.path().join("repository"))),
    )
    .unwrap_err();

    assert_eq!(refused.reason, ErrorReason::Unavailable);
    assert!(refused.message.contains("restic was not found"));
}

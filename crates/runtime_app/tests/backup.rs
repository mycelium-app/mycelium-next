#![allow(clippy::unwrap_used)]

mod screen;

use std::{collections::BTreeSet, time::Duration};

use gpui_kit::TestAppContext;
use runtime_app::{
    backup::{bytes, start},
    network::{Changes, set},
    window::Page,
};
use runtime_protocol::{
    backup::{
        self, Run, RunResult, SavedSettings, Settings, Snapshot, Status, Storage, StorageLogin,
    },
    command::{Command, Reply},
    id::{GroupId, MachineId, Timestamp},
    mcp::Secret,
    settings::{Group, Machine, Role, SettingId},
};
use screen::{Screen, atlas_summary, new_network, no_group, refused};

/// Opens the Backup page of a network that is backed up like this.
fn backed_up(runs: Vec<Run>, settings: Changes, cx: &mut TestAppContext) -> Screen {
    let mut screen = Screen::open(Page::Accounts, settings, cx);
    screen.runtime.backup = Status {
        settings: Some(SavedSettings {
            repository: REPOSITORY.to_owned(),
            login_name: Some("runtime-backup".to_owned()),
            every_hours: 6,
            keep: 30,
        }),
        runs,
        next: None,
        running: Vec::new(),
    };
    screen.click("Backup", cx);
    assert!(screen.asked(cx).is_empty());
    screen
}

const REPOSITORY: &str = "s3:https://s3.example.com/runtime-backup";
/// 28 December 2026, 12:00 UTC.
const NOON: u64 = 1_798_459_200_000;
const HOUR: u64 = 60 * 60 * 1000;

fn run(at: u64, name: &str, result: RunResult) -> Run {
    Run {
        at: Timestamp(at),
        machine: MachineId::new(format!("{name}-id")),
        machine_name: name.to_owned(),
        result,
    }
}

fn saved_settings(command: &Command) -> Settings {
    match command {
        Command::Backup(backup::Request::Save(settings)) => settings.clone(),
        command => panic!("not the settings of a backup: {command:?}"),
    }
}

#[gpui_kit::test]
fn backup_is_set_up_with_a_generated_key_that_can_be_copied(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Backup, new_network(), cx);
    screen.click("Set up backup", cx);
    screen.click("Start backing up", cx);
    assert!(screen.asked(cx).is_empty());
    let enter_address = "Enter the address of the repository, such as \
        s3:https://s3.example.com/runtime-backup";
    assert!(screen.sees(enter_address, cx));

    screen.click("Restic repository", cx);
    screen.write(REPOSITORY, cx);
    screen.press("enter", cx);
    assert!(screen.sees("Enter the access key ID", cx));
    screen.click("Access key ID", cx);
    screen.write("runtime-backup", cx);
    screen.click("Secret access key", cx);
    screen.write("made-up", cx);
    screen.click("Copy", cx);
    let copied = cx.read_from_clipboard().and_then(|copied| copied.text());
    let copied = copied.unwrap();
    screen.click("Start backing up", cx);

    let (command, answer) = screen.asked_one(cx);
    assert!(copied.len() >= 32);
    assert_eq!(
        saved_settings(&command),
        Settings {
            repository: REPOSITORY.to_owned(),
            login_name: Some("runtime-backup".to_owned()),
            login_secret: Some(Secret::new("made-up")),
            encryption_key: Some(Secret::new(copied)),
            every_hours: 6,
            keep: 30,
        }
    );
    answer
        .send(refused("The storage could not be reached"))
        .unwrap();
    assert!(screen.sees("The storage could not be reached", cx));

    screen.click("Start backing up", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(!screen.sees("Start backing up", cx));
}

#[gpui_kit::test]
fn a_folder_needs_no_login_and_a_new_key_is_generated_on_request(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Backup, new_network(), cx);
    screen.click("Set up backup", cx);
    screen.click("Copy", cx);
    let first = cx.read_from_clipboard().and_then(|copied| copied.text());
    screen.click("Generate", cx);
    screen.click("Restic repository", cx);
    screen.write("/srv/backup", cx);
    assert!(!screen.sees("Access key ID", cx));

    screen.click("Start backing up", cx);
    let (command, _answer) = screen.asked_one(cx);
    let settings = saved_settings(&command);
    assert_eq!((settings.login_name, settings.login_secret), (None, None));
    let key = settings.encryption_key.unwrap();
    assert_ne!(Some(key.expose().to_owned()), first);
}

#[gpui_kit::test]
fn saved_secrets_stay_until_they_are_replaced(cx: &mut TestAppContext) {
    let mut screen = backed_up(Vec::new(), new_network(), cx);
    screen.click("Settings", cx);
    assert!(!screen.sees("Copy", cx));
    screen.click("Snapshots kept for each machine", cx);
    screen.press("ctrl-a", cx);
    screen.write("none", cx);
    screen.click("Save", cx);
    assert!(screen.sees("Enter how many snapshots to keep, such as 30", cx));

    screen.press("ctrl-a", cx);
    screen.write("5", cx);
    screen.click("Save", cx);
    let (command, answer) = screen.asked_one(cx);
    let settings = saved_settings(&command);
    assert_eq!(
        (settings.login_secret, settings.encryption_key),
        (None, None)
    );
    assert_eq!(settings.keep, 5);
    answer.send(refused("Someone else changed this")).unwrap();

    screen.click("Replace", cx);
    screen.click("Access key ID", cx);
    screen.press("ctrl-a", cx);
    screen.write("another-login", cx);
    screen.click("Save", cx);
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Enter the secret access key", cx));

    screen.click("Secret access key", cx);
    screen.write("made-up", cx);
    screen.click("Save", cx);
    let (command, _answer) = screen.asked_one(cx);
    let settings = saved_settings(&command);
    assert_eq!(settings.login_name.as_deref(), Some("another-login"));
    assert!(settings.encryption_key.is_some());
}

#[gpui_kit::test]
fn the_page_lists_what_was_saved_and_what_went_wrong(cx: &mut TestAppContext) {
    let saved = RunResult::Saved {
        size: 2_310_000_000,
        added: 18_000_000,
    };
    let failed = RunResult::Failed {
        summary: "Couldn't reach storage".to_owned(),
        detail: "The connection was refused".to_owned(),
    };
    let runs = vec![
        run(NOON, "atlas", saved),
        run(NOON - 6 * HOUR, "orion", failed),
    ];
    let screen = backed_up(runs, new_network(), cx);

    assert!(screen.sees(&format!("{}, atlas, Saved", start(Timestamp(NOON))), cx));
    let six_hours_before = start(Timestamp(NOON - 6 * HOUR));
    let failed = format!("{six_hours_before}, orion, Couldn't reach storage");
    assert!(screen.sees(&failed, cx));
    screen.click("Couldn't reach storage", cx);
    assert!(screen.sees("Close", cx));
}

#[gpui_kit::test]
fn groups_that_no_control_plane_node_may_have_are_named(cx: &mut TestAppContext) {
    let willow = MachineId::new("willow-id");
    let worker = Machine {
        name: "willow".to_owned(),
        role: Role::Worker,
        can_change_settings: false,
        vnc: false,
    };
    let experiments = Group {
        name: "Experiments".to_owned(),
        machines: BTreeSet::from([willow.clone()]),
        ..no_group()
    };
    let group = SettingId::Group(Some(GroupId::generate()));
    let settings = vec![
        set(SettingId::Machine(willow), &worker),
        set(group, &experiments),
    ];

    let screen = backed_up(Vec::new(), [new_network(), settings].concat(), cx);

    let warning = "Chats in Experiments are not backed up. They can only be on willow, which is \
        a worker.";
    assert!(screen.sees(warning, cx));
}

#[gpui_kit::test]
fn a_backup_is_started_and_turning_backup_off_is_taken_back_if_refused(cx: &mut TestAppContext) {
    let mut screen = backed_up(Vec::new(), new_network(), cx);
    screen.click("Back up now", cx);
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Backup(backup::Request::BackUpNow));
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());

    screen.click("Settings", cx);
    screen.click("Turn off backup", cx);
    assert!(screen.sees("Set up backup", cx));
    let (command, answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Backup(backup::Request::TurnOff));
    answer.send(refused("Out of contact")).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Back up now", cx));

    cx.executor().advance_clock(Duration::from_secs(1));
    screen.click("Try again", cx);
    let (command, _answer) = screen.asked_one(cx);
    assert_eq!(command, Command::Backup(backup::Request::TurnOff));
}

#[gpui_kit::test]
fn the_page_follows_a_backup_that_runs(cx: &mut TestAppContext) {
    let mut screen = backed_up(Vec::new(), new_network(), cx);
    let saved = RunResult::Saved { size: 1, added: 1 };
    screen.runtime.backup.runs = vec![run(NOON, "atlas", saved)];

    cx.executor().advance_clock(Duration::from_secs(11));
    screen.act(cx, |_, _| ());
    assert!(screen.asked(cx).is_empty());

    assert!(screen.sees(&format!("{}, atlas, Saved", start(Timestamp(NOON))), cx));
}

#[gpui_kit::test]
fn a_new_network_starts_from_a_backup(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, Vec::new(), cx);
    screen.click("Name of this computer", cx);
    screen.press("ctrl-a", cx);
    screen.write("willow", cx);
    screen.click("Restore from a backup", cx);
    for (field, text) in [
        ("Restic repository", REPOSITORY),
        ("Access key ID", "runtime-backup"),
        ("Secret access key", "made-up"),
    ] {
        screen.click(field, cx);
        screen.write(text, cx);
    }

    screen.click("Find snapshots", cx);
    assert!(screen.sees("Enter the encryption key of the backup", cx));
    screen.click("Encryption key", cx);
    screen.write("made-up-key", cx);
    screen.press("enter", cx);
    let (command, answer) = screen.asked_one(cx);
    let storage = Storage {
        repository: REPOSITORY.to_owned(),
        login: Some(StorageLogin {
            name: "runtime-backup".to_owned(),
            secret: Secret::new("made-up"),
        }),
        encryption_key: Secret::new("made-up-key"),
    };
    let find = backup::Request::FindSnapshots(storage.clone());
    assert_eq!(command, Command::Backup(find));
    let snapshot = |at, name: &str| Snapshot {
        at: Timestamp(at),
        network: if name == "willow" { "old" } else { "new" }.to_owned(),
        machine: MachineId::new(format!("{name}-id")),
        machine_name: name.to_owned(),
    };
    let snapshots = vec![
        snapshot(NOON - 9 * HOUR, "willow"),
        snapshot(NOON - 6 * HOUR, "atlas"),
        snapshot(NOON, "atlas"),
        snapshot(NOON + 5, "orion"),
    ];
    answer.send(Ok(Reply::Snapshots(snapshots))).unwrap();
    assert!(screen.sees("Go back to: 28 December 2026, 12:00 UTC", cx));
    let warning = "This starts a new network. If atlas or orion still works, join it instead, or \
        the same chats could run twice.";
    assert!(screen.sees(warning, cx));

    screen.click("Restore", cx);
    let (command, answer) = screen.asked_one(cx);
    let restore = backup::Request::Restore(backup::Restore {
        name: "willow".to_owned(),
        storage,
        network: "new".to_owned(),
        until: Timestamp(NOON + 5),
    });
    assert_eq!(command, Command::Backup(restore));
    let started = new_network().into_iter();
    screen.runtime.settings = started.map(|(id, value)| (id, value.unwrap())).collect();
    screen.runtime.machines = vec![atlas_summary()];
    answer.send(Ok(Reply::Done)).unwrap();
    assert!(screen.asked(cx).is_empty());
    assert!(screen.sees("Add account", cx));
}

#[gpui_kit::test]
fn a_wrong_key_can_be_corrected_before_anything_is_restored(cx: &mut TestAppContext) {
    let mut screen = Screen::open(Page::Accounts, Vec::new(), cx);
    screen.click("Restore from a backup", cx);
    screen.write("/srv/backup", cx);
    screen.click("Encryption key", cx);
    screen.write("wrong", cx);
    screen.press("enter", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(refused("This key does not open it")).unwrap();
    assert!(screen.sees("This key does not open it", cx));

    screen.click("Find snapshots", cx);
    let (_, answer) = screen.asked_one(cx);
    answer.send(Ok(Reply::Snapshots(Vec::new()))).unwrap();
    let nothing = "This repository has no backup of Mycelium Runtime. Check the address";
    assert!(screen.sees(nothing, cx));

    screen.click("Back", cx);
    assert!(screen.sees("Join your network", cx));
}

#[test]
fn sizes_are_short_and_times_are_in_utc() {
    let sizes = [999, 45_000, 18_400_000, 2_310_000_000, 1_500_000_000_000];
    assert_eq!(
        sizes.map(bytes),
        ["999 B", "45 kB", "18 MB", "2.31 GB", "1.50 TB"]
    );
    assert!(start(Timestamp(NOON)).ends_with(", 12:00"));
}

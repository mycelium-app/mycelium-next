#![allow(clippy::unwrap_used)]

use runtime_backup::{
    Origin, Saved, check_address, newest_of_each,
    schedule::{is_interval, last_due, next_due},
};
use runtime_protocol::{
    backup::StorageKind,
    id::{MachineId, Timestamp},
};

const HOUR: u64 = 60 * 60 * 1000;
/// 28 December 2026, 00:00 UTC.
const MIDNIGHT: u64 = 1_798_416_000_000;

fn saved(machine: &str, series: &str, at: u64, ledger_at: u64) -> Saved {
    Saved {
        id: format!("{machine}-{at}"),
        at: Timestamp(at),
        origin: Origin {
            machine: MachineId::new(machine),
            machine_name: machine.to_owned(),
            series: series.to_owned(),
            ledger_at,
        },
        size: 0,
        added: 0,
    }
}

fn ids(snapshots: &[Saved]) -> Vec<&str> {
    snapshots.iter().map(|it| it.id.as_str()).collect()
}

#[test]
fn backups_are_due_at_the_same_times_each_day() {
    let now = Timestamp(MIDNIGHT + 13 * HOUR + 5);

    assert_eq!(last_due(6, now), Timestamp(MIDNIGHT + 12 * HOUR));
    assert_eq!(next_due(6, now), Timestamp(MIDNIGHT + 18 * HOUR));
    assert_eq!(next_due(24, now), Timestamp(MIDNIGHT + 24 * HOUR));
    let due = Timestamp(MIDNIGHT + 12 * HOUR);
    assert_eq!(last_due(6, due), due);
}

#[test]
fn an_interval_that_does_not_divide_a_day_is_refused() {
    let accepted: Vec<u32> = (0..30).filter(|hours| is_interval(*hours)).collect();

    assert_eq!(accepted, [1, 2, 3, 4, 6, 8, 12, 24]);
}

#[test]
fn a_restore_takes_the_newest_of_each_machine_up_to_the_chosen_time() {
    let all = [
        saved("atlas", "one", 10, 1),
        saved("orion", "one", 11, 2),
        saved("atlas", "one", 20, 5),
        saved("orion", "one", 30, 9),
    ];

    assert_eq!(
        ids(&newest_of_each(&all, "one", Timestamp(25))),
        ["atlas-20", "orion-11"]
    );
    assert_eq!(
        ids(&newest_of_each(&all, "one", Timestamp(99))),
        ["orion-30", "atlas-20"]
    );
    assert!(newest_of_each(&all, "one", Timestamp(9)).is_empty());
}

#[test]
fn a_network_that_was_restored_is_not_mixed_with_the_one_before() {
    let all = [
        saved("atlas", "one", 10, 900),
        saved("orion", "one", 11, 901),
        saved("willow", "two", 20, 3),
    ];

    assert_eq!(
        ids(&newest_of_each(&all, "two", Timestamp(99))),
        ["willow-20"]
    );
    assert_eq!(
        ids(&newest_of_each(&all, "one", Timestamp(99))),
        ["orion-11", "atlas-10"]
    );
}

#[test]
fn an_address_with_a_login_or_an_option_in_it_is_refused() {
    for (address, kind) in [
        ("s3:https://s3.example.com/runtime-backup", StorageKind::S3),
        (
            "rest:https://backup.example.com:8000/atlas/",
            StorageKind::Rest,
        ),
        ("sftp:sam@backup.example.com:/runtime", StorageKind::Sftp),
        (
            "sftp://sam@backup.example.com:2222//runtime",
            StorageKind::Sftp,
        ),
        ("rclone:storage:runtime", StorageKind::Rclone),
        ("/srv/backup", StorageKind::Folder),
    ] {
        assert_eq!(check_address(address).unwrap(), kind, "{address}");
    }

    for address in [
        "",
        "backup",
        "s3:",
        "gs:bucket:/",
        "rest:https://sam:secret@backup.example.com/",
        "sftp:-oProxyCommand=true:/runtime",
        "sftp://-oProxyCommand=true//runtime",
        "rclone:--config=/tmp/other:runtime",
        "rclone::sftp,ssh=true:runtime",
        "rclone:storage,ssh=true:runtime",
        "/srv/backup\n",
    ] {
        assert!(check_address(address).is_err(), "{address}");
    }
}

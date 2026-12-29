#![allow(clippy::unwrap_used)]

use std::{fs, net::TcpListener, path::PathBuf};

use runtime_backup::{Error, Origin, Repository};
use runtime_protocol::{
    backup::{Storage, StorageLogin},
    id::MachineId,
    mcp::Secret,
};
use tempfile::TempDir;

struct Place(TempDir);

impl Place {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn storage(&self, key: &str) -> Storage {
        Storage {
            repository: self.folder("repository").to_str().unwrap().to_owned(),
            login: None,
            encryption_key: Secret::new(key),
        }
    }

    fn open(&self, storage: &Storage) -> Repository {
        Repository::new("restic".into(), self.folder("cache"), storage).unwrap()
    }

    fn folder(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn filled(&self, name: &str, text: &str) -> PathBuf {
        let folder = self.folder(name);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("file"), text).unwrap();
        folder
    }
}

fn of(name: &str) -> Origin {
    Origin {
        machine: MachineId::new(format!("{name}-id")),
        machine_name: name.to_owned(),
        series: "first".to_owned(),
        ledger_at: 7,
    }
}

#[tokio::test]
async fn a_folder_comes_back_as_it_was_and_the_snapshot_says_whose_it_is() {
    let place = Place::new();
    let repository = place.open(&place.storage("made-up"));
    repository.open_or_create().await.unwrap();
    let folder = place.filled("atlas", "what atlas knows");

    repository.back_up(&folder, &of("atlas")).await.unwrap();
    let saved = repository.snapshots().await.unwrap();
    repository
        .restore(&saved[0], &place.folder("restored"))
        .await
        .unwrap();

    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].origin, of("atlas"));
    assert_eq!(saved[0].size, 16);
    assert!(saved[0].added > 0);
    let restored = fs::read_to_string(place.folder("restored/file"));
    assert_eq!(restored.unwrap(), "what atlas knows");
}

#[tokio::test]
async fn only_the_chosen_number_of_snapshots_stays_for_each_machine() {
    let place = Place::new();
    let repository = place.open(&place.storage("made-up"));
    repository.open_or_create().await.unwrap();
    for text in ["one", "two", "three"] {
        for name in ["atlas", "orion"] {
            let folder = place.filled(name, text);
            repository.back_up(&folder, &of(name)).await.unwrap();
        }
    }

    repository
        .keep_newest(&of("atlas").machine, 2)
        .await
        .unwrap();

    let saved = repository.snapshots().await.unwrap();
    let count = |name| saved.iter().filter(|it| it.origin == of(name)).count();
    assert_eq!((count("atlas"), count("orion")), (2, 3));
    let newest = saved.iter().rfind(|it| it.origin == of("atlas")).unwrap();
    let to = place.folder("restored");
    repository.restore(newest, &to).await.unwrap();
    assert_eq!(fs::read_to_string(to.join("file")).unwrap(), "three");
}

#[tokio::test]
async fn a_wrong_key_and_an_empty_place_are_told_apart() {
    let place = Place::new();
    let right = place.open(&place.storage("made-up"));
    assert!(matches!(right.open().await, Err(Error::NoRepository)));
    right.open_or_create().await.unwrap();

    let wrong = place.open(&place.storage("another"));

    assert!(matches!(wrong.open().await, Err(Error::WrongKey)));
    let made = wrong.open_or_create().await;
    assert!(matches!(made, Err(Error::WrongKey)));
}

#[tokio::test]
async fn only_the_new_key_opens_the_repository_once_the_old_one_is_removed() {
    let place = Place::new();
    let old = place.open(&place.storage("made-up"));
    old.open_or_create().await.unwrap();
    let new = place.open(&place.storage("made-up-too"));

    let old_key = old.current_key().await.unwrap();
    old.add_key(&Secret::new("made-up-too")).await.unwrap();
    old.open().await.unwrap();
    new.remove_key(&old_key).await.unwrap();
    new.remove_key(&old_key).await.unwrap();

    new.open().await.unwrap();
    assert!(matches!(old.open().await, Err(Error::WrongKey)));
}

#[tokio::test]
async fn a_storage_that_does_not_answer_is_given_up_on() {
    let place = Place::new();
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let storage = Storage {
        repository: format!("s3:http://127.0.0.1:{port}/backup"),
        login: Some(StorageLogin {
            name: "runtime-backup".to_owned(),
            secret: Secret::new("made-up"),
        }),
        encryption_key: Secret::new("made-up"),
    };

    let opened = place.open(&storage).open().await;

    assert!(matches!(opened, Err(Error::Unreachable(_))), "{opened:?}");
}

#[tokio::test]
async fn a_missing_restic_is_named() {
    let place = Place::new();
    let missing = place.folder("missing");
    let storage = place.storage("made-up");
    let repository = Repository::new(missing, place.folder("cache"), &storage).unwrap();

    let opened = repository.open().await;

    assert!(matches!(opened, Err(Error::ResticMissing)));
}

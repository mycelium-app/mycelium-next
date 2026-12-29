#![allow(dead_code, reason = "each file of tests uses another part")]

pub mod site;

use std::{
    collections::BTreeMap,
    env,
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Command,
    sync::Arc,
};

use futures_util::FutureExt;
use runtime_protocol::app::Terminal;
use tempfile::TempDir;
use workspaces_protocol::git::{Reply, Repository, Request, State};
use workspaces_server::git::{Git, GitError, Prepare};

/// A repository of its own, whose Git never reads the settings of this machine.
pub struct Folder {
    folder: TempDir,
}

impl Folder {
    pub fn empty() -> Self {
        Self {
            folder: TempDir::new().unwrap(),
        }
    }

    /// Has one commit on `main`, with `list.txt` holding the lines 1 to 20.
    pub fn repository() -> Self {
        let folder = Self::empty();
        folder.git(&["init", "--quiet", "--initial-branch=main"]);
        folder.git(&["config", "user.name", "Sam"]);
        folder.git(&["config", "user.email", "sam@example.com"]);
        folder.write("list.txt", &numbers(1..=20));
        folder.commit("Add a list");
        folder
    }

    pub fn path(&self) -> &Path {
        self.folder.path()
    }

    pub fn write(&self, file: &str, text: &str) {
        let path = self.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    pub fn read(&self, file: &str) -> String {
        fs::read_to_string(self.path().join(file)).unwrap()
    }

    pub fn commit(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--message", message]);
    }

    pub fn git(&self, arguments: &[&str]) -> String {
        let output = Command::new("git")
            .args(arguments)
            .current_dir(self.path())
            .env_clear()
            .envs(environment(self.path()))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Puts a program before those of this machine. It is a script for `sh`.
    pub fn program(&self, name: &str, script: &str) {
        let place = format!(".git/programs/{name}");
        self.write(&place, &format!("#!/bin/sh\n{script}"));
        let path = self.path().join(place);
        fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
    }

    pub fn prepare(&self) -> Prepare {
        let folder = self.path().to_owned();
        Arc::new(move |command: Vec<String>| {
            let prepared = Terminal {
                program: command[0].clone(),
                arguments: command[1..].to_vec(),
                environment: environment(&folder),
                folder: folder.to_string_lossy().into_owned(),
            };
            async move { Ok(prepared) }.boxed()
        })
    }

    pub async fn ask(&self, request: Request) -> Result<Reply, GitError> {
        self.shared_git().answer(request).await
    }

    /// Its clones take turns.
    pub fn shared_git(&self) -> Git {
        Git::new(self.prepare(), Arc::default())
    }

    /// The state after a request that must succeed.
    pub async fn state_after(&self, request: Request) -> Repository {
        match self.ask(request).await.unwrap() {
            Reply::State(State::Repository(repository)) => repository,
            other => panic!("not the state of a repository: {other:?}"),
        }
    }
}

pub fn numbers(range: impl Iterator<Item = u32>) -> String {
    range.map(|number| format!("{number}\n")).collect()
}

pub fn environment(home: &Path) -> BTreeMap<String, String> {
    let programs = home.join(".git/programs");
    let path = format!("{}:{}", programs.display(), env::var("PATH").unwrap());
    [
        ("PATH", path.as_str()),
        ("HOME", &home.join(".git").to_string_lossy()),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ]
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .into()
}

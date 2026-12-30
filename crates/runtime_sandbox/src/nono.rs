use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

use crate::{
    profile::{FOLDER_VARIABLES, PrivateFolders},
    settings::Settings,
};

/// `nono` goes on without its files for opening a browser if it cannot make them, and
/// leaves about 40 MB behind if it can and is killed.
const NO_TEMPORARY_FOLDER: &str = "/dev/null";

/// How this chat starts `nono`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Nono {
    program: PathBuf,
    home: PathBuf,
    limits: Vec<String>,
}

impl Nono {
    pub fn new(settings: &Settings, private: &PrivateFolders) -> Self {
        let policy = &settings.policy;
        let mut limits = Vec::new();
        if let Some(megabytes) = policy.memory_megabytes {
            limits.extend(["--memory".to_owned(), format!("{megabytes}M")]);
        }

        if let Some(processes) = policy.processes {
            limits.extend(["--max-processes".to_owned(), processes.to_string()]);
        }

        Self {
            program: settings.nono.clone(),
            home: private.nono.clone(),
            limits,
        }
    }

    /// What runs in the sandbox still has to be added.
    pub fn command(&self, profile: &Path) -> Command {
        let mut nono = Command::new(&self.program);
        for (name, _) in env::vars_os() {
            if name.to_string_lossy().starts_with("NONO_") {
                nono.env_remove(name);
            }
        }

        for name in FOLDER_VARIABLES {
            nono.env_remove(name);
        }

        nono.args(["run", "--silent", "--no-rollback", "--no-audit"])
            .args(["--no-diagnostics", "--profile"])
            .arg(profile)
            .args(&self.limits)
            .arg("--")
            .env("HOME", &self.home)
            .env("TMPDIR", NO_TEMPORARY_FOLDER)
            .env("NONO_NO_UPDATE_CHECK", "1");

        nono
    }
}

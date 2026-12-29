use std::{
    env, io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use runtime_protocol::{backup::Storage, mcp::Secret};
use serde::Deserialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStderr, Command},
    time::timeout,
};

use crate::{error::Error, storage::login_variables};

/// Of the server's own environment, these would change where restic goes.
const LEFT_OUT: [&str; 4] = ["RESTIC_", "AWS_", "B2_", "AZURE_"];
const TRIES_AT_MOST: usize = 3;
const OPENS_WITHIN: Duration = Duration::from_secs(90);
const SSH: &str = "sftp.args=-oBatchMode=yes -oConnectTimeout=15 -oServerAliveInterval=15 -oServerAliveCountMax=4";

/// How long to wait for a storage that does not answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Patience {
    /// A person waits, or a longer step comes after this one.
    Short,
    /// Until restic itself gives up.
    Long,
}

pub struct Restic {
    program: PathBuf,
    variables: Vec<(&'static str, String)>,
    cache: PathBuf,
}

#[derive(Deserialize)]
struct LastWords {
    message: String,
}

impl Restic {
    pub fn new(program: PathBuf, cache: PathBuf, storage: &Storage) -> Result<Self, Error> {
        let mut variables = login_variables(storage)?;
        variables.push(("RESTIC_REPOSITORY", storage.repository.clone()));
        let key = storage.encryption_key.expose().to_owned();
        variables.push(("RESTIC_PASSWORD", key));
        Ok(Self {
            program,
            variables,
            cache,
        })
    }

    /// What restic prints. It is stopped if the result is dropped.
    pub async fn run(
        &self,
        arguments: &[&str],
        folder: Option<&Path>,
        input: Option<&Secret>,
        patience: Patience,
    ) -> Result<Vec<u8>, Error> {
        let mut command = Command::new(&self.program);
        for (name, _) in env::vars_os() {
            let text = name.to_string_lossy();
            if LEFT_OUT.iter().any(|start| text.starts_with(start)) {
                command.env_remove(&name);
            }
        }

        command
            .envs(self.variables.iter().map(|(name, value)| (name, value)))
            .env("RESTIC_CACHE_DIR", &self.cache)
            .args(["--json", "-o", SSH])
            .args(arguments)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(folder) = folder {
            command.current_dir(folder);
        }

        let mut restic = command.spawn().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => Error::ResticMissing,
            _ => error.into(),
        })?;
        let (stdin, stdout, stderr) = (
            restic.stdin.take(),
            restic.stdout.take(),
            restic.stderr.take(),
        );
        let work = async {
            let write = async {
                if let (Some(mut stdin), Some(input)) = (stdin, input) {
                    stdin.write_all(input.expose().as_bytes()).await?;
                    stdin.write_all(b"\n").await?;
                }

                Ok(())
            };
            let read = async {
                let mut printed = Vec::new();
                if let Some(mut stdout) = stdout {
                    stdout.read_to_end(&mut printed).await?;
                }

                Ok(printed)
            };
            let ((), printed, complaint) =
                tokio::try_join!(write, read, complaints(stderr, patience))?;
            let status = restic.wait().await?;
            if status.success() {
                return Ok(printed);
            }

            Err(Error::said(status.code(), &complaint))
        };
        if patience == Patience::Long {
            return work.await;
        }

        timeout(OPENS_WITHIN, work)
            .await
            .unwrap_or_else(|_| Err(Error::Unreachable("it did not answer in time".to_owned())))
    }
}

/// The last line that restic wrote about a problem. Fails while restic still tries
/// again if that is no use waiting for.
async fn complaints(stderr: Option<ChildStderr>, patience: Patience) -> Result<String, Error> {
    let Some(stderr) = stderr else {
        return Ok(String::new());
    };
    let mut lines = BufReader::new(stderr).lines();
    let mut last = String::new();
    let mut tries = 0;
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }

        let words = serde_json::from_str::<LastWords>(&line);
        last = words.map_or(line, |words| words.message);
        if last.contains("retrying after") {
            tries += 1;
            if tries == TRIES_AT_MOST && patience == Patience::Short {
                return Err(match Error::said(None, &last) {
                    Error::Failed(message) => Error::Unreachable(message),
                    error => error,
                });
            }
        }
    }

    Ok(last)
}

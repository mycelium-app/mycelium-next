use std::{process::Stdio, sync::Arc, time::Duration};

use futures_util::future::BoxFuture;
use runtime_protocol::app::Terminal;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{Mutex, MutexGuard},
    time::timeout,
};

use super::GitError;

/// Prepares a program and its arguments to run in a chat's folder, under the
/// chat's policy.
pub type Prepare =
    Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, Result<Terminal, String>> + Send + Sync>;

/// How long a person has to answer whether Git may reach a server.
pub(super) const LONGEST_WAIT: Duration = Duration::from_secs(30 * 60);
const LONGEST_RUN: Duration = Duration::from_secs(120);
const LARGEST_OUTPUT: u64 = 8 * 1024 * 1024;
const LARGEST_ERROR: u64 = 64 * 1024;

const ALWAYS: [&str; 7] = [
    "GIT_TERMINAL_PROMPT=0",
    "GIT_EDITOR=true",
    "GIT_OPTIONAL_LOCKS=0",
    "git",
    "--no-pager",
    "-c",
    "core.quotePath=false",
];

pub struct Output {
    pub code: i32,
    pub bytes: Vec<u8>,
    pub error: String,
    /// There was more than is kept.
    pub is_cut: bool,
}

impl Output {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes).trim_end().to_owned()
    }

    /// The fields between zero bytes.
    pub fn fields(&self) -> Vec<String> {
        let text = String::from_utf8_lossy(&self.bytes);
        let text = text.strip_suffix('\0').unwrap_or(&text);
        if text.is_empty() {
            return Vec::new();
        }

        text.split('\0').map(str::to_owned).collect()
    }

    pub fn refusal(&self) -> GitError {
        let text = self.text();
        let said = [self.error.trim(), text.as_str()]
            .into_iter()
            .find(|said| !said.is_empty());
        GitError::Refused(said.unwrap_or("Git gave no reason").to_owned())
    }
}

/// What waits for each other in one folder.
#[derive(Default)]
pub struct Turns {
    /// Held while something in the folder changes.
    change: Mutex<()>,
    /// Held while a pull request is opened, which can take long.
    propose: Mutex<()>,
}

#[derive(Clone)]
pub struct Git {
    prepare: Prepare,
    turns: Arc<Turns>,
}

impl Git {
    /// `turns` are the same for everything that works on one folder.
    pub fn new(prepare: Prepare, turns: Arc<Turns>) -> Self {
        Self { prepare, turns }
    }

    pub(super) async fn turn(&self) -> MutexGuard<'_, ()> {
        self.turns.change.lock().await
    }

    pub(super) async fn turn_to_propose(&self) -> MutexGuard<'_, ()> {
        self.turns.propose.lock().await
    }

    /// Fails if Git does.
    pub async fn run<S: AsRef<str>>(&self, arguments: &[S]) -> Result<Output, GitError> {
        let output = self.try_run(arguments, &[]).await?;
        if output.code != 0 && !output.is_cut {
            return Err(output.refusal());
        }

        Ok(output)
    }

    /// Whatever code Git ends with.
    pub async fn try_run<S: AsRef<str>>(
        &self,
        arguments: &[S],
        input: &[u8],
    ) -> Result<Output, GitError> {
        self.run_for(LONGEST_RUN, arguments, input).await
    }

    pub(super) async fn run_for<S: AsRef<str>>(
        &self,
        longest: Duration,
        arguments: &[S],
        input: &[u8],
    ) -> Result<Output, GitError> {
        let arguments = arguments.iter().map(|argument| argument.as_ref());
        let command: Vec<&str> = ALWAYS.into_iter().chain(arguments).collect();
        self.run_program(longest, &command, input).await
    }

    /// Runs any program, after the variables that are set for it.
    pub(super) async fn run_program(
        &self,
        longest: Duration,
        command: &[&str],
        input: &[u8],
    ) -> Result<Output, GitError> {
        let command = ["env", "LC_ALL=C"].iter().chain(command);
        let command = command.map(|part| (*part).to_owned());
        let prepared = (self.prepare)(command.collect()).await;
        let prepared = prepared.map_err(GitError::NotPrepared)?;
        let mut child = Command::new(&prepared.program)
            .args(&prepared.arguments)
            .env_clear()
            .envs(&prepared.environment)
            .current_dir(&prepared.folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let write = async move {
            if let Some(mut stdin) = stdin {
                let written = stdin.write_all(input).await;
                drop(written);
            }
        };
        let read = async {
            let streams = async {
                tokio::join!(
                    write,
                    read_up_to(stdout, LARGEST_OUTPUT),
                    read_up_to(stderr, LARGEST_ERROR)
                )
            };
            let ((), bytes, error) = streams.await;
            let is_cut = bytes.len() as u64 > LARGEST_OUTPUT;
            let status = child.wait().await?;
            Ok(Output {
                code: status.code().unwrap_or(-1),
                bytes,
                error: String::from_utf8_lossy(&error).into_owned(),
                is_cut,
            })
        };
        let ended = timeout(longest, read).await;
        ended.unwrap_or(Err(GitError::TooSlow))
    }

    /// Whether Git ends without an error.
    pub async fn holds<S: AsRef<str>>(&self, arguments: &[S]) -> Result<bool, GitError> {
        let output = self.try_run(arguments, &[]).await?;
        Ok(output.code == 0)
    }

    /// What Git prints, or `None` if it fails or prints nothing.
    pub async fn ask<S: AsRef<str>>(&self, arguments: &[S]) -> Result<Option<String>, GitError> {
        let output = self.try_run(arguments, &[]).await?;
        let text = output.text();
        Ok((output.code == 0 && !text.is_empty()).then_some(text))
    }
}

async fn read_up_to(stream: Option<impl AsyncRead + Unpin>, most: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(stream) = stream {
        let read = stream.take(most + 1).read_to_end(&mut bytes).await;
        drop(read);
    }

    bytes
}

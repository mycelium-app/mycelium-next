//! The newest commits of the branches a duty waits for.

use std::{process::Stdio, time::Duration};

use runtime_client::app::Runtime;
use runtime_protocol::{
    app,
    command::{Command, Reply},
    id::ChatId,
};
use swarm_protocol::agent::Heads;
use tokio::{io::AsyncReadExt, process, time::timeout};

const LONGEST_WAIT: Duration = Duration::from_secs(20);
const MOST_BRANCHES: usize = 100;
const LONGEST_OUTPUT: u64 = 1024 * 1024;
/// Git asks for no password, because nobody could answer.
const LIST_BRANCHES: [&str; 8] = [
    "env",
    "GIT_TERMINAL_PROMPT=0",
    "GIT_SSH_COMMAND=ssh -oBatchMode=yes",
    "git",
    "ls-remote",
    "--heads",
    "--",
    "origin",
];

/// `None` if the repository or its remote cannot be read now.
///
/// Git runs as the chat's agent may, in its sandbox: the agent can write the
/// address of `origin`, and programs for Git to run, into the repository.
pub async fn heads(runtime: &Runtime, chat: ChatId, prefix: &str) -> Option<Heads> {
    let command = LIST_BRANCHES.map(str::to_owned).to_vec();
    let prepare = app::Command::PrepareTerminal {
        chat,
        command: Some(command),
    };
    let prepared = runtime.request(Command::App(prepare)).await;
    let Ok(Reply::App(app::Reply::Terminal(prepared))) = prepared else {
        return None;
    };

    let mut git = process::Command::new(&prepared.program)
        .args(&prepared.arguments)
        .env_clear()
        .envs(&prepared.environment)
        .current_dir(&prepared.folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let output = git.stdout.take()?;
    let finished = timeout(LONGEST_WAIT, async {
        let mut bytes = Vec::new();
        let read = output.take(LONGEST_OUTPUT).read_to_end(&mut bytes).await;
        let ended = git.wait().await;
        (read.is_ok() && ended.is_ok_and(|ended| ended.success())).then_some(bytes)
    });
    let output = finished.await.ok()??;
    Some(matching(&String::from_utf8_lossy(&output), prefix))
}

/// The branches that start with `prefix`, from the output of `git ls-remote`.
fn matching(output: &str, prefix: &str) -> Heads {
    let lines = output.lines().filter_map(|line| line.split_once('\t'));
    lines
        .filter_map(|(commit, name)| Some((name.strip_prefix("refs/heads/")?, commit)))
        .filter(|(branch, _)| branch.starts_with(prefix))
        .take(MOST_BRANCHES)
        .map(|(branch, commit)| (branch.to_owned(), commit.to_owned()))
        .collect()
}

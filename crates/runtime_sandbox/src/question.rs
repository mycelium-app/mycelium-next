//! Questions for a person. Whoever owns the approvals socket answers them.
//!
//! One connection carries one question: a line of JSON, answered by a line of
//! JSON. Anything else, or a closed connection, means no.

use std::path::Path;

use anyhow::bail;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Question {
    /// The agent wants to reach a site the policy does not list.
    Site { host: String, port: u16 },
    /// A command wants to make this request with its login.
    Login {
        command: String,
        method: String,
        address: String,
        path: String,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answer {
    allow: bool,
}

/// Dropping this withdraws the question, by hanging up.
pub async fn ask(approvals: &Path, question: &Question) -> bool {
    match try_ask(approvals, question).await {
        Ok(allow) => allow,
        Err(error) => {
            eprintln!("runtime_sandbox: nobody could be asked: {error}");
            false
        }
    }
}

async fn try_ask(approvals: &Path, question: &Question) -> anyhow::Result<bool> {
    let mut line = serde_json::to_string(question)?;
    line.push('\n');
    let mut stream = UnixStream::connect(approvals).await?;
    stream.write_all(line.as_bytes()).await?;
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).await?;
    if !answer.ends_with('\n') {
        bail!("the answer was cut off");
    }

    let answer: Answer = serde_json::from_str(&answer)?;

    Ok(answer.allow)
}

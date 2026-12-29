use std::{error::Error, fs, path::PathBuf};

use acp_mock::{agent::MockAgent, script::Script};
use clap::Parser;

/// A pretend agent that speaks ACP version 2 and follows a script.
#[derive(Parser)]
struct Arguments {
    /// A JSON file that says what each prompt does. Without it, every prompt is echoed.
    #[arg(long)]
    script: Option<PathBuf>,

    /// A folder that keeps sessions, so another process can resume them.
    #[arg(long)]
    sessions: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let arguments = Arguments::parse();
    let script = match arguments.script {
        Some(path) => serde_json::from_str(&fs::read_to_string(path)?)?,
        None => Script::default(),
    };
    MockAgent::new(script, arguments.sessions).run().await?;
    Ok(())
}

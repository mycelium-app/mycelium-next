use std::{path::PathBuf, process::ExitCode};

use clap::Parser;
use runtime_protocol::client;

mod app;
mod bridge;
mod link;
mod session;
mod v1;

/// Lets an app that speaks the Agent Client Protocol, such as Zed, use the
/// chats of Mycelium Runtime. The app starts it and talks to it over stdin and
/// stdout.
#[derive(Parser)]
#[command(version)]
struct Arguments {
    /// The folder of Runtime's sockets, if Runtime was started with another one
    #[arg(long)]
    runtime_dir: Option<PathBuf>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let arguments = Arguments::parse();
    let Some(folder) = arguments.runtime_dir.or_else(client::runtime_folder) else {
        eprintln!("runtime_connect: set XDG_RUNTIME_DIR, or pass --runtime-dir");
        return ExitCode::FAILURE;
    };

    let code = match bridge::run(client::socket_in(&folder)).await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("runtime_connect: {error}");
            1
        }
    };
    std::process::exit(code)
}

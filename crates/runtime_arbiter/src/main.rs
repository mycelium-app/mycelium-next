use std::{
    env,
    io::{IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use runtime_arbiter::{Folder, confirm, find, serve};
use runtime_mesh::{JoinCode, Mesh, Settings};
use runtime_protocol::release_version;
use runtime_update::{FINISH_UPDATE, Installation, RELEASES, finish};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    signal,
};

const VERSION: &str = release_version!();
const ADVICE: &str = "the arbiter stopped. If its copy of the ledger is damaged, do not delete \
                      only that file: remove the arbiter from the network, and join again with an \
                      empty folder";

/// The third vote of a Mycelium Runtime network. It cannot read what it stores.
#[derive(Parser)]
#[command(version = VERSION)]
struct Arguments {
    /// Where the arbiter keeps its key and its copy of the ledger.
    #[arg(long)]
    folder: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Join a network with the code one of its machines shows. The code is read
    /// from standard input, because other users can see the arguments.
    Join,
    /// Vote. Start it with the server.
    Run {
        /// Where new versions of Mycelium Runtime are published
        #[arg(long, env = "MYCELIUM_RUNTIME_RELEASES", default_value = RELEASES)]
        releases: String,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if env::args_os()
        .nth(1)
        .is_some_and(|action| action == FINISH_UPDATE)
    {
        return Ok(finish(env::args_os().skip(2)).await?);
    }

    let arguments = Arguments::parse();
    let folder = Folder::open(&arguments.folder)?;
    match arguments.command {
        Command::Join => join(&folder).await,
        Command::Run { releases } => run(&folder, &releases).await,
    }
}

async fn start_mesh(folder: &Folder) -> anyhow::Result<Mesh> {
    let settings = Settings {
        secret: folder.secret()?,
        local_discovery: true,
    };
    Ok(Mesh::start(settings).await?)
}

async fn join(folder: &Folder) -> anyhow::Result<()> {
    if folder.joined()?.is_some() {
        bail!("this arbiter already belongs to a network. Use an empty folder to join another");
    }

    if std::io::stdin().is_terminal() {
        print!("Join code: ");
        std::io::stdout().flush()?;
    }

    let mut input = BufReader::new(tokio::io::stdin());
    let mut code = String::new();
    input.read_line(&mut code).await?;
    let code: JoinCode = code.parse()?;

    let mesh = start_mesh(folder).await?;
    let joining = find(&mesh, &code).await?;
    println!("The other machine has to show the same pictures in the same order:");
    for picture in joining.pictures() {
        println!("  {} {}", picture.emoji, picture.name);
    }

    print!("Type yes if they are the same: ");
    std::io::stdout().flush()?;
    let mut answer = String::new();
    input.read_line(&mut answer).await?;
    if answer.trim() != "yes" {
        bail!("not joined");
    }

    println!("Confirm on the other machine too.");
    folder.save_joined(&confirm(&mesh, joining, &code).await?)?;
    mesh.close().await;
    println!("Joined. Start the arbiter with the command run.");
    Ok(())
}

async fn run(folder: &Folder, releases: &str) -> anyhow::Result<()> {
    let joined = folder
        .joined()?
        .context("this arbiter has not joined a network. Use the command join first")?;
    let mesh = Arc::new(start_mesh(folder).await?);
    let installation = Installation::of(&env::current_exe()?, releases, VERSION);
    let mut stop = signal::unix::signal(signal::unix::SignalKind::terminate())?;
    tokio::select! {
        failed = serve(mesh, joined, folder, installation) => match failed.context(ADVICE)? {},
        _ = stop.recv() => Ok(()),
        interrupted = signal::ctrl_c() => Ok(interrupted?),
    }
}

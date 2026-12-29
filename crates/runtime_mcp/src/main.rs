use std::path::PathBuf;

use clap::{Parser, Subcommand};

/// MCP servers for Mycelium Runtime's chats. Started by Runtime, not by hand.
#[derive(Parser)]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs beside the server on a control plane node.
    Serve {
        /// The file that records every call.
        #[arg(long)]
        audit: PathBuf,
    },
    /// Runs beside an agent, which starts it as its MCP server.
    Attach {
        /// Holds the server's port and, on the next line, this chat's token.
        file: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match Arguments::parse().command {
        Command::Serve { audit } => {
            runtime_mcp::serve(tokio::io::stdin(), tokio::io::stdout(), &audit).await
        }
        Command::Attach { file } => {
            runtime_mcp::attach(tokio::io::stdin(), tokio::io::stdout(), &file).await
        }
    }
}

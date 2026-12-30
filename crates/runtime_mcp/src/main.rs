use std::{path::PathBuf, time::Duration};

use clap::{Parser, Subcommand};
use runtime_mcp::Waits;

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
        /// How long a person has to say whether a sign-in may replace another.
        #[arg(long, hide = true, default_value_t = 10 * 60 * 1000)]
        answer_within_ms: u64,
        /// When to try again for earlier sign-ins that could not be handled.
        #[arg(long, hide = true, default_value_t = 60 * 1000)]
        retry_earlier_after_ms: u64,
        /// When to read the list of a router again that cannot say that it changed.
        #[arg(long, hide = true, default_value_t = 60 * 1000)]
        reread_router_after_ms: u64,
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
        Command::Serve {
            audit,
            answer_within_ms,
            retry_earlier_after_ms,
            reread_router_after_ms,
        } => {
            let waits = Waits {
                answer: Duration::from_millis(answer_within_ms),
                earlier: Duration::from_millis(retry_earlier_after_ms),
                reread: Duration::from_millis(reread_router_after_ms),
            };
            runtime_mcp::serve(tokio::io::stdin(), tokio::io::stdout(), &audit, waits).await
        }
        Command::Attach { file } => {
            runtime_mcp::attach(tokio::io::stdin(), tokio::io::stdout(), &file).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_has_ten_minutes_to_answer_and_what_is_left_is_tried_every_minute() {
        let arguments = Arguments::parse_from(["runtime_mcp", "serve", "--audit", "calls.db"]);

        let Command::Serve {
            answer_within_ms,
            retry_earlier_after_ms,
            ..
        } = arguments.command
        else {
            panic!("not serve");
        };
        assert_eq!(answer_within_ms, 600_000);
        assert_eq!(retry_earlier_after_ms, 60_000);
    }
}

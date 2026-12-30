//! The server of Workspaces, which Runtime runs on every machine that has agents.

mod answers;
mod assistants;
mod change;
mod desktop;
mod files;
mod folders;
pub mod git;
mod goals;
mod import;
pub mod mycelium;
mod problem;
mod schedules;
mod server;
mod store;
mod terminals;
mod tools;
mod watch;
mod window;
mod workflows;

use std::sync::Arc;

use runtime_client::app::Runtime;
use runtime_protocol::{command::FromServer, id::Timestamp};
use tokio::sync::mpsc;

/// Tells the time.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Works until Runtime stops, which ends `messages`.
pub async fn run(runtime: Runtime, messages: mpsc::UnboundedReceiver<FromServer>, clock: Clock) {
    let server = server::Server::new(runtime, clock);
    tokio::select! {
        () = server.listen(messages) => {}
        () = server.tend_goals() => {}
        () = server.keep_schedules() => {}
        () = server.run_workflows() => {}
    }
}

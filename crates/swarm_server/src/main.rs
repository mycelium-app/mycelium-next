use anyhow::Result;
use swarm_server::server;

#[tokio::main]
async fn main() -> Result<()> {
    let (runtime, events) = runtime_client::app::connect().await?;
    server::run(runtime, events).await;
    Ok(())
}

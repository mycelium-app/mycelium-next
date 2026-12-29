use anyhow::Result;
use memory_server::server;
use runtime_client::app;

#[tokio::main]
async fn main() -> Result<()> {
    let (runtime, messages) = app::connect().await?;
    server::run(runtime, messages).await?;
    Ok(())
}

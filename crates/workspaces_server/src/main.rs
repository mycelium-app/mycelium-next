use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use runtime_protocol::id::Timestamp;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let (runtime, messages) = runtime_client::app::connect().await?;
    let clock = Arc::new(|| {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let milliseconds = since.map_or(0, |since| since.as_millis());
        Timestamp(u64::try_from(milliseconds).unwrap_or(u64::MAX))
    });
    workspaces_server::run(runtime, messages, clock).await;
    Ok(())
}

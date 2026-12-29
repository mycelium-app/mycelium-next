use std::panic;

/// Runs `work`, which waits for the disk, on a thread where it holds up nothing else.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(failure) => panic::resume_unwind(failure.into_panic()),
    }
}

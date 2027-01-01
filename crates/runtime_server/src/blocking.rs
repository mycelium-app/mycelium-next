use std::{future::pending, panic};

/// Runs `work`, which waits for the disk, on a thread where it holds up nothing else. Never
/// returns if the runtime shuts down before the work began.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let failure = match tokio::task::spawn_blocking(work).await {
        Ok(result) => return result,
        Err(failure) => failure,
    };
    match failure.try_into_panic() {
        Ok(panicked) => panic::resume_unwind(panicked),
        Err(_cancelled) => pending().await,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use futures_util::FutureExt;
    use tokio::runtime::Runtime;

    use super::*;

    #[test]
    fn work_that_a_closing_runtime_does_not_begin_is_not_a_panic() {
        let runtime = Runtime::new().unwrap();
        let handle = runtime.handle().clone();
        drop(runtime);
        let _entered = handle.enter();

        assert_eq!(blocking(|| "done").now_or_never(), None);
    }

    #[tokio::test]
    #[should_panic(expected = "the disk is full")]
    async fn a_panic_of_the_work_goes_on_where_it_is_waited_for() {
        blocking(|| panic!("the disk is full")).await
    }
}

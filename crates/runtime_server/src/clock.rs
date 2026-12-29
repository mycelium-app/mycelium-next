use std::time::{Duration, SystemTime, UNIX_EPOCH};

use runtime_protocol::id::Timestamp;
use rustix::time::{ClockId, clock_gettime};

pub fn now() -> Timestamp {
    let since_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Timestamp(since_epoch.as_millis() as u64)
}

/// Counts the time this machine was asleep.
pub fn since_boot() -> Duration {
    let time = clock_gettime(ClockId::Boottime);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

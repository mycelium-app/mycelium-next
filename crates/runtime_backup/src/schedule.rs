//! When backups are due.

use runtime_protocol::id::Timestamp;

const HOUR: u64 = 60 * 60 * 1000;

/// Whether backups at this interval start at the same times each day.
pub fn is_interval(every_hours: u32) -> bool {
    every_hours > 0 && 24 % every_hours == 0
}

/// When the newest backup up to `now` was due. The interval has to be one that
/// [`is_interval`] accepts.
pub fn last_due(every_hours: u32, now: Timestamp) -> Timestamp {
    let interval = u64::from(every_hours) * HOUR;
    Timestamp(now.0 - now.0 % interval)
}

pub fn next_due(every_hours: u32, now: Timestamp) -> Timestamp {
    Timestamp(last_due(every_hours, now).0 + u64::from(every_hours) * HOUR)
}

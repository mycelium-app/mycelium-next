use runtime_protocol::id::Timestamp;

pub const MINUTE: u64 = 60_000;
pub const HOUR: u64 = 60 * MINUTE;
pub const DAY: u64 = 24 * HOUR;

/// The day in UTC, counted from 1 January 1970.
pub fn day(at: Timestamp) -> u64 {
    at.0 / DAY
}

/// The start of the day after, in UTC.
pub fn next_day(at: Timestamp) -> Timestamp {
    Timestamp((day(at) + 1) * DAY)
}

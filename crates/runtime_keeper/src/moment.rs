use std::{ops::Add, time::Duration};

use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
const CLOCK_THAT_COUNTS_SLEEP: ClockId = ClockId::Boottime;
#[cfg(not(target_os = "linux"))]
const CLOCK_THAT_COUNTS_SLEEP: ClockId = ClockId::Monotonic;

/// A point in time on this machine. Time the machine spends asleep counts, and
/// changes to the wall clock do not. It means nothing after a restart of the
/// machine or on another one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Moment(u64);

impl Moment {
    pub fn now() -> Self {
        let time = clock_gettime(CLOCK_THAT_COUNTS_SLEEP);
        let since_boot = Duration::new(
            u64::try_from(time.tv_sec).unwrap_or_default(),
            u32::try_from(time.tv_nsec).unwrap_or_default(),
        );

        Self(whole_nanoseconds(since_boot))
    }

    /// The time from `earlier` to this moment, or zero when `earlier` is later.
    pub fn since(self, earlier: Self) -> Duration {
        Duration::from_nanos(self.0.saturating_sub(earlier.0))
    }
}

impl Add<Duration> for Moment {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(whole_nanoseconds(duration)))
    }
}

fn whole_nanoseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Until when a process may carry on without hearing from a client.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deadline {
    /// The process and everything it started is paused from here. A later
    /// deadline resumes it.
    pub pause_at: Moment,
    /// The process is stopped from here, and no later deadline brings it back.
    pub stop_at: Moment,
}

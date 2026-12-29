use runtime_protocol::id::Timestamp;
use serde::{Deserialize, Serialize};

use crate::time::{DAY, MINUTE, day};

pub const SHORTEST_MINUTES: u32 = 5;
const MINUTES_A_DAY: u32 = 24 * 60;

/// When rounds start by themselves. All times are UTC.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timer {
    /// On the clock, so every 120 minutes is at 00:00, 02:00 and so on.
    Every {
        minutes: u32,
    },
    Daily {
        minute_of_day: u32,
    },
    /// Monday to Friday.
    Weekdays {
        minute_of_day: u32,
    },
}

impl Timer {
    pub fn is_valid(self) -> bool {
        match self {
            Self::Every { minutes } => (SHORTEST_MINUTES..=MINUTES_A_DAY).contains(&minutes),
            Self::Daily { minute_of_day } | Self::Weekdays { minute_of_day } => {
                minute_of_day < MINUTES_A_DAY
            }
        }
    }

    /// The first time later than `now`.
    pub fn next_after(self, now: Timestamp) -> Timestamp {
        match self {
            Self::Every { minutes } => {
                let step = u64::from(minutes.max(1)) * MINUTE;
                let midnight = day(now) * DAY;
                let next = midnight + ((now.0 - midnight) / step + 1) * step;
                Timestamp(next.min(midnight + DAY))
            }
            Self::Daily { minute_of_day } => next_at(now, minute_of_day, |_| true),
            Self::Weekdays { minute_of_day } => next_at(now, minute_of_day, is_weekday),
        }
    }
}

fn next_at(now: Timestamp, minute_of_day: u32, counts: impl Fn(u64) -> bool) -> Timestamp {
    let at = |day: u64| day * DAY + u64::from(minute_of_day) * MINUTE;
    let mut day = day(now);
    while !counts(day) || at(day) <= now.0 {
        day += 1;
    }

    Timestamp(at(day))
}

fn is_weekday(day: u64) -> bool {
    const FIRST_DAY_WAS_THURSDAY: u64 = 3;
    (day + FIRST_DAY_WAS_THURSDAY) % 7 < 5
}

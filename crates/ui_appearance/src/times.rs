//! Points in time in the words that the person chose. Each is given in
//! milliseconds since 1970, and shown in the time zone of `now`.

use jiff::{Timestamp, ZonedDateTime};

use crate::choice::Times;

/// "in 3 hours" or "3 hours ago", or else as [`absolute`].
pub fn moment(at: u64, now: &ZonedDateTime, times: Times) -> String {
    match times {
        Times::Absolute => absolute(at, now),
        Times::Relative if has_passed(at, now) => format!("{} ago", distance(at, now)),
        Times::Relative => format!("in {}", distance(at, now)),
    }
}

/// "3 hours", whether that is ahead or behind.
pub fn distance(at: u64, now: &ZonedDateTime) -> String {
    const MINUTE: u64 = 60_000;
    const HOUR: u64 = 60 * MINUTE;
    const DAY: u64 = 24 * HOUR;
    let distance = at.abs_diff(milliseconds(now));
    let nearest = |unit: u64| distance.saturating_add(unit / 2) / unit;
    let (count, unit) = if nearest(MINUTE) < 60 {
        (nearest(MINUTE).max(1), "minute")
    } else if nearest(HOUR) < 24 {
        (nearest(HOUR), "hour")
    } else {
        (nearest(DAY), "day")
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural}")
}

pub fn has_passed(at: u64, now: &ZonedDateTime) -> bool {
    at <= milliseconds(now)
}

/// "17:00 UTC", with the day if it is another one, and the date from a week on.
pub fn absolute(at: u64, now: &ZonedDateTime) -> String {
    shown(at, now, "%H:%M %Z")
}

/// As [`absolute`], but to the second, and without the time zone.
pub fn exact(at: u64, now: &ZonedDateTime) -> String {
    shown(at, now, "%H:%M:%S")
}

/// "28 December 2026, 09:14 UTC".
pub fn date_and_time(at: u64, now: &ZonedDateTime) -> String {
    let at = local(at, now);
    at.map_or_else(unknown, |at| at.strftime("%-d %B %Y, %H:%M %Z").to_string())
}

/// "28 December", with the year if it is another one.
pub fn day(at: u64, now: &ZonedDateTime) -> String {
    let Some(at) = local(at, now) else {
        return unknown();
    };

    let format = if at.year() == now.year() {
        "%-d %B"
    } else {
        "%-d %B %Y"
    };
    at.strftime(format).to_string()
}

/// "Today", "Yesterday", "Previous 7 days" or "Previous 30 days", or else the
/// month, with the year if it is another one.
pub fn age(at: u64, now: &ZonedDateTime) -> String {
    let Some(at) = local(at, now) else {
        return unknown();
    };

    let format = match (now.date() - at.date()).get_days() {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=7 => "Previous 7 days",
        8..=30 => "Previous 30 days",
        _ if at.year() == now.year() => "%B",
        _ => "%B %Y",
    };
    at.strftime(format).to_string()
}

fn shown(at: u64, now: &ZonedDateTime, clock: &str) -> String {
    let Some(at) = local(at, now) else {
        return unknown();
    };

    let days = (at.date() - now.date()).get_days().abs();
    let format = match days {
        0 => clock.to_owned(),
        1..7 => format!("%a {clock}"),
        _ => format!("%a %-d %b {clock}"),
    };
    at.strftime(&format).to_string()
}

fn unknown() -> String {
    "an unknown time".to_owned()
}

fn local(at: u64, now: &ZonedDateTime) -> Option<ZonedDateTime> {
    let at = Timestamp::from_millisecond(i64::try_from(at).ok()?).ok()?;
    Some(at.to_zoned_datetime(now.time_zone().clone()))
}

fn milliseconds(now: &ZonedDateTime) -> u64 {
    u64::try_from(now.timestamp().as_millisecond()).unwrap_or_default()
}

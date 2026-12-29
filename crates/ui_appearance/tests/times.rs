#![allow(clippy::unwrap_used)]

use jiff::{ZonedDateTime, tz::TimeZone};
use ui_appearance::{
    Times,
    times::{absolute, age, date_and_time, day, exact, has_passed, moment},
};

const HOUR: i64 = 60;
const DAY: i64 = 24 * HOUR;

fn now() -> ZonedDateTime {
    "2026-12-28T16:00:00+00:00[UTC]".parse().unwrap()
}

/// So many minutes from now.
fn at(minutes: i64) -> u64 {
    let at = now().timestamp().as_millisecond() + minutes * 60_000;
    at.try_into().unwrap()
}

#[test]
fn a_relative_time_says_how_far_away_it_is() {
    let cases = [
        (0, "1 minute ago"),
        (1, "in 1 minute"),
        (59, "in 59 minutes"),
        (HOUR, "in 1 hour"),
        (-130, "2 hours ago"),
        (23 * HOUR + 29, "in 23 hours"),
        (23 * HOUR + 30, "in 1 day"),
        (-7 * DAY, "7 days ago"),
    ];
    for (minutes, expected) in cases {
        assert_eq!(moment(at(minutes), &now(), Times::Relative), expected);
    }
}

#[test]
fn an_absolute_time_gets_its_day_and_date_only_when_they_are_needed() {
    let cases = [
        (90, "17:30 UTC"),
        (DAY, "Tue 16:00 UTC"),
        (-6 * DAY, "Tue 16:00 UTC"),
        (7 * DAY, "Mon 4 Jan 16:00 UTC"),
    ];
    for (minutes, expected) in cases {
        assert_eq!(moment(at(minutes), &now(), Times::Absolute), expected);
    }

    assert_eq!(exact(at(-DAY), &now()), "Sun 16:00:00");
    let full = date_and_time(at(0), &now());
    assert_eq!(full, "28 December 2026, 16:00 UTC");
}

#[test]
fn an_absolute_time_is_in_the_zone_of_the_clock() {
    let central = TimeZone::posix("CET-1").unwrap();
    let there = now().with_time_zone(central);
    assert_eq!(absolute(at(0), &there), "17:00 CET");
}

#[test]
fn a_time_has_passed_once_it_is_reached() {
    let passed = [-1, 0, 1].map(|minutes| has_passed(at(minutes), &now()));
    assert_eq!(passed, [true, true, false]);
}

#[test]
fn a_time_that_no_calendar_has_does_not_stop_the_app() {
    assert_eq!(absolute(u64::MAX, &now()), "an unknown time");
    assert!(moment(u64::MAX, &now(), Times::Relative).ends_with("days"));
}

#[test]
fn a_day_has_its_year_if_that_is_another_one() {
    let shown = [0, -2 * DAY, -365 * DAY].map(|ago| day(at(ago), &now()));
    assert_eq!(shown, ["28 December", "26 December", "28 December 2025"]);
}

#[test]
fn an_age_is_a_number_of_days_or_else_a_month() {
    let midnight = -16 * HOUR;
    let cases = [
        (5, "Today"),
        (midnight, "Today"),
        (midnight - 1, "Yesterday"),
        (midnight - DAY, "Yesterday"),
        (midnight - DAY - 1, "Previous 7 days"),
        (midnight - 7 * DAY, "Previous 7 days"),
        (midnight - 7 * DAY - 1, "Previous 30 days"),
        (midnight - 30 * DAY, "Previous 30 days"),
        (midnight - 30 * DAY - 1, "November"),
        (midnight - 361 * DAY, "January"),
        (midnight - 361 * DAY - 1, "December 2025"),
    ];
    for (minutes, expected) in cases {
        assert_eq!(age(at(minutes), &now()), expected, "{minutes}");
    }
}

#[test]
fn an_age_follows_the_zone_of_the_clock() {
    let ahead = TimeZone::posix("XXX-9").unwrap();
    let there = now().with_time_zone(ahead);
    let evening = -2 * HOUR;
    assert_eq!(age(at(evening), &now()), "Today");
    assert_eq!(age(at(evening), &there), "Yesterday");
}

use runtime_protocol::id::Timestamp;
use swarm_protocol::{
    time::{DAY, HOUR, MINUTE},
    timer::Timer,
};

const MONDAY: u64 = 20_815 * DAY;

fn next(timer: Timer, now: u64) -> u64 {
    timer.next_after(Timestamp(now)).0
}

#[test]
fn a_repeated_round_keeps_to_the_clock() {
    let timer = Timer::Every { minutes: 120 };
    assert_eq!(next(timer, MONDAY + 13 * HOUR + 7), MONDAY + 14 * HOUR);
    assert_eq!(next(timer, MONDAY + 14 * HOUR), MONDAY + 16 * HOUR);
}

#[test]
fn an_interval_that_does_not_fit_the_day_starts_again_at_midnight() {
    let timer = Timer::Every { minutes: 7 * 60 };
    assert_eq!(next(timer, MONDAY + 22 * HOUR), MONDAY + DAY);
}

#[test]
fn a_daily_round_that_was_today_is_tomorrow() {
    let timer = Timer::Daily { minute_of_day: 420 };
    assert_eq!(next(timer, MONDAY + 6 * HOUR), MONDAY + 7 * HOUR);
    assert_eq!(next(timer, MONDAY + 7 * HOUR), MONDAY + DAY + 7 * HOUR);
}

#[test]
fn a_weekday_round_skips_the_weekend() {
    let timer = Timer::Weekdays { minute_of_day: 540 };
    let friday = MONDAY + 4 * DAY;
    assert_eq!(next(timer, friday + 8 * HOUR), friday + 9 * HOUR);
    assert_eq!(next(timer, friday + 9 * HOUR), friday + 3 * DAY + 9 * HOUR);
    assert_eq!(
        next(timer, friday + DAY + MINUTE),
        friday + 3 * DAY + 9 * HOUR
    );
}

#[test]
fn a_timer_is_at_most_a_day_and_at_least_five_minutes() {
    assert!(Timer::Every { minutes: 5 }.is_valid());
    assert!(!Timer::Every { minutes: 4 }.is_valid());
    assert!(!Timer::Every { minutes: 1441 }.is_valid());
    assert!(
        !Timer::Daily {
            minute_of_day: 1440
        }
        .is_valid()
    );
}

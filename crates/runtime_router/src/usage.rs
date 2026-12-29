use std::collections::BTreeMap;

use runtime_protocol::{
    id::{AccountId, ModelId, Timestamp},
    settings::{Handover, Percent},
    usage::{RefusalReason, UsageReading, UsageRefusal, UsageWindow},
};

const MINUTE_MS: u64 = 60 * 1000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;
const FULL: Percent = Percent::whole(100);
const STOP_AT: Percent = Percent(9950);
const CLEAR_FALL: Percent = Percent::whole(5);
const RETRY_WITHOUT_RESET_MS: u64 = HOUR_MS;
const RETRY_WITHOUT_RATE_LIMIT_END_MS: u64 = MINUTE_MS;
const READINGS_KEPT: usize = 20;

/// Which accounts have usage left, from what their providers said.
#[derive(Clone, Debug, Default)]
pub struct Usage {
    accounts: BTreeMap<AccountId, AccountUsage>,
}

#[derive(Clone, Debug, Default)]
struct AccountUsage {
    /// Oldest first.
    readings: Vec<UsageReading>,
    /// Since when the newest readings have each shown a window as full.
    full_since: BTreeMap<WindowId, Timestamp>,
    /// One of each kind for each model.
    refusals: Vec<KeptRefusal>,
}

type WindowId = (String, Option<ModelId>);

#[derive(Clone, Debug)]
struct KeptRefusal {
    refusal: UsageRefusal,
    usage_came_back: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Room { left: Percent },
    NearLimit { left: Percent },
    RateLimited { until: Timestamp },
    UsedUp { until: Timestamp },
}

impl Usage {
    pub fn record_reading(&mut self, reading: UsageReading) {
        self.accounts
            .entry(reading.account)
            .or_default()
            .record_reading(reading);
    }

    pub fn record_refusal(&mut self, refusal: UsageRefusal) {
        self.accounts
            .entry(refusal.account)
            .or_default()
            .record_refusal(refusal);
    }

    pub(crate) fn standing(
        &self,
        account: AccountId,
        model: &ModelId,
        handover: &Handover,
        now: Timestamp,
    ) -> Standing {
        match self.accounts.get(&account) {
            Some(usage) => usage.standing(model, handover, now),
            None => Standing::Room { left: FULL },
        }
    }
}

impl AccountUsage {
    fn record_reading(&mut self, reading: UsageReading) {
        let is_newest = self
            .readings
            .last()
            .is_none_or(|last| last.at <= reading.at);
        if is_newest {
            let full = reading
                .windows
                .iter()
                .filter(|window| window.used >= STOP_AT)
                .map(|window| {
                    let id = id_of(window);
                    let since = self.full_since.get(&id).copied().unwrap_or(reading.at);
                    (id, since)
                });
            self.full_since = full.collect();
        }

        let place = self.readings.partition_point(|kept| kept.at <= reading.at);
        self.readings.insert(place, reading);
        self.notice_usage_that_came_back();
        if self.readings.len() > READINGS_KEPT {
            self.readings.remove(0);
        }
    }

    fn record_refusal(&mut self, refusal: UsageRefusal) {
        let same_kind = self.refusals.iter_mut().find(|kept| {
            kept.refusal.model == refusal.model && kept.refusal.reason == refusal.reason
        });
        match same_kind {
            Some(kept) if kept.usage_came_back => {
                if refusal.at > kept.refusal.at {
                    *kept = KeptRefusal::new(refusal);
                }
            }
            Some(kept) => kept.refusal = merge(&kept.refusal, &refusal),
            None => self.refusals.push(KeptRefusal::new(refusal)),
        }

        self.notice_usage_that_came_back();
    }

    fn notice_usage_that_came_back(&mut self) {
        for kept in &mut self.refusals {
            let used_up = kept.refusal.reason == RefusalReason::UsedUp;
            if used_up && usage_came_back(&self.readings, &kept.refusal) {
                kept.usage_came_back = true;
            }
        }
    }

    fn standing(&self, model: &ModelId, handover: &Handover, now: Timestamp) -> Standing {
        let refused_until = |reason| {
            self.refusals
                .iter()
                .filter(|kept| !kept.usage_came_back && kept.refusal.reason == reason)
                .filter(|kept| counts_for(&kept.refusal.model, model))
                .map(|kept| refusal_ends(&kept.refusal))
                .filter(|until| *until > now)
                .max()
        };
        let windows = self.latest_windows(model, now);
        let full_until = windows
            .iter()
            .filter(|window| window.used >= STOP_AT)
            .map(|window| self.full_window_ends(window))
            .filter(|until| *until > now)
            .max();
        let used_up_until = refused_until(RefusalReason::UsedUp).max(full_until);
        if let Some(until) = used_up_until {
            return Standing::UsedUp { until };
        }

        if let Some(until) = refused_until(RefusalReason::TooFast) {
            return Standing::RateLimited { until };
        }

        let used = windows.iter().map(|window| window.used).max();
        let left = left_after(used.unwrap_or(Percent(0)));
        let near_limit = windows.iter().any(|window| {
            window.used >= limit_of(window, handover)
                || handover.if_next_step_may_not_fit
                    && self.largest_step(window) > left_after(window.used)
        });
        if near_limit {
            Standing::NearLimit { left }
        } else {
            Standing::Room { left }
        }
    }

    /// The newest reading's windows that count for `model` and have not reset
    /// since.
    fn latest_windows(&self, model: &ModelId, now: Timestamp) -> Vec<&UsageWindow> {
        let Some(reading) = self.readings.last() else {
            return Vec::new();
        };

        reading
            .windows
            .iter()
            .filter(|window| counts_for(&window.model, model))
            .filter(|window| {
                let has_reset = window
                    .resets_at
                    .is_some_and(|resets_at| resets_at > reading.at && resets_at <= now);
                !has_reset
            })
            .collect()
    }

    fn full_window_ends(&self, window: &UsageWindow) -> Timestamp {
        let since = self
            .full_since
            .get(&id_of(window))
            .copied()
            .unwrap_or(Timestamp(0));
        window
            .resets_at
            .filter(|resets_at| *resets_at > since)
            .unwrap_or(later(since, RETRY_WITHOUT_RESET_MS))
    }

    fn largest_step(&self, window: &UsageWindow) -> Percent {
        let rises = self.readings.windows(2).filter_map(|pair| {
            let before = used_in(&pair[0], window)?;
            let after = used_in(&pair[1], window)?;
            Some(Percent(after.0.saturating_sub(before.0)))
        });
        rises.max().unwrap_or(Percent(0))
    }
}

impl KeptRefusal {
    fn new(refusal: UsageRefusal) -> Self {
        Self {
            refusal,
            usage_came_back: false,
        }
    }
}

/// The newer refusal. If it does not say when it ends, a time the older one
/// gave still holds.
fn merge(one: &UsageRefusal, other: &UsageRefusal) -> UsageRefusal {
    let (older, newer) = if (one.at, one.until) <= (other.at, other.until) {
        (one, other)
    } else {
        (other, one)
    };
    let until = stated_end(newer).or(older.until.filter(|until| *until > newer.at));
    UsageRefusal {
        until,
        ..newer.clone()
    }
}

fn stated_end(refusal: &UsageRefusal) -> Option<Timestamp> {
    refusal.until.filter(|until| *until > refusal.at)
}

fn refusal_ends(refusal: &UsageRefusal) -> Timestamp {
    let retry_after = match refusal.reason {
        RefusalReason::UsedUp => RETRY_WITHOUT_RESET_MS,
        RefusalReason::TooFast => RETRY_WITHOUT_RATE_LIMIT_END_MS,
    };
    stated_end(refusal).unwrap_or(later(refusal.at, retry_after))
}

/// Whether the fullest window has fallen since the refusal, starting from the
/// last reading before it.
fn usage_came_back(readings: &[UsageReading], refusal: &UsageRefusal) -> bool {
    let first_after = readings.partition_point(|reading| reading.at <= refusal.at);
    let Some(latest) = readings[first_after..].last() else {
        return false;
    };

    let since_refusal = &readings[first_after.saturating_sub(1)..];
    let peaks: Vec<(Percent, Percent)> = latest
        .windows
        .iter()
        .filter(|window| match &refusal.model {
            Some(model) => counts_for(&window.model, model),
            None => window.model.is_none(),
        })
        .map(|window| {
            let peak = since_refusal
                .iter()
                .filter_map(|reading| used_in(reading, window))
                .max();
            (peak.unwrap_or(window.used), window.used)
        })
        .collect();
    let highest = peaks.iter().map(|(peak, _)| *peak).max();
    let fullest: Vec<&(Percent, Percent)> = peaks
        .iter()
        .filter(|(peak, _)| Some(*peak) == highest)
        .collect();
    !fullest.is_empty()
        && fullest
            .iter()
            .all(|(peak, used)| peak.0.saturating_sub(used.0) >= CLEAR_FALL.0)
}

fn id_of(window: &UsageWindow) -> WindowId {
    (window.name.clone(), window.model.clone())
}

fn counts_for(only_model: &Option<ModelId>, model: &ModelId) -> bool {
    only_model.as_ref().is_none_or(|only| only == model)
}

fn used_in(reading: &UsageReading, window: &UsageWindow) -> Option<Percent> {
    reading
        .windows
        .iter()
        .find(|candidate| candidate.name == window.name && candidate.model == window.model)
        .map(|window| window.used)
}

fn left_after(used: Percent) -> Percent {
    Percent(FULL.0.saturating_sub(used.0))
}

fn limit_of(window: &UsageWindow, handover: &Handover) -> Percent {
    let is_short = window.length_ms.is_some_and(|length| length <= DAY_MS);
    if is_short {
        handover.five_hours
    } else {
        handover.week
    }
}

fn later(at: Timestamp, by_ms: u64) -> Timestamp {
    Timestamp(at.0.saturating_add(by_ms))
}

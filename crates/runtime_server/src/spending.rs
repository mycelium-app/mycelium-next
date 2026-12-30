//! What the provider of each API key says about it, read on every control plane
//! node.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use jiff::{civil::Date, tz::TimeZone};
use runtime_protocol::id::{AccountId, Timestamp};
use runtime_proxy::messages::{Command, KeyCheck, KeyState, Provider, Reply};
use tokio::time::Instant;

use crate::{chats::Chats, clock::now};

/// A provider is asked about a key at most this often.
const READ_AGAIN_AFTER: Duration = Duration::from_mins(1);
/// An answer can take this long, and its cost is known only at its end.
const LONGEST_REQUEST: Duration = Duration::from_mins(10);

/// When this control plane node last let a request use each account's key.
#[derive(Default)]
pub struct UsedKeys(Mutex<HashMap<AccountId, Instant>>);

/// When the calendar month in UTC that `at` is in starts, and when the next one does.
pub fn month_of(at: Timestamp) -> (Timestamp, Timestamp) {
    let at = i64::try_from(at.0).ok();
    let at = at.and_then(|at| jiff::Timestamp::from_millisecond(at).ok());
    let today = at
        .unwrap_or_default()
        .to_zoned_datetime(TimeZone::UTC)
        .date();
    let start = |date: Date| {
        let start = TimeZone::UTC.to_timestamp(date.into()).unwrap_or_default();
        Timestamp(start.as_millisecond().unsigned_abs())
    };
    let next = today.last_of_month().tomorrow().unwrap_or(today);
    (start(today.first_of_month()), start(next))
}

impl UsedKeys {
    pub fn note(&self, account: AccountId) {
        let mut used = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        used.insert(account, Instant::now());
    }

    /// Whether a request may have cost something since the key was read, or a refused key
    /// may work again.
    pub fn is_reading_due(&self, account: AccountId, read_at: Instant, is_refused: bool) -> bool {
        let used = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let used_at = used.get(&account);
        let may_have_cost = used_at.is_some_and(|used_at| *used_at + LONGEST_REQUEST > read_at);
        (may_have_cost || is_refused) && read_at.elapsed() >= READ_AGAIN_AFTER
    }
}

impl Chats {
    /// Leaves what is known as it is if the provider cannot be asked.
    pub async fn read_key(&self, account: AccountId, provider: Provider) {
        let at = now();
        let was_refused = self.network().is_key_refused(account);
        let proxy = &self.setup().proxy;
        let command = Command::ReadKey {
            account,
            provider: provider.clone(),
        };
        let Ok(Reply::Key(KeyState {
            mut works,
            spending,
            counted,
            credits_left,
        })) = proxy.ask(&command).await
        else {
            return;
        };
        if works == Some(false) || (works.is_none() && was_refused) {
            let check = proxy.ask(&Command::CheckKey(provider)).await;
            if matches!(check, Ok(Reply::KeyChecked(KeyCheck::Works))) {
                works = Some(true);
            }
        }

        let routing = self.network().routing();
        routing
            .record_spending(account, at, works, spending, counted, credits_left)
            .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::time::advance;

    use super::*;

    #[test]
    fn a_month_ends_where_the_next_one_starts() {
        let at = |time: &str| {
            let time: jiff::Timestamp = time.parse().unwrap();
            Timestamp(time.as_millisecond().unsigned_abs())
        };
        let (december, january) = (at("2026-12-01T00:00:00Z"), at("2027-01-01T00:00:00Z"));

        assert_eq!(month_of(at("2026-12-31T23:59:59Z")), (december, january));
        assert_eq!(month_of(january).0, january);
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_is_read_again_only_while_a_request_may_still_cost_something() {
        let (used, account) = (UsedKeys::default(), AccountId::generate());
        let read_at = Instant::now();
        advance(LONGEST_REQUEST).await;
        assert!(!used.is_reading_due(account, read_at, false));

        used.note(account);

        assert!(used.is_reading_due(account, read_at, false));
        let read_at = Instant::now();
        assert!(!used.is_reading_due(account, read_at, false));
        advance(READ_AGAIN_AFTER).await;
        assert!(used.is_reading_due(account, read_at, false));
        advance(LONGEST_REQUEST).await;
        let read_at = Instant::now();
        advance(READ_AGAIN_AFTER).await;
        assert!(!used.is_reading_due(account, read_at, false));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_key_is_read_again_although_no_request_uses_it() {
        let (used, account) = (UsedKeys::default(), AccountId::generate());
        let read_at = Instant::now();
        assert!(!used.is_reading_due(account, read_at, true));

        advance(READ_AGAIN_AFTER).await;

        assert!(used.is_reading_due(account, read_at, true));
    }
}

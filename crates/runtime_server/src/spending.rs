//! What the provider of each API key says about it, read on every control plane
//! node.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use runtime_protocol::id::AccountId;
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
            .record_spending(account, at, works, spending, credits_left)
            .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use tokio::time::advance;

    use super::*;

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

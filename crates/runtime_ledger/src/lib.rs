//! The facts control plane nodes agree on, and how they agree.

mod bytes;
mod change;
mod contents;
mod facts;
mod key;
mod ledger;
mod records;
pub mod renewal;
#[cfg(test)]
mod slow_disk;
pub mod voter;

#[cfg(test)]
extern crate self as runtime_ledger;

pub use change::{NewOwner, Refusal};
pub use facts::{Chat, FactError, Facts, NewChat, WhenCutOff};
pub use key::{LedgerKey, WrongKey};
pub use ledger::{Changes, Ledger, LedgerError};
pub use records::{Limit, News, Page, WriteId};
pub use voter::Outgoing;

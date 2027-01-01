//! A phone's place in a network, without a Runtime of its own.

mod connection;
mod guest;
mod member;
mod notice;
mod phone;
mod scan;

pub use guest::Guest;
pub use member::{Found, JoinFailed, Member, MemberCopy};
pub use notice::{NoticeArriving, NoticeReply};
pub use phone::{App, Ended, Phone, Signals};
pub use runtime_mesh::Pictures;
pub use scan::{Scanned, scan};

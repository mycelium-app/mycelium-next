//! A phone's place in a network, without a Runtime of its own.

mod connection;
mod member;
mod notice;
mod phone;
mod scan;

pub use member::{Found, JoinFailed, Member};
pub use notice::{NoticeArriving, NoticeReply};
pub use phone::{App, Phone, Signals};
pub use runtime_mesh::Pictures;
pub use scan::{Scanned, scan};

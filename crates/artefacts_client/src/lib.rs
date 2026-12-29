//! Talks to a Mycelium Artefacts service as the person.

mod address;
mod changes;
mod client;
mod kinds;
mod sign_in;

pub use address::{Address, AddressProblem};
pub use changes::Changes;
pub use client::{Client, LARGEST_UPLOAD, Problem};
pub use kinds::{
    Access, AccessRequest, Artefact, Author, Collection, Comment, Connection, Content, Group, Kind,
    LARGEST_PICTURE, Level, Link, Match, Page, Place, Reader, Sharing, Target, Titled, Version,
    Wanted,
};
pub use sign_in::SignIn;

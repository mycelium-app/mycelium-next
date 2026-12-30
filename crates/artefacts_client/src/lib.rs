//! Uses a Mycelium Artefacts service as the person, through a channel of Mycelium
//! Runtime.

mod address;
mod changes;
mod client;
mod kinds;
mod line;

/// The name by which a server with this web API is found.
pub const API: &str = "mycelium.artefacts";

pub use address::{Address, NotAnAddress};
pub use changes::Changes;
pub use client::{Client, LARGEST_UPLOAD};
pub use kinds::{
    Access, AccessRequest, Artefact, Author, Collection, Comment, Connection, Content, Group, Kind,
    LARGEST_PICTURE, Level, Link, Match, Page, Place, Reader, Sharing, Target, Titled, Version,
    Wanted,
};
pub use line::{Line, Problem};

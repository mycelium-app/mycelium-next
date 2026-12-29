//! What a window asks about Mycelium Artefacts. The server keeps the sign-in of the
//! window's machine, and never sends it back.

use artefacts_client::{
    AccessRequest, Address, Artefact, Collection, Comment, Content, Kind, Level, Page, Place,
    Reader, Sharing, Target, Version,
};
use runtime_protocol::{id::GroupId, mcp::Secret};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Artefacts or pages in one answer. A list that is shorter is the last part.
pub const MOST_LISTED: usize = 500;
/// The bytes in a part of a file. In base64 it still fits in one message.
pub const UPLOAD_PART: usize = 512 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Request {
    /// Answered by [`Reply::State`]. While it is connected, changes are reported as
    /// [`crate::message::ToWindow::ArtefactsChanged`] from then on.
    Read,
    /// Keeps the sign-in, in the place of the one before.
    Connect {
        address: Address,
        token: Secret,
    },
    /// The artefacts from this place in the list, answered by [`Reply::Artefacts`].
    Artefacts {
        from: usize,
    },
    /// As [`Request::Artefacts`], answered by [`Reply::Pages`].
    Pages {
        from: usize,
    },
    /// Answered by [`Reply::Text`] or [`Reply::Picture`].
    Show(Content),
    /// Answered by [`Reply::Comments`].
    Comments(Target),
    Comment {
        target: Target,
        body: String,
    },
    Star {
        target: Target,
        is_starred: bool,
    },
    /// Answers an [`AccessRequest`]. `None` declines it.
    Decide {
        request: Uuid,
        allowed: Option<Level>,
    },
    /// An empty page, answered by [`Reply::Made`].
    NewPage(Place),
    /// An empty artefact, answered by [`Reply::Made`].
    NewArtefact {
        kind: Kind,
        title: String,
        collection: Option<Uuid>,
    },
    /// The next bytes of a file, in base64. The server keeps one file for a window, so
    /// the first part of another one takes its place.
    UploadPart {
        upload: Uuid,
        bytes: String,
    },
    /// Makes an artefact of the parts that were sent, answered by [`Reply::Made`].
    Upload {
        upload: Uuid,
        name: String,
        collection: Option<Uuid>,
    },
    /// Answered by [`Reply::MadeCollection`].
    NewCollection {
        name: String,
    },
    Rename {
        target: Target,
        title: String,
    },
    MovePage {
        page: Uuid,
        place: Place,
    },
    /// `None` takes it out of its collection.
    MoveArtefact {
        artefact: Uuid,
        collection: Option<Uuid>,
    },
    Delete(Target),
    /// Answered by [`Reply::Versions`].
    Versions(Target),
    /// Makes a new version that is the same as this one.
    Restore {
        target: Target,
        version: u32,
    },
    /// Answered by [`Reply::Sharing`], as are the changes to it below.
    Sharing(Target),
    /// `None` takes the access away.
    Share {
        target: Target,
        reader: Reader,
        level: Option<Level>,
    },
    /// Whether everyone can open it with its link.
    Publish {
        target: Target,
        is_public: bool,
    },
    /// Chooses the name in its link.
    NameLink {
        target: Target,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    State(State),
    Artefacts(Vec<Artefact>),
    Pages(Vec<Page>),
    Text {
        text: String,
        is_cut: bool,
    },
    /// In base64.
    Picture(String),
    Comments(Vec<Comment>),
    Made(Target),
    MadeCollection(Uuid),
    /// The newest first.
    Versions(Vec<Version>),
    Sharing(Sharing),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    NotConnected,
    /// The connection was removed in Artefacts.
    SignedOut(Address),
    Connected(Connected),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connected {
    pub address: Address,
    pub collections: Vec<Collection>,
    pub access_requests: Vec<AccessRequest>,
    /// The group of Artefacts that stands for a group of the network.
    pub groups: Vec<(GroupId, Uuid)>,
}

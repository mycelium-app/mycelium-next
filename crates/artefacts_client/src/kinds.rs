use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A larger one is shown by its thumbnail.
pub const LARGEST_PICTURE: u64 = 700 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Design,
    Page,
    Markdown,
    Drawing,
    Typst,
    Doc,
    Slides,
    Dashboard,
    Motion,
    DesignSystem,
    /// Also every kind that this app does not know.
    #[serde(other)]
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    Person,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Artefact {
    pub id: Uuid,
    pub kind: Kind,
    pub title: String,
    pub latest_version: u32,
    pub media_type: String,
    pub size: u64,
    pub collection_id: Option<Uuid>,
    /// The groups of the service that can open it.
    pub group_ids: Vec<Uuid>,
    pub is_public: bool,
    pub is_starred: bool,
    pub has_thumbnail: bool,
    /// The chat whose agent made it.
    pub chat_id: Option<String>,
    pub created_by_kind: Author,
    pub edited_by_name: String,
    pub updated_at: Timestamp,
}

/// A page of a collection. Its text comes with [`crate::Client::content`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub id: Uuid,
    pub collection_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub title: String,
    /// Its place among the pages beside it.
    pub position: u32,
    pub is_public: bool,
    pub is_starred: bool,
    pub edited_by_name: String,
    pub edited_at: Timestamp,
    /// The service only shows it.
    #[serde(default)]
    pub is_read_only: bool,
    /// Agents follow it, and it stays where it is.
    #[serde(default)]
    pub is_instructions: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: Uuid,
    pub name: String,
    pub icon: Option<String>,
    pub colour: Option<String>,
    pub position: u32,
    pub group_ids: Vec<Uuid>,
    /// Set for a collection of the service, which a person puts nothing in.
    #[serde(default)]
    pub builtin: Option<String>,
}

/// Where a page is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub collection_id: Uuid,
    /// The page that it is inside.
    pub parent_id: Option<Uuid>,
}

/// A version of an artefact or a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub version: u32,
    pub author_kind: Author,
    pub author_name: String,
    pub created_at: Timestamp,
    /// Only a page changes a version for a while.
    #[serde(default)]
    pub updated_at: Option<Timestamp>,
    /// What an agent said about it.
    #[serde(default)]
    pub note: Option<String>,
    /// `None` for a page.
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub size: Option<u64>,
}

/// Who can open an artefact or a page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sharing {
    pub access: Vec<Access>,
    pub link: Link,
    pub groups: Vec<Group>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub reader: Reader,
    pub name: String,
    pub level: Level,
}

/// The address that opens it for everyone, while it is public.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    /// The part of the address that a person can choose.
    pub name: String,
    pub url: String,
    pub is_public: bool,
    /// The titles of the pages that are public with it.
    pub inside: Vec<String>,
    /// Shown in it, but not public.
    pub private_artefacts: Vec<Titled>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Titled {
    pub id: Uuid,
    pub title: String,
}

/// A group of the service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Group {
    pub id: Uuid,
    pub name: String,
    pub icon: Option<String>,
    pub colour: Option<String>,
}

/// An app that agents reach the service from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    /// `None` if the service does not say it.
    pub id: Option<Uuid>,
    pub groups: Vec<Match>,
}

/// The group of the service that stands for a group of the app.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Match {
    pub external_id: String,
    /// `None` until the person has chosen one.
    pub group_id: Option<Uuid>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: Uuid,
    /// The comment that it answers.
    pub parent_id: Option<Uuid>,
    pub body: String,
    pub resolved: bool,
    pub author_kind: Author,
    pub author_name: String,
    pub created_at: Timestamp,
}

/// An agent that wants to open or change something.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessRequest {
    pub id: Uuid,
    pub target: Wanted,
    pub reader: Reader,
    /// The name of the group or the chat that gets it.
    pub reader_name: String,
    pub level: Level,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wanted {
    pub title: String,
}

/// Who gets access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Reader {
    /// A group of the service.
    Group(Uuid),
    Chat(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    View,
    Suggest,
    Edit,
}

/// What of an artefact or a page can be shown here.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Content {
    /// Markdown.
    Page(Uuid),
    PageVersion {
        page: Uuid,
        version: u32,
    },
    Text {
        artefact: Uuid,
        version: u32,
    },
    Picture {
        artefact: Uuid,
        version: u32,
    },
    /// A PNG of how the artefact looks.
    Thumbnail {
        artefact: Uuid,
        version: u32,
    },
}

/// Something that can be opened and commented on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Artefact(Uuid),
    Page(Uuid),
}

impl Artefact {
    /// This artefact as it was.
    pub fn at(&self, version: &Version) -> Self {
        Self {
            latest_version: version.version,
            media_type: version
                .media_type
                .clone()
                .unwrap_or_else(|| self.media_type.clone()),
            size: version.size.unwrap_or(self.size),
            ..self.clone()
        }
    }

    /// `None` if it can only be seen in the service itself.
    pub fn content(&self) -> Option<Content> {
        const PICTURES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];
        let (artefact, version) = (self.id, self.latest_version);
        let is_picture =
            PICTURES.contains(&self.media_type.as_str()) && self.size <= LARGEST_PICTURE;
        let is_text = self.media_type.starts_with("text/") && self.media_type != "text/html";
        if self.kind == Kind::Markdown {
            Some(Content::Text { artefact, version })
        } else if is_picture {
            Some(Content::Picture { artefact, version })
        } else if self.has_thumbnail {
            Some(Content::Thumbnail { artefact, version })
        } else {
            is_text.then_some(Content::Text { artefact, version })
        }
    }
}

impl Target {
    pub(crate) fn parts(self) -> (&'static str, Uuid) {
        match self {
            Self::Artefact(id) => ("artefact", id),
            Self::Page(id) => ("page", id),
        }
    }

    /// Where the service keeps it.
    pub(crate) fn path(self) -> String {
        let (kind, id) = self.parts();
        format!("/{kind}s/{id}")
    }
}

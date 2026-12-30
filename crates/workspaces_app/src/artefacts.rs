//! What a person asks of Mycelium Artefacts, and what comes back.

use artefacts_client::{Client, Kind, Level, Place, Problem, Reader, Sharing, Target, Version};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// An empty page, answered by [`Reply::Made`].
    NewPage(Place),
    /// An empty artefact, answered by [`Reply::Made`].
    NewArtefact {
        kind: Kind,
        title: String,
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
    /// Makes a new version that is the same as this one.
    Restore {
        target: Target,
        version: u32,
    },
    Star {
        target: Target,
        is_starred: bool,
    },
    /// Answers a request for access. `None` declines it.
    Decide {
        request: Uuid,
        allowed: Option<Level>,
    },
    Comment {
        target: Target,
        body: String,
    },
    /// Answered by [`Reply::Versions`].
    Versions(Target),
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

#[derive(Debug)]
pub enum Reply {
    Done,
    Made(Target),
    MadeCollection(Uuid),
    /// The newest first.
    Versions(Vec<Version>),
    Sharing(Sharing),
}

pub async fn answer(client: &Client, request: Request) -> Result<Reply, Problem> {
    Ok(match request {
        Request::NewPage(place) => Reply::Made(client.new_page(place).await?),
        Request::NewArtefact {
            kind,
            title,
            collection,
        } => Reply::Made(client.new_artefact(kind, &title, collection).await?),
        Request::NewCollection { name } => {
            Reply::MadeCollection(client.new_collection(&name).await?)
        }
        Request::Rename { target, title } => {
            client.rename(target, &title).await?;
            Reply::Done
        }
        Request::MovePage { page, place } => {
            client.move_page(page, place).await?;
            Reply::Done
        }
        Request::MoveArtefact {
            artefact,
            collection,
        } => {
            client.move_artefact(artefact, collection).await?;
            Reply::Done
        }
        Request::Delete(target) => {
            client.delete(target).await?;
            Reply::Done
        }
        Request::Restore { target, version } => {
            client.restore(target, version).await?;
            Reply::Done
        }
        Request::Star { target, is_starred } => {
            client.star(target, is_starred).await?;
            Reply::Done
        }
        Request::Decide { request, allowed } => {
            client.decide(request, allowed).await?;
            Reply::Done
        }
        Request::Comment { target, body } => {
            client.comment(target, &body).await?;
            Reply::Done
        }
        Request::Versions(target) => Reply::Versions(client.versions(target).await?),
        Request::Sharing(target) => Reply::Sharing(client.sharing(target).await?),
        Request::Share {
            target,
            reader,
            level,
        } => {
            client.share(target, &reader, level).await?;
            Reply::Sharing(client.sharing(target).await?)
        }
        Request::Publish { target, is_public } => {
            client.publish(target, is_public).await?;
            Reply::Sharing(client.sharing(target).await?)
        }
        Request::NameLink { target, name } => {
            client.name_link(target, &name).await?;
            Reply::Sharing(client.sharing(target).await?)
        }
    })
}

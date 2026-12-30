use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::form_urlencoded::{self, byte_serialize};
use uuid::Uuid;

use crate::{
    Access, AccessRequest, Artefact, Changes, Collection, Comment, Connection, Content, Group,
    Kind, Level, Line, Link, Page, Place, Problem, Reader, Sharing, Target, Version, line::refusal,
};

/// In bytes. The service takes no larger file.
pub const LARGEST_UPLOAD: usize = 40 * 1024 * 1024;
const JSON: &str = "application/json";

/// Reads and writes as the person who signed in.
#[derive(Clone)]
pub struct Client {
    line: Line,
}

#[derive(Deserialize)]
struct PageText {
    body: String,
}

#[derive(Deserialize)]
struct Made {
    id: Uuid,
}

#[derive(Deserialize)]
struct Readers {
    readers: Vec<Known>,
}

/// Someone who has access, or had it.
#[derive(Deserialize)]
struct Known {
    reader: Reader,
    name: String,
    level: String,
}

#[derive(Serialize)]
struct NewComment<'a> {
    body: &'a str,
}

impl Client {
    pub fn new(line: Line) -> Self {
        Self { line }
    }

    /// An empty page.
    pub async fn new_page(&self, place: Place) -> Result<Target, Problem> {
        let made = self.make("/pages", &json!(place)).await?;
        Ok(Target::Page(made))
    }

    /// An empty artefact, in no collection if there is none.
    pub async fn new_artefact(
        &self,
        kind: Kind,
        title: &str,
        collection: Option<Uuid>,
    ) -> Result<Target, Problem> {
        let new = json!({ "kind": kind, "title": title, "collectionId": collection });
        let made = self.make("/artefacts", &new).await?;
        Ok(Target::Artefact(made))
    }

    /// An artefact with what is in a file. Its name says what kind of file it is.
    pub async fn upload(
        &self,
        name: &str,
        collection: Option<Uuid>,
        bytes: Vec<u8>,
    ) -> Result<Target, Problem> {
        let path = {
            let mut query = form_urlencoded::Serializer::new(String::new());
            query.append_pair("title", name);
            if let Some(collection) = collection {
                query.append_pair("collectionId", &collection.to_string());
            }

            if let Some(kind) = mime_guess::from_path(name).first_raw() {
                query.append_pair("mediaType", kind);
            }

            format!("/artefacts/upload?{}", query.finish())
        };
        let kind = Some("application/octet-stream");
        let made = self.exchange("POST", &path, kind, bytes).await?;
        Ok(Target::Artefact(made_id(&made)?))
    }

    pub async fn new_collection(&self, name: &str) -> Result<Uuid, Problem> {
        self.make("/collections", &json!({ "name": name })).await
    }

    pub async fn artefacts(&self) -> Result<Vec<Artefact>, Problem> {
        self.read("/artefacts").await
    }

    pub async fn collections(&self) -> Result<Vec<Collection>, Problem> {
        self.read("/collections").await
    }

    pub async fn pages(&self) -> Result<Vec<Page>, Problem> {
        self.read("/pages").await
    }

    pub async fn connections(&self) -> Result<Vec<Connection>, Problem> {
        self.read("/connections").await
    }

    /// The bytes of what an artefact or a page shows. A page is Markdown.
    pub async fn content(&self, content: &Content) -> Result<Vec<u8>, Problem> {
        let (artefact, version, part) = match content {
            Content::Page(id) => {
                let page: PageText = self.read(&format!("/pages/{id}")).await?;
                return Ok(page.body.into_bytes());
            }
            Content::PageVersion { page, version } => {
                let path = format!("/pages/{page}/versions/{version}");
                let page: PageText = self.read(&path).await?;
                return Ok(page.body.into_bytes());
            }
            Content::Text { artefact, version } | Content::Picture { artefact, version } => {
                (artefact, version, "content")
            }
            Content::Thumbnail { artefact, version } => (artefact, version, "thumbnail"),
        };
        let path = format!("/artefacts/{artefact}/versions/{version}/{part}");
        self.send("GET", &path).await
    }

    /// The newest first.
    pub async fn versions(&self, target: Target) -> Result<Vec<Version>, Problem> {
        self.read(&format!("{}/versions", target.path())).await
    }

    /// Makes a new version that is the same as this one.
    pub async fn restore(&self, target: Target, version: u32) -> Result<(), Problem> {
        let path = format!("{}/versions/{version}/restore", target.path());
        self.send("POST", &path).await?;
        Ok(())
    }

    pub async fn rename(&self, target: Target, title: &str) -> Result<(), Problem> {
        self.change(&target.path(), &json!({ "title": title }))
            .await
    }

    pub async fn move_page(&self, page: Uuid, place: Place) -> Result<(), Problem> {
        let path = Target::Page(page).path();
        self.change(&path, &json!({ "place": place })).await
    }

    /// `None` takes it out of its collection.
    pub async fn move_artefact(
        &self,
        artefact: Uuid,
        collection: Option<Uuid>,
    ) -> Result<(), Problem> {
        let path = Target::Artefact(artefact).path();
        self.change(&path, &json!({ "collectionId": collection }))
            .await
    }

    pub async fn delete(&self, target: Target) -> Result<(), Problem> {
        self.send("DELETE", &target.path()).await?;
        Ok(())
    }

    pub async fn sharing(&self, target: Target) -> Result<Sharing, Problem> {
        let (kind, id) = target.parts();
        let (access, link) = (
            format!("/access/{kind}/{id}"),
            format!("/addresses/{kind}/{id}"),
        );
        let (known, link, groups) = tokio::try_join!(
            self.read::<Readers>(&access),
            self.read::<Link>(&link),
            self.read::<Vec<Group>>("/groups"),
        )?;
        let access = known.readers.into_iter().filter_map(|known| {
            let level = serde_json::from_value(Value::String(known.level)).ok()?;
            Some(Access {
                reader: known.reader,
                name: known.name,
                level,
            })
        });
        Ok(Sharing {
            access: access.collect(),
            link,
            groups,
        })
    }

    /// `None` takes the access away.
    pub async fn share(
        &self,
        target: Target,
        reader: &Reader,
        level: Option<Level>,
    ) -> Result<(), Problem> {
        let (kind, id) = target.parts();
        let path = match reader {
            Reader::Group(group) => format!("/access/{kind}/{id}/group/{group}"),
            Reader::Chat(chat) => {
                let chat: String = byte_serialize(chat.as_bytes()).collect();
                format!("/access/{kind}/{id}/chat/{chat}")
            }
        };
        let level = level.map_or_else(|| json!("none"), |level| json!(level));
        self.send_json("PUT", &path, &json!({ "level": level }))
            .await?;
        Ok(())
    }

    /// Whether everyone can open it with its link.
    pub async fn publish(&self, target: Target, is_public: bool) -> Result<(), Problem> {
        self.address_with(target, &json!({ "isPublic": is_public }))
            .await
    }

    /// Chooses the name in its link.
    pub async fn name_link(&self, target: Target, name: &str) -> Result<(), Problem> {
        self.address_with(target, &json!({ "name": name })).await
    }

    pub async fn comments(&self, target: Target) -> Result<Vec<Comment>, Problem> {
        self.read(&comments_of(target)).await
    }

    pub async fn comment(&self, target: Target, body: &str) -> Result<(), Problem> {
        self.send_json("POST", &comments_of(target), &NewComment { body })
            .await?;
        Ok(())
    }

    pub async fn star(&self, target: Target, is_starred: bool) -> Result<(), Problem> {
        let (kind, id) = target.parts();
        let method = if is_starred { "PUT" } else { "DELETE" };
        self.send(method, &format!("/stars/{kind}/{id}")).await?;
        Ok(())
    }

    /// The requests that wait for the person.
    pub async fn access_requests(&self) -> Result<Vec<AccessRequest>, Problem> {
        self.read("/access-requests").await
    }

    /// `None` declines it.
    pub async fn decide(&self, request: Uuid, allowed: Option<Level>) -> Result<(), Problem> {
        let decision = match allowed {
            Some(level) => json!({ "decision": "allow", "level": level }),
            None => json!({ "decision": "decline" }),
        };
        let path = format!("/access-requests/{request}/decision");
        self.send_json("POST", &path, &decision).await?;
        Ok(())
    }

    /// Hears of every change from now on.
    pub fn follow(&self) -> Result<Changes, Problem> {
        self.line.follow()
    }

    async fn make(&self, path: &str, new: &Value) -> Result<Uuid, Problem> {
        let made = self.send_json("POST", path, new).await?;
        made_id(&made)
    }

    async fn change(&self, path: &str, change: &Value) -> Result<(), Problem> {
        self.send_json("PATCH", path, change).await?;
        Ok(())
    }

    async fn address_with(&self, target: Target, change: &Value) -> Result<(), Problem> {
        let (kind, id) = target.parts();
        let path = format!("/addresses/{kind}/{id}");
        self.send_json("PUT", &path, change).await?;
        Ok(())
    }

    async fn send(&self, method: &str, path: &str) -> Result<Vec<u8>, Problem> {
        self.exchange(method, path, None, Vec::new()).await
    }

    async fn send_json(
        &self,
        method: &str,
        path: &str,
        value: &impl Serialize,
    ) -> Result<Vec<u8>, Problem> {
        let body = serde_json::to_vec(value).expect("a request is always valid JSON");
        self.exchange(method, path, Some(JSON), body).await
    }

    async fn exchange(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<Vec<u8>, Problem> {
        let (status, answer) = self.line.ask(method, path, content_type, body).await?;
        if (200..300).contains(&status) {
            return Ok(answer);
        }

        Err(refusal(&answer))
    }

    async fn read<T: DeserializeOwned>(&self, path: &str) -> Result<T, Problem> {
        let bytes = self.send("GET", path).await?;
        serde_json::from_slice(&bytes).map_err(|_| Problem::NotArtefacts)
    }
}

fn comments_of(target: Target) -> String {
    let (kind, id) = target.parts();
    format!("/comments/{kind}/{id}")
}

fn made_id(answer: &[u8]) -> Result<Uuid, Problem> {
    let made: Made = serde_json::from_slice(answer).map_err(|_| Problem::NotArtefacts)?;
    Ok(made.id)
}

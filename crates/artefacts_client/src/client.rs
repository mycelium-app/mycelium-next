use std::time::Duration;

use reqwest::{
    Method, RequestBuilder, Response, StatusCode, header::CONTENT_TYPE, redirect::Policy,
};
use runtime_protocol::mcp::Secret;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use url::form_urlencoded::byte_serialize;
use uuid::Uuid;

use crate::{
    Access, AccessRequest, Address, Artefact, Changes, Collection, Comment, Connection, Content,
    Group, Kind, Level, Link, Page, Place, Reader, Sharing, Target, Version,
};

const SLOW_CONNECT: Duration = Duration::from_secs(10);
const SLOW_READ: Duration = Duration::from_secs(30);
/// No file of the service is larger.
const LARGEST: usize = 20 * 1024 * 1024;
/// In bytes. The service takes no larger file.
pub const LARGEST_UPLOAD: usize = 40 * 1024 * 1024;
const SLOW_UPLOAD: Duration = Duration::from_secs(15 * 60);

/// What went wrong, for a person to read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Problem {
    /// The person has to sign in again.
    #[error("Mycelium Artefacts no longer accepts this sign-in. Connect it again")]
    SignedOut,
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("Mycelium Artefacts cannot be reached at {address}. Check the address and try again")]
    Unreachable { address: String },
    #[error("{address} does not answer as Mycelium Artefacts does. Check the address")]
    NotArtefacts { address: String },
    #[error("This is too large to show")]
    TooLarge,
    #[error("Artefacts was not connected, because it was not allowed in the browser")]
    NotAllowed,
    #[error("The sign-in did not match the one that was started. Try again")]
    OtherSignIn,
    #[error("This computer cannot wait for the browser: {0}")]
    NoPort(String),
}

/// Reads and writes as the person who signed in.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    address: Address,
    token: Secret,
}

#[derive(Deserialize)]
struct Refusal {
    code: String,
    message: String,
}

#[derive(Deserialize)]
struct PageText {
    body: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct File<'a> {
    title: &'a str,
    collection_id: Option<Uuid>,
    media_type: Option<&'a str>,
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
    pub fn new(address: Address, token: Secret) -> Result<Self, Problem> {
        Ok(Self {
            http: http(&address)?,
            address,
            token,
        })
    }

    pub fn address(&self) -> &Address {
        &self.address
    }

    /// An empty page.
    pub async fn new_page(&self, place: Place) -> Result<Target, Problem> {
        let made = self.make("/api/pages", &json!(place)).await?;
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
        let made = self.make("/api/artefacts", &new).await?;
        Ok(Target::Artefact(made))
    }

    /// An artefact with what is in a file. Its name says what kind of file it is.
    pub async fn upload(
        &self,
        name: &str,
        collection: Option<Uuid>,
        bytes: Vec<u8>,
    ) -> Result<Target, Problem> {
        let slow = reqwest::Client::builder()
            .connect_timeout(SLOW_CONNECT)
            .timeout(SLOW_UPLOAD)
            .redirect(Policy::none())
            .http1_only()
            .build();
        let slow = slow.map_err(|_| unreachable(&self.address))?;
        let kind = mime_guess::from_path(name).first_raw();
        let file = File {
            title: name,
            collection_id: collection,
            media_type: kind,
        };
        let request = slow
            .post(self.address.at("/api/artefacts/upload"))
            .bearer_auth(self.token.expose())
            .header(CONTENT_TYPE, "application/octet-stream")
            .query(&file)
            .body(bytes);
        Ok(Target::Artefact(self.made(request).await?))
    }

    pub async fn new_collection(&self, name: &str) -> Result<Uuid, Problem> {
        self.make("/api/collections", &json!({ "name": name }))
            .await
    }

    pub async fn artefacts(&self) -> Result<Vec<Artefact>, Problem> {
        self.read("/api/artefacts").await
    }

    pub async fn collections(&self) -> Result<Vec<Collection>, Problem> {
        self.read("/api/collections").await
    }

    pub async fn pages(&self) -> Result<Vec<Page>, Problem> {
        self.read("/api/pages").await
    }

    pub async fn connections(&self) -> Result<Vec<Connection>, Problem> {
        self.read("/api/connections").await
    }

    /// The bytes of what an artefact or a page shows. A page is Markdown.
    pub async fn content(&self, content: &Content) -> Result<Vec<u8>, Problem> {
        let (artefact, version, part) = match content {
            Content::Page(id) => {
                let page: PageText = self.read(&format!("/api/pages/{id}")).await?;
                return Ok(page.body.into_bytes());
            }
            Content::PageVersion { page, version } => {
                let path = format!("/api/pages/{page}/versions/{version}");
                let page: PageText = self.read(&path).await?;
                return Ok(page.body.into_bytes());
            }
            Content::Text { artefact, version } | Content::Picture { artefact, version } => {
                (artefact, version, "content")
            }
            Content::Thumbnail { artefact, version } => (artefact, version, "thumbnail"),
        };
        self.bytes(&format!(
            "/api/artefacts/{artefact}/versions/{version}/{part}"
        ))
        .await
    }

    /// The newest first.
    pub async fn versions(&self, target: Target) -> Result<Vec<Version>, Problem> {
        self.read(&format!("{}/versions", target.path())).await
    }

    /// Makes a new version that is the same as this one.
    pub async fn restore(&self, target: Target, version: u32) -> Result<(), Problem> {
        let path = format!("{}/versions/{version}/restore", target.path());
        self.send(self.request(Method::POST, &path)).await?;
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
        self.send(self.request(Method::DELETE, &target.path()))
            .await?;
        Ok(())
    }

    pub async fn sharing(&self, target: Target) -> Result<Sharing, Problem> {
        let (kind, id) = target.parts();
        let (access, link) = (
            format!("/api/access/{kind}/{id}"),
            format!("/api/addresses/{kind}/{id}"),
        );
        let (known, link, groups) = tokio::try_join!(
            self.read::<Readers>(&access),
            self.read::<Link>(&link),
            self.read::<Vec<Group>>("/api/groups"),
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
            Reader::Group(group) => format!("/api/access/{kind}/{id}/group/{group}"),
            Reader::Chat(chat) => {
                let chat: String = byte_serialize(chat.as_bytes()).collect();
                format!("/api/access/{kind}/{id}/chat/{chat}")
            }
        };
        let level = level.map_or_else(|| json!("none"), |level| json!(level));
        let request = self.request(Method::PUT, &path);
        self.send(request.json(&json!({ "level": level }))).await?;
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
        let request = self.request(Method::POST, &comments_of(target));
        self.send(request.json(&NewComment { body })).await?;
        Ok(())
    }

    pub async fn star(&self, target: Target, is_starred: bool) -> Result<(), Problem> {
        let (kind, id) = target.parts();
        let method = if is_starred {
            Method::PUT
        } else {
            Method::DELETE
        };
        let request = self.request(method, &format!("/api/stars/{kind}/{id}"));
        self.send(request).await?;
        Ok(())
    }

    /// The requests that wait for the person.
    pub async fn access_requests(&self) -> Result<Vec<AccessRequest>, Problem> {
        self.read("/api/access-requests").await
    }

    /// `None` declines it.
    pub async fn decide(&self, request: Uuid, allowed: Option<Level>) -> Result<(), Problem> {
        let decision = match allowed {
            Some(level) => json!({ "decision": "allow", "level": level }),
            None => json!({ "decision": "decline" }),
        };
        let path = format!("/api/access-requests/{request}/decision");
        let request = self.request(Method::POST, &path);
        self.send(request.json(&decision)).await?;
        Ok(())
    }

    /// Hears of every change from now on.
    pub async fn follow(&self) -> Result<Changes, Problem> {
        Changes::open(&self.address, &self.token).await
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self.http.request(method, self.address.at(path));
        request.bearer_auth(self.token.expose())
    }

    async fn make(&self, path: &str, new: &Value) -> Result<Uuid, Problem> {
        self.made(self.request(Method::POST, path).json(new)).await
    }

    async fn made(&self, request: RequestBuilder) -> Result<Uuid, Problem> {
        let answer = self.send(request).await?;
        let made = whole(&self.address, answer).await?;
        let made: Made = serde_json::from_slice(&made).map_err(|_| not_artefacts(&self.address))?;
        Ok(made.id)
    }

    async fn change(&self, path: &str, change: &Value) -> Result<(), Problem> {
        self.send(self.request(Method::PATCH, path).json(change))
            .await?;
        Ok(())
    }

    async fn address_with(&self, target: Target, change: &Value) -> Result<(), Problem> {
        let (kind, id) = target.parts();
        let path = format!("/api/addresses/{kind}/{id}");
        self.send(self.request(Method::PUT, &path).json(change))
            .await?;
        Ok(())
    }

    async fn send(&self, request: RequestBuilder) -> Result<Response, Problem> {
        let answer = request.send().await;
        let answer = answer.map_err(|_| unreachable(&self.address))?;
        accept(&self.address, answer).await
    }

    async fn bytes(&self, path: &str) -> Result<Vec<u8>, Problem> {
        let answer = self.send(self.request(Method::GET, path)).await?;
        whole(&self.address, answer).await
    }

    async fn read<T: DeserializeOwned>(&self, path: &str) -> Result<T, Problem> {
        let bytes = self.bytes(path).await?;
        serde_json::from_slice(&bytes).map_err(|_| not_artefacts(&self.address))
    }
}

fn comments_of(target: Target) -> String {
    let (kind, id) = target.parts();
    format!("/api/comments/{kind}/{id}")
}

/// It follows no redirect, so the token goes to no other address.
pub(crate) fn http(address: &Address) -> Result<reqwest::Client, Problem> {
    let client = reqwest::Client::builder()
        .connect_timeout(SLOW_CONNECT)
        .read_timeout(SLOW_READ)
        .redirect(Policy::none())
        .http1_only()
        .build();
    client.map_err(|_| unreachable(address))
}

pub(crate) async fn accept(address: &Address, answer: Response) -> Result<Response, Problem> {
    let status = answer.status();
    if status.is_success() || status == StatusCode::SWITCHING_PROTOCOLS {
        return Ok(answer);
    }

    if status == StatusCode::UNAUTHORIZED {
        return Err(Problem::SignedOut);
    }

    let refusal = whole(address, answer).await?;
    let refusal: Refusal = serde_json::from_slice(&refusal).map_err(|_| not_artefacts(address))?;
    Err(Problem::Refused {
        code: refusal.code,
        message: refusal.message,
    })
}

pub(crate) async fn whole(address: &Address, mut answer: Response) -> Result<Vec<u8>, Problem> {
    let mut bytes = Vec::new();
    loop {
        let part = answer.chunk().await.map_err(|_| unreachable(address))?;
        let Some(part) = part else {
            return Ok(bytes);
        };
        if bytes.len() + part.len() > LARGEST {
            return Err(Problem::TooLarge);
        }

        bytes.extend_from_slice(&part);
    }
}

pub(crate) fn unreachable(address: &Address) -> Problem {
    Problem::Unreachable {
        address: address.to_string(),
    }
}

pub(crate) fn not_artefacts(address: &Address) -> Problem {
    Problem::NotArtefacts {
        address: address.to_string(),
    }
}

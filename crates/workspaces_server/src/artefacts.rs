//! Mycelium Artefacts, for the person at the machine of a window.

use artefacts_client::{Address, Client};
use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{ChannelId, OpenedBy},
    id::{GroupId, MachineId},
    mcp::Secret,
};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use workspaces_protocol::{
    artefacts::{Connected, MOST_LISTED, Reply, Request, State},
    message::ToWindow,
    record::Key,
};

use crate::{
    problem::Problem,
    server::{LONGEST_WAIT, Server},
};

const LONGEST_TEXT: usize = 256 * 1024;

/// Whoever has it can do everything that the person can.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SignIn {
    address: Address,
    token: Secret,
}

/// A sign-in is only for windows on the machine where the person signed in.
pub fn machine_of(by: &OpenedBy) -> Result<&MachineId, Problem> {
    match by {
        OpenedBy::Window(Some(machine)) => Ok(machine),
        OpenedBy::Window(None) => Err(Problem::other(
            "Artefacts needs a network, also for one machine. Start one in the settings of Runtime",
        )),
        OpenedBy::Server(_) | OpenedBy::Mcp => Err(Problem::NotAllowed),
    }
}

impl Server {
    pub async fn artefacts(&self, by: &OpenedBy, request: Request) -> Result<Reply, Problem> {
        let machine = machine_of(by)?;
        if let Request::Connect { address, token } = request {
            Client::new(address.clone(), token.clone())?
                .collections()
                .await?;
            let key = Key::Artefacts(machine.clone());
            self.put(None, &key, &SignIn { address, token }).await?;
            return Ok(Reply::Done);
        }

        let Some(client) = self.artefacts_client(machine).await? else {
            return match request {
                Request::Read => Ok(Reply::State(State::NotConnected)),
                _ => Err(Problem::other("Connect Artefacts first")),
            };
        };
        match request {
            Request::Read => {
                let state = match self.connected(&client).await {
                    Ok(connected) => State::Connected(connected),
                    Err(artefacts_client::Problem::SignedOut) => {
                        State::SignedOut(client.address().clone())
                    }
                    Err(problem) => return Err(problem.into()),
                };
                Ok(Reply::State(state))
            }
            Request::Artefacts { from } => {
                let artefacts = client.artefacts().await?.into_iter();
                Ok(Reply::Artefacts(
                    artefacts.skip(from).take(MOST_LISTED).collect(),
                ))
            }
            Request::Pages { from } => {
                let pages = client.pages().await?.into_iter();
                Ok(Reply::Pages(pages.skip(from).take(MOST_LISTED).collect()))
            }
            Request::Show(content) => {
                let bytes = client.content(&content).await?;
                shown(&content, bytes)
            }
            Request::Comments(target) => Ok(Reply::Comments(client.comments(target).await?)),
            Request::Comment { target, body } => {
                client.comment(target, &body).await?;
                Ok(Reply::Done)
            }
            Request::Star { target, is_starred } => {
                client.star(target, is_starred).await?;
                Ok(Reply::Done)
            }
            Request::Decide { request, allowed } => {
                client.decide(request, allowed).await?;
                Ok(Reply::Done)
            }
            Request::NewPage(place) => Ok(Reply::Made(client.new_page(place).await?)),
            Request::NewArtefact {
                kind,
                title,
                collection,
            } => {
                let made = client.new_artefact(kind, &title, collection).await?;
                Ok(Reply::Made(made))
            }
            Request::NewCollection { name } => {
                let made = client.new_collection(&name).await?;
                Ok(Reply::MadeCollection(made))
            }
            Request::Rename { target, title } => {
                client.rename(target, &title).await?;
                Ok(Reply::Done)
            }
            Request::MovePage { page, place } => {
                client.move_page(page, place).await?;
                Ok(Reply::Done)
            }
            Request::MoveArtefact {
                artefact,
                collection,
            } => {
                client.move_artefact(artefact, collection).await?;
                Ok(Reply::Done)
            }
            Request::Delete(target) => {
                client.delete(target).await?;
                Ok(Reply::Done)
            }
            Request::Versions(target) => Ok(Reply::Versions(client.versions(target).await?)),
            Request::Restore { target, version } => {
                client.restore(target, version).await?;
                Ok(Reply::Done)
            }
            Request::Sharing(target) => Ok(Reply::Sharing(client.sharing(target).await?)),
            Request::Share {
                target,
                reader,
                level,
            } => {
                client.share(target, &reader, level).await?;
                Ok(Reply::Sharing(client.sharing(target).await?))
            }
            Request::Publish { target, is_public } => {
                client.publish(target, is_public).await?;
                Ok(Reply::Sharing(client.sharing(target).await?))
            }
            Request::NameLink { target, name } => {
                client.name_link(target, &name).await?;
                Ok(Reply::Sharing(client.sharing(target).await?))
            }
            Request::Connect { .. } | Request::UploadPart { .. } | Request::Upload { .. } => {
                Err(Problem::NotAllowed)
            }
        }
    }

    pub async fn upload(
        &self,
        by: &OpenedBy,
        name: &str,
        collection: Option<Uuid>,
        bytes: Vec<u8>,
    ) -> Result<Reply, Problem> {
        let client = self.artefacts_client(machine_of(by)?).await?;
        let client = client.ok_or_else(|| Problem::other("Connect Artefacts first"))?;
        Ok(Reply::Made(client.upload(name, collection, bytes).await?))
    }

    async fn artefacts_client(&self, machine: &MachineId) -> Result<Option<Client>, Problem> {
        let address = Key::Artefacts(machine.clone()).address(None);
        let Some(record) = self.runtime.read(address).await? else {
            return Ok(None);
        };
        let SignIn { address, token } = record.value.read().map_err(|_| Problem::Newer)?;
        Ok(Some(Client::new(address, token)?))
    }

    async fn connected(&self, client: &Client) -> Result<Connected, artefacts_client::Problem> {
        let (collections, access_requests, connections) = tokio::try_join!(
            client.collections(),
            client.access_requests(),
            client.connections(),
        )?;
        let network = self.state().network.clone();
        let ours = connections
            .into_iter()
            .filter(|connection| network.is_some() && connection.network == network);
        let groups = ours.flat_map(|connection| connection.groups);
        let groups: Vec<(GroupId, Uuid)> = groups
            .filter_map(|group| Some((group.external_id.parse().ok()?, group.group_id?)))
            .collect();
        Ok(Connected {
            address: client.address().clone(),
            collections,
            access_requests,
            groups,
        })
    }

    /// Tells the window of every change, until the person is signed out.
    pub async fn follow_artefacts(self, channel: ChannelId, machine: MachineId) {
        loop {
            let client = match self.artefacts_client(&machine).await {
                Ok(Some(client)) => client,
                Ok(None) => return,
                Err(_) => {
                    sleep(LONGEST_WAIT).await;
                    continue;
                }
            };
            let mut changes = match client.follow().await {
                Ok(changes) => changes,
                Err(artefacts_client::Problem::SignedOut) => return,
                Err(_) => {
                    sleep(LONGEST_WAIT).await;
                    continue;
                }
            };
            let problem = loop {
                self.send(channel, &ToWindow::ArtefactsChanged);
                if let Err(problem) = changes.next().await {
                    break problem;
                }
            };
            if problem == artefacts_client::Problem::SignedOut {
                self.send(channel, &ToWindow::ArtefactsChanged);
                return;
            }

            sleep(LONGEST_WAIT).await;
        }
    }
}

fn shown(content: &artefacts_client::Content, bytes: Vec<u8>) -> Result<Reply, Problem> {
    use artefacts_client::{Content, LARGEST_PICTURE};
    match content {
        Content::Page(_) | Content::PageVersion { .. } | Content::Text { .. } => {
            let text = String::from_utf8_lossy(&bytes);
            let end = text.floor_char_boundary(LONGEST_TEXT);
            Ok(Reply::Text {
                text: text[..end].to_owned(),
                is_cut: end < text.len(),
            })
        }
        Content::Picture { .. } | Content::Thumbnail { .. } => {
            if u64::try_from(bytes.len()).is_ok_and(|size| size <= LARGEST_PICTURE) {
                return Ok(Reply::Picture(STANDARD.encode(bytes)));
            }

            Err(Problem::other(
                "This picture is too large to show here. Open it in Artefacts",
            ))
        }
    }
}

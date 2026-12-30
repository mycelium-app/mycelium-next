//! One window of a person, on its channel.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::Arc,
};

use runtime_client::app::{FromMycelium, refuse_unread};
use runtime_protocol::{
    app::{self, Address, Change, ChannelId, Record, Scope},
    client::RequestError,
    command::Command,
    id::{GroupId, MachineId},
    mycelium::Reading,
    raw::RawJson,
};
use swarm_protocol::{
    action::{Action, Actor, Refusal},
    id::AgentId,
    window::{FromServer, FromWindow, Needs, Reach},
};
use tokio::sync::mpsc;

use crate::{
    files,
    import::Mycelium,
    keeper::{Keeper, Written},
};

const NOT_ITS_GROUP: &str = "This machine may not use that group.";

/// How much is sent before the window has to ask for more.
const MOST_BYTES: usize = 256 * 1024;

/// What the server passes on to a window.
#[derive(Clone, Debug)]
pub enum News {
    Said(RawJson),
    Changed(Record),
    Gone(Address),
    Reach(Reach),
    /// The groups or machines may be others.
    NetworkChanged,
}

pub struct Window {
    keeper: Arc<Keeper>,
    channel: ChannelId,
    machine: Option<MachineId>,
    /// The machine of this server.
    me: Option<MachineId>,
    reach: Reach,
    /// Whether the window's machine may see a group.
    groups: BTreeMap<Option<GroupId>, bool>,
    waiting: VecDeque<Record>,
    is_open: bool,
    may_send: bool,
}

/// The channel is of no use any more.
struct Closed;

impl From<RequestError> for Closed {
    fn from(_: RequestError) -> Self {
        Self
    }
}

impl Window {
    pub fn new(
        keeper: Arc<Keeper>,
        channel: ChannelId,
        machine: Option<MachineId>,
        me: Option<MachineId>,
        reach: Reach,
    ) -> Self {
        Self {
            keeper,
            channel,
            machine,
            me,
            reach,
            groups: BTreeMap::new(),
            waiting: VecDeque::new(),
            is_open: false,
            may_send: true,
        }
    }

    /// Serves the window until its channel closes, which drops the sender of
    /// `news`.
    pub async fn serve(mut self, mut news: mpsc::UnboundedReceiver<News>) {
        while let Some(next) = news.recv().await {
            if self.take(next).await.is_err() {
                break;
            }
        }

        let channel = self.channel;
        let close = app::Command::CloseChannel { channel };
        let _ = self.keeper.runtime.request(Command::App(close)).await;
    }

    async fn take(&mut self, news: News) -> Result<(), Closed> {
        match news {
            News::Said(message) => match message.read::<FromWindow>() {
                Ok(message) => self.answer(message).await,
                Err(_) => {
                    eprintln!("A window sent something that this version does not know");
                    let refused = refuse_unread(&message, "request", "Swarm");
                    let Some((request, message)) = refused else {
                        return Ok(());
                    };
                    self.send(&FromServer::Refused { request, message }).await
                }
            },
            News::Changed(record) => self.show([record]).await,
            News::Gone(address) => self.hide(vec![address]).await,
            News::Reach(reach) => {
                self.reach = reach;
                self.send(&FromServer::Reach(reach)).await
            }
            News::NetworkChanged => self.check_groups().await,
        }
    }

    async fn answer(&mut self, message: FromWindow) -> Result<(), Closed> {
        match message {
            FromWindow::Open => {
                self.is_open = true;
                self.send(&FromServer::Reach(self.reach)).await?;
                let records = self.keeper.book().records();
                self.gather(records).await?;
                self.send_some().await?;
                self.may_send = self.waiting.is_empty();
                Ok(())
            }
            FromWindow::Next => {
                self.may_send = true;
                self.send_waiting().await
            }
            FromWindow::Act { request, action } => match self.act(&action).await {
                Ok(Written { changed, gone }) => {
                    self.show(changed).await?;
                    while !self.waiting.is_empty() {
                        self.send_some().await?;
                    }

                    self.hide(gone).await?;
                    self.send(&FromServer::Done { request }).await
                }
                Err(Refusal(message)) => self.send(&FromServer::Refused { request, message }).await,
            },
            FromWindow::FindInMycelium { request } => self.find_in_mycelium(request).await,
            FromWindow::ListFiles {
                request,
                agent,
                folder,
            } => {
                let listed = match self.folder(agent).await {
                    Ok(root) => files::list(&root, &folder).await,
                    Err(message) => Err(message),
                };
                self.send(&match listed {
                    Ok(files) => FromServer::Files { request, files },
                    Err(message) => FromServer::Refused { request, message },
                })
                .await
            }
            FromWindow::ReadFile {
                request,
                agent,
                path,
            } => {
                let read = match self.folder(agent).await {
                    Ok(root) => files::read(&root, &path).await,
                    Err(message) => Err(message),
                };
                self.send(&match read {
                    Ok(text) => FromServer::File { request, text },
                    Err(message) => FromServer::Refused { request, message },
                })
                .await
            }
        }
    }

    async fn find_in_mycelium(&self, request: u64) -> Result<(), Closed> {
        let runtime = &self.keeper.runtime;
        let read = runtime.read_mycelium(self.channel, Reading::Duties).await;
        let needs = match read {
            Ok(FromMycelium::Gave(document)) => {
                return match serde_json::from_slice::<Mycelium>(&document) {
                    Ok(mycelium) => self.send_found(request, &mycelium).await,
                    Err(_) => {
                        let message = "Mycelium gave its agents in a form that this version does \
                                       not know. Update Mycelium Runtime, then try again.";
                        self.refuse(request, message.to_owned()).await
                    }
                };
            }
            Ok(FromMycelium::SignedOut) => Needs::SignIn,
            Ok(FromMycelium::TooOld) => Needs::Update,
            Err(error) => return self.refuse(request, error.to_string()).await,
        };
        self.send(&FromServer::MyceliumNeeds { request, needs })
            .await
    }

    async fn send_found(&self, request: u64, mycelium: &Mycelium) -> Result<(), Closed> {
        let found = mycelium.found(&self.keeper.book());
        for found in found {
            let found = Box::new(found);
            self.send(&FromServer::InMycelium { request, found })
                .await?;
        }

        self.send(&FromServer::Done { request }).await
    }

    async fn refuse(&self, request: u64, message: String) -> Result<(), Closed> {
        self.send(&FromServer::Refused { request, message }).await
    }

    /// An imported agent keeps its group, which may not be here yet.
    async fn make_group(&mut self, group: Option<GroupId>) -> Result<(), Refusal> {
        let sees = self.sees(group).await.unwrap_or(false);
        let Some(missing) = group.filter(|_| !sees) else {
            return Ok(());
        };

        let runtime = &self.keeper.runtime;
        let made = runtime.make_group_of_mycelium(self.channel, missing);
        match made.await {
            Ok(FromMycelium::Gave(())) => {
                self.groups.remove(&group);
                Ok(())
            }
            Ok(FromMycelium::SignedOut | FromMycelium::TooOld) => Err(Refusal(
                "Its group is not here, and the sign-in to Mycelium has ended. Import it again \
                 from New agent."
                    .into(),
            )),
            Err(error) => Err(Refusal(error.to_string())),
        }
    }

    async fn act(&mut self, action: &Action) -> Result<Written, Refusal> {
        if let Action::Import(start) = action {
            self.make_group(start.group).await?;
        }

        self.may_use(self.groups_about(action)).await?;
        let planned = {
            let book = self.keeper.book();
            self.keeper.plan(&book, Actor::Person, action)?
        };
        self.may_use(groups_of(&planned)).await?;
        let allowed = &self.groups;
        self.keeper
            .write(|book| {
                let changes = self.keeper.plan(book, Actor::Person, action)?;
                let is_allowed = |group| allowed.get(&group).copied().unwrap_or(false);
                if groups_of(&changes).into_iter().all(is_allowed) {
                    Ok(changes)
                } else {
                    Err(Refusal(NOT_ITS_GROUP.into()))
                }
            })
            .await
    }

    /// The groups of what the action names. A refusal can tell of them.
    fn groups_about(&self, action: &Action) -> BTreeSet<Option<GroupId>> {
        let book = self.keeper.book();
        let agents = action.agents().into_iter();
        let mut groups: BTreeSet<_> = agents.filter_map(|agent| book.group_of(agent)).collect();
        let talk = action.talk().and_then(|talk| book.talks.get(&talk));
        groups.extend(talk.map(|kept| kept.group()));
        groups
    }

    async fn may_use(&mut self, groups: BTreeSet<Option<GroupId>>) -> Result<(), Refusal> {
        for group in groups {
            match self.sees(group).await {
                Ok(true) => {}
                Ok(false) => return Err(Refusal(NOT_ITS_GROUP.into())),
                Err(_) => {
                    let message = "Mycelium Runtime is not reachable. Try again.";
                    return Err(Refusal(message.into()));
                }
            }
        }

        Ok(())
    }

    async fn folder(&mut self, agent: AgentId) -> Result<PathBuf, String> {
        let found = {
            let book = self.keeper.book();
            let kept = book.agents.get(&agent);
            kept.map(|kept| (kept.group(), kept.value.chat))
        };
        let Some((group, chat)) = found else {
            return Err("There is no such agent. It may have been deleted.".into());
        };

        let may_see = self.sees(group).await;
        if !may_see.unwrap_or(false) {
            return Err(NOT_ITS_GROUP.into());
        }

        let chats = self.keeper.chats();
        let chat = chats.get(&chat);
        if chat.is_some_and(|chat| chat.machine.is_some() && chat.machine != self.me) {
            return Err("Its files are on another machine, which cannot be reached now.".into());
        }

        let path = chat.and_then(|chat| chat.path.clone());
        path.map(PathBuf::from)
            .ok_or_else(|| "It has no files yet. They are here once it has had a round.".into())
    }

    async fn show(&mut self, records: impl IntoIterator<Item = Record>) -> Result<(), Closed> {
        if !self.is_open {
            return Ok(());
        }

        self.gather(records).await?;
        self.send_waiting().await
    }

    async fn hide(&mut self, gone: Vec<Address>) -> Result<(), Closed> {
        if !self.is_open {
            return Ok(());
        }

        let mut told = Vec::new();
        for address in gone {
            let may_see = match address.scope {
                Scope::Network => true,
                Scope::Group(group) => self.sees(group).await?,
            };
            if may_see {
                self.waiting.retain(|record| record.address != address);
                told.push(address);
            }
        }

        if told.is_empty() {
            return Ok(());
        }

        self.send(&FromServer::Records {
            changed: Vec::new(),
            gone: told,
            more: !self.waiting.is_empty(),
        })
        .await
    }

    async fn gather(&mut self, records: impl IntoIterator<Item = Record>) -> Result<(), Closed> {
        for record in records {
            let may_see = match record.address.scope {
                Scope::Network => true,
                Scope::Group(group) => self.sees(group).await?,
            };
            if may_see {
                self.waiting.push_back(record);
            }
        }

        Ok(())
    }

    async fn sees(&mut self, group: Option<GroupId>) -> Result<bool, RequestError> {
        if let Some(sees) = self.groups.get(&group) {
            return Ok(*sees);
        }

        let runtime = &self.keeper.runtime;
        let sees = runtime.may_open(self.machine.as_ref(), group).await?;
        self.groups.insert(group, sees);
        Ok(sees)
    }

    /// A window that may see more or less than before opens a new channel.
    async fn check_groups(&mut self) -> Result<(), Closed> {
        let before = std::mem::take(&mut self.groups);
        for (group, saw) in before {
            if self.sees(group).await? != saw {
                return Err(Closed);
            }
        }

        Ok(())
    }

    async fn send_waiting(&mut self) -> Result<(), Closed> {
        if !self.may_send || self.waiting.is_empty() {
            return Ok(());
        }

        self.send_some().await?;
        self.may_send = self.waiting.is_empty();
        Ok(())
    }

    async fn send_some(&mut self) -> Result<(), Closed> {
        let mut changed = Vec::new();
        let mut bytes = 0;
        while bytes < MOST_BYTES
            && let Some(record) = self.waiting.pop_front()
        {
            bytes += record.value.as_str().len();
            changed.push(record);
        }

        let more = !self.waiting.is_empty();
        self.send(&FromServer::Records {
            changed,
            gone: Vec::new(),
            more,
        })
        .await
    }

    async fn send(&self, message: &FromServer) -> Result<(), Closed> {
        let message = RawJson::of(message).map_err(|_| Closed)?;
        let send = app::Command::Send {
            channel: self.channel,
            message,
        };
        self.keeper.runtime.request(Command::App(send)).await?;
        Ok(())
    }
}

fn groups_of(changes: &[Change]) -> BTreeSet<Option<GroupId>> {
    let scopes = changes.iter().map(|change| change.address.scope);
    scopes
        .filter_map(|scope| match scope {
            Scope::Group(group) => Some(group),
            Scope::Network => None,
        })
        .collect()
}

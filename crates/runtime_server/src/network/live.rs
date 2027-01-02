//! Chats of a group that does not allow this control plane node to have them. A person here
//! may open them, so they are read on a machine that has them. This one keeps nothing of them.

use std::iter;

use runtime_ledger::Changes;
use runtime_protocol::{
    client::{Client, RequestError},
    command::{ChatSummary, Command, FromServer, Reply},
};

use super::*;
use crate::reader::Reader;

const ANSWERS_WITHIN: Duration = Duration::from_secs(5);
const MESSAGES_WAITING: usize = 256;

/// A connection to another machine's chats, as a phone has one.
pub struct Elsewhere {
    pub client: Client,
    /// Ends with the connection, or once more wait than there is room for.
    pub messages: mpsc::Receiver<FromServer>,
}

/// What can change where a chat is read.
pub struct LiveNews {
    ledger: Changes,
    settings: watch::Receiver<()>,
    links: watch::Receiver<Gone>,
}

impl LiveNews {
    /// `false` once this machine is not in the network any more.
    pub async fn next(&mut self) -> bool {
        tokio::select! {
            more = self.ledger.next() => more,
            changed = self.settings.changed() => changed.is_ok(),
            changed = self.links.changed() => changed.is_ok(),
        }
    }
}

impl Network {
    /// The group of a chat that is open here but has to be read on another machine.
    pub fn lives_elsewhere(&self, chat: ChatId) -> Option<Option<GroupId>> {
        let known = self.known_chat(chat).ok()?;
        let is_here = matches!(self.right(chat), Right::Owned { .. } | Right::Left);
        (!is_here && self.is_unticked(known.group)).then_some(known.group)
    }

    /// `None` on a machine that is no control plane node.
    pub fn follow_live(&self) -> Option<LiveNews> {
        let place = self.place().ok()?;
        Some(LiveNews {
            ledger: place.ledger.as_ref()?.changes(),
            settings: self.follow_settings(),
            links: self.follow_links(),
        })
    }

    /// The machines within reach that have all of a chat, the one that runs it first.
    pub fn live_sources(&self, chat: ChatId) -> Vec<MachineId> {
        let (Ok(place), Ok(known)) = (self.place(), self.known_chat(chat)) else {
            return Vec::new();
        };
        let nodes = place.control_plane().into_iter();
        let nodes = nodes.filter(|node| {
            *node != known.owner && place.rules().may_host(known.group, node).is_ok()
        });
        let sources = iter::once(known.owner.clone()).chain(nodes);
        let me = place.mesh.machine();
        sources
            .filter(|source| source != me && self.is_online(source))
            .collect()
    }

    /// Whether the chat's new machine still gets its files.
    pub fn is_arriving(&self, chat: ChatId) -> bool {
        let news = self.news().follow();
        let news = news.borrow();
        news.of(chat).is_some_and(|it| it.progress.is_some())
    }

    /// The machines within reach that together list the chats that live elsewhere.
    pub fn live_lists(&self) -> BTreeSet<MachineId> {
        let Ok(place) = self.place() else {
            return BTreeSet::new();
        };
        let Ok(facts) = place.facts() else {
            return BTreeSet::new();
        };
        let (rules, nodes, me) = (place.rules(), place.control_plane(), place.mesh.machine());
        let mut lists = BTreeSet::new();
        for group in place.groups() {
            if !self.is_unticked(group) {
                continue;
            }

            let has_all =
                |node: &&MachineId| self.is_online(node) && rules.may_host(group, node).is_ok();
            match nodes.iter().find(has_all) {
                Some(node) => lists.extend([node.clone()]),
                None => {
                    let of_group = facts.chats.values().filter(|chat| chat.group == group);
                    let owners = of_group.map(|chat| &chat.owner);
                    let owners = owners.filter(|owner| *owner != me && self.is_online(owner));
                    lists.extend(owners.cloned());
                }
            }
        }

        lists
    }

    /// Whether a chat that `machine` listed is one that `reader` has to read elsewhere. A
    /// worker knows only the chats that it runs.
    pub fn is_live_on(&self, machine: &MachineId, listed: &ChatSummary, reader: &Reader) -> bool {
        let knows_all = || {
            self.place()
                .is_ok_and(|place| place.control_plane().contains(machine))
        };
        (listed.machine.as_ref() == Some(machine) || knows_all())
            && reader
                .may_open_elsewhere(listed.chat)
                .is_some_and(|it| it.is_ok())
    }

    /// Connects to another machine's chats and asks it the first thing there.
    pub async fn ask_elsewhere(
        &self,
        machine: &MachineId,
        command: Command,
    ) -> Answer<(Elsewhere, Reply)> {
        let asking = async {
            let elsewhere = self.open_elsewhere(machine).await?;
            let answer = elsewhere.client.request(command).await;
            Ok((elsewhere, answer.map_err(refused_by)?))
        };
        let answer = timeout(ANSWERS_WITHIN, asking).await;
        answer.unwrap_or_else(|_| Err(no_answer_from(&self.name_of(machine))))
    }

    pub async fn open_elsewhere(&self, machine: &MachineId) -> Answer<Elsewhere> {
        let place = self.place()?;
        let opening = async {
            let mut stream = place.mesh.open(machine, VIEWER, Priority::Normal).await?;
            write_message(&mut stream.send, b"null").await?;
            let admitted = read_message(&mut stream.recv).await?;
            let admitted: Answer<()> = serde_json::from_slice(&admitted)?;
            if admitted.is_err() {
                return Ok(None);
            }

            let (heard, messages) = mpsc::channel(MESSAGES_WAITING);
            let mut heard = Some(heard);
            let on_message = move |message| {
                heard.take_if(|heard| heard.try_send(message).is_err());
            };
            let client = Client::over(stream.recv, stream.send, on_message).await?;
            anyhow::Ok(Some(Elsewhere { client, messages }))
        };

        let name = place.name_of(machine);
        match timeout(ANSWERS_WITHIN, opening).await {
            Ok(Ok(Some(elsewhere))) => Ok(elsewhere),
            Ok(Ok(None)) => Err(refusal(
                ErrorReason::Unavailable,
                format!("{name} runs an older version of Mycelium Runtime. Update it there"),
            )),
            _ => Err(no_answer_from(&name)),
        }
    }

    /// Why a chat that lives elsewhere cannot be read now.
    pub fn no_live_source(&self, group: Option<GroupId>) -> CommandError {
        let Ok(place) = self.place() else {
            return out_of_contact();
        };
        let hosts = place.rules().hosts(group, None, Move::ByPerson);
        let hosts = hosts.unwrap_or_default();
        let names: Vec<_> = hosts.iter().map(|host| place.name_of(host)).collect();
        let message = match names.as_slice() {
            [] => "The machine that runs this chat is not online".to_owned(),
            [name] => format!(
                "This chat is not kept on this machine, and {name}, which has it, is not online. Check that {name} is on and connected"
            ),
            names => format!(
                "This chat is not kept on this machine, and no machine that has it is online. Check that one of these is on and connected: {}",
                names.join(", ")
            ),
        };
        refusal(ErrorReason::Unavailable, message)
    }
}

pub fn refused_by(error: RequestError) -> CommandError {
    match error {
        RequestError::Refused(error) => error,
        RequestError::Disconnected => out_of_contact(),
    }
}

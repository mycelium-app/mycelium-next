//! What one window, or the server of another machine, asks for.

use std::path::PathBuf;

use artefacts_client::LARGEST_UPLOAD;
use base64::{Engine, engine::general_purpose::STANDARD};
use runtime_protocol::{
    app::{ChannelId, OpenedBy},
    command::ChatSummary,
    id::{ChatId, GroupId},
    log::ChatFolder,
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet, spawn_blocking},
};
use uuid::Uuid;
use workspaces_protocol::{
    artefacts, files,
    message::{FromWindow, Reply, Request, ToWindow},
};

use crate::{
    artefacts::machine_of, files as folder_files, folders, problem::Problem, server::Server,
    terminals::Terminals,
};

pub struct Window {
    server: Server,
    channel: ChannelId,
    by: OpenedBy,
    terminals: Terminals,
    watching: Option<JoinHandle<()>>,
    /// Tells of changes in Artefacts.
    following: Option<JoinHandle<()>>,
    /// What was sent so far of a file for Artefacts.
    upload: Option<(Uuid, Vec<u8>)>,
}

impl Window {
    pub fn new(server: Server, channel: ChannelId, by: OpenedBy) -> Self {
        Self {
            server,
            channel,
            by,
            terminals: Terminals::default(),
            watching: None,
            following: None,
            upload: None,
        }
    }

    /// Until the channel closes.
    pub async fn serve(mut self, mut requests: mpsc::UnboundedReceiver<FromWindow>) {
        let mut opening = JoinSet::new();
        loop {
            let FromWindow { id, request } = tokio::select! {
                asked = requests.recv() => {
                    let Some(asked) = asked else {
                        break;
                    };
                    if let Request::OpenTerminal { chat, .. } = asked.request {
                        let server = self.server.clone();
                        opening.spawn(async move {
                            server.learn_folder(chat).await;
                            asked
                        });
                        continue;
                    }

                    asked
                }
                Some(Ok(asked)) = opening.join_next() => asked,
            };
            match &request {
                Request::Artefacts(artefacts::Request::Read) => self.follow_artefacts(),
                Request::Artefacts(artefacts::Request::Connect { .. }) => {
                    if let Some(following) = self.following.take() {
                        following.abort();
                    }
                }
                _ => {}
            }

            let result = match request {
                Request::Artefacts(artefacts::Request::UploadPart { upload, bytes }) => {
                    self.keep_part(upload, &bytes)
                }
                Request::Artefacts(artefacts::Request::Upload {
                    upload,
                    name,
                    collection,
                }) => {
                    let kept = self.upload.take_if(|(known, _)| *known == upload);
                    let (_, bytes) = kept.unwrap_or_default();
                    let (server, by, channel) =
                        (self.server.clone(), self.by.clone(), self.channel);
                    tokio::spawn(async move {
                        let result = server.upload(&by, &name, collection, bytes).await;
                        reply(&server, channel, id, result.map(Reply::Artefacts));
                    });
                    continue;
                }
                Request::Git { .. }
                | Request::Files { .. }
                | Request::Artefacts(_)
                | Request::Branches { .. }
                | Request::Folders { .. }
                | Request::StartAssistant { .. }
                | Request::WriteToAssistant { .. }
                | Request::StartWorkspace(_)
                | Request::RunOnDesktop { .. } => {
                    let (server, by, channel) =
                        (self.server.clone(), self.by.clone(), self.channel);
                    tokio::spawn(async move {
                        let result = answer_apart(&server, &by, request).await;
                        reply(&server, channel, id, result);
                    });
                    continue;
                }
                request => self.answer(request).await,
            };
            reply(&self.server, self.channel, id, result);
        }

        for task in [self.watching, self.following].into_iter().flatten() {
            task.abort();
        }
    }

    fn keep_part(&mut self, upload: Uuid, bytes: &str) -> Result<Reply, Problem> {
        machine_of(&self.by)?;
        let part = STANDARD.decode(bytes);
        let part = part.map_err(|error| Problem::other(error.to_string()))?;
        let kept = self.upload.take_if(|(known, _)| *known == upload);
        let (_, mut kept) = kept.unwrap_or_default();
        if kept.len() + part.len() > LARGEST_UPLOAD {
            return Err(Problem::other("This file is larger than 40 MB"));
        }

        kept.extend_from_slice(&part);
        self.upload = Some((upload, kept));
        Ok(Reply::Artefacts(artefacts::Reply::Done))
    }

    fn follow_artefacts(&mut self) {
        let is_following = self.following.as_ref();
        if is_following.is_some_and(|following| !following.is_finished()) {
            return;
        }

        if let Ok(machine) = machine_of(&self.by) {
            let server = self.server.clone();
            let follow = server.follow_artefacts(self.channel, machine.clone());
            self.following = Some(tokio::spawn(follow));
        }
    }

    /// Requests whose order counts.
    async fn answer(&mut self, request: Request) -> Result<Reply, Problem> {
        let is_window = matches!(self.by, OpenedBy::Window(_));
        if !is_window {
            return Err(Problem::NotAllowed);
        }

        match request {
            Request::Follow => self.server.let_follow(self.channel).await,
            Request::Change(change) => {
                check_group(&self.server, &self.by, change.group).await?;
                self.server.change(change.group, change.what).await?;
            }
            Request::Watch { chat } => {
                if let Some(watching) = self.watching.take() {
                    watching.abort();
                }

                if let Some(chat) = chat {
                    let (server, by, channel) =
                        (self.server.clone(), self.by.clone(), self.channel);
                    self.watching = Some(tokio::spawn(async move {
                        let mut changes = server.rules.subscribe();
                        let mut was_unknown = false;
                        let folder = loop {
                            if let Ok((_, folder)) = chat_here(&server, &by, chat).await {
                                break folder;
                            }

                            was_unknown = true;
                            if changes.changed().await.is_err() {
                                return;
                            }
                        };
                        if was_unknown {
                            server.send(channel, &ToWindow::FolderChanged { chat });
                        }

                        server.watch(channel, chat, folder).await;
                    }));
                }
            }
            Request::OpenTerminal { chat, size } => {
                chat_here(&self.server, &self.by, chat).await?;
                let opened = self
                    .terminals
                    .open(&self.server, self.channel, chat, size)
                    .await?;
                return Ok(Reply::Terminal(opened));
            }
            Request::Type { terminal, bytes } => self.terminals.write(terminal, &bytes)?,
            Request::Resize { terminal, size } => self.terminals.resize(terminal, size)?,
            Request::CloseTerminal { terminal } => self.terminals.close(terminal),
            Request::Shown { terminal, bytes } => self.terminals.shown(terminal, bytes),
            _ => return Err(Problem::NotAllowed),
        }

        Ok(Reply::Done)
    }
}

fn reply(server: &Server, channel: ChannelId, id: u64, result: Result<Reply, Problem>) {
    let result = result.map_err(|problem| problem.to_string());
    server.send(channel, &ToWindow::Answer { id, result });
}

/// Requests that can take long, and do not wait for each other.
async fn answer_apart(server: &Server, by: &OpenedBy, request: Request) -> Result<Reply, Problem> {
    match request {
        Request::Git { chat, request } => {
            server.learn_folder(chat).await;
            chat_here(server, by, chat).await?;
            Ok(Reply::Git(server.git(chat).answer(request).await?))
        }
        Request::Files { chat, request } => {
            server.learn_folder(chat).await;
            let (_, folder) = chat_here(server, by, chat).await?;
            Ok(Reply::Files(read_files(folder, request).await?))
        }
        Request::Artefacts(request) => Ok(Reply::Artefacts(server.artefacts(by, request).await?)),
        Request::Branches { chats } => {
            let branches = chats.into_iter().map(async |chat| {
                server.learn_folder(chat).await;
                chat_here(server, by, chat).await.ok()?;
                let branch = server.git(chat).branch().await.ok()??;
                Some((chat, branch))
            });
            let branches = futures_util::future::join_all(branches).await;
            Ok(Reply::Branches(branches.into_iter().flatten().collect()))
        }
        Request::Folders { path } => {
            check_group(server, by, None).await?;
            let listed = spawn_blocking(move || folders::list(path.as_deref())).await;
            listed.map_err(|error| Problem::other(error.to_string()))?
        }
        Request::StartAssistant { group, assistant } => {
            check_group(server, by, group).await?;
            let chat = server.start_assistant(group, assistant).await?;
            Ok(Reply::Started { chat })
        }
        Request::WriteToAssistant {
            group,
            assistant,
            prompt,
            content,
        } => {
            check_group(server, by, group).await?;
            let chat = server
                .write_to_assistant(group, assistant, prompt, content)
                .await?;
            Ok(Reply::Started { chat })
        }
        Request::StartWorkspace(start) if matches!(by, OpenedBy::Server(_)) => {
            check_group(server, by, start.group).await?;
            let chat = start.chat;
            server.start_workspace(start).await?;
            Ok(Reply::Started { chat })
        }
        Request::RunOnDesktop { chat, command } if matches!(by, OpenedBy::Server(_)) => {
            server.learn_folder(chat).await;
            chat_here(server, by, chat).await?;
            server.run_on_desktop(chat, command).await?;
            Ok(Reply::Done)
        }
        _ => Err(Problem::NotAllowed),
    }
}

async fn read_files(folder: PathBuf, request: files::Request) -> Result<files::Reply, Problem> {
    let read = spawn_blocking(move || folder_files::answer(&folder, &request)).await;
    read.map_err(|error| Problem::other(error.to_string()))?
}

async fn check_group(
    server: &Server,
    by: &OpenedBy,
    group: Option<GroupId>,
) -> Result<(), Problem> {
    if server.may_see(by, group).await {
        return Ok(());
    }

    Err(Problem::NotAllowed)
}

/// A chat whose folder is on this machine, for somebody who may see it.
async fn chat_here(
    server: &Server,
    by: &OpenedBy,
    chat: ChatId,
) -> Result<(ChatSummary, PathBuf), Problem> {
    let summary = server.chat(chat).ok_or(Problem::NoFolder)?;
    check_group(server, by, summary.group).await?;
    if !server.is_here(&summary) {
        return Err(Problem::NoFolder);
    }

    let folder = folder_of(&summary).ok_or(Problem::NoFolder)?;
    Ok((summary, folder))
}

pub fn folder_of(chat: &ChatSummary) -> Option<PathBuf> {
    let chosen = match &chat.folder {
        ChatFolder::Chosen(folder) => Some(folder),
        ChatFolder::Throwaway => None,
    };
    chat.path.as_ref().or(chosen).map(PathBuf::from)
}

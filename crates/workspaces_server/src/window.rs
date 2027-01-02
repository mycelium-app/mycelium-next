//! What one window, or the server of another machine, asks for.

use std::path::PathBuf;

use runtime_protocol::{
    app::{ChannelId, OpenedBy},
    command::ChatSummary,
    id::{ChatId, GroupId, MachineId, Tag},
    log::ChatFolder,
};
use tokio::{
    sync::mpsc,
    task::{JoinHandle, JoinSet, spawn_blocking},
};
use workspaces_protocol::{
    ASSISTANT_TAG, files,
    message::{FromWindow, Reply, Request, ToWindow},
};

use crate::{
    files as folder_files, folders, problem::Problem, server::Server, terminals::Terminals,
};

pub struct Window {
    server: Server,
    channel: ChannelId,
    by: OpenedBy,
    terminals: Terminals,
    watching: Option<JoinHandle<()>>,
}

impl Window {
    pub fn new(server: Server, channel: ChannelId, by: OpenedBy) -> Self {
        Self {
            server,
            channel,
            by,
            terminals: Terminals::default(),
            watching: None,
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
            let result = match request {
                Request::Git { .. }
                | Request::Files { .. }
                | Request::Branches { .. }
                | Request::Folders { .. }
                | Request::StartAssistant { .. }
                | Request::WriteToAssistant { .. }
                | Request::StartWorkspace(_)
                | Request::FindToImport
                | Request::Import(_)
                | Request::RunOnDesktop { .. }
                | Request::ForPhone { .. } => {
                    let (server, by, channel) =
                        (self.server.clone(), self.by.clone(), self.channel);
                    tokio::spawn(async move {
                        let result = answer_apart(&server, channel, &by, request).await;
                        reply(&server, channel, id, result);
                    });
                    continue;
                }
                request => self.answer(request).await,
            };
            reply(&self.server, self.channel, id, result);
        }

        if let Some(watching) = self.watching {
            watching.abort();
        }
    }

    /// Requests whose order counts.
    async fn answer(&mut self, request: Request) -> Result<Reply, Problem> {
        let is_window = matches!(self.by, OpenedBy::Window(_) | OpenedBy::Phone { .. });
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
                        let mut is_first = true;
                        loop {
                            let here = chat_here(&server, &by, chat).await;
                            let was_first = std::mem::replace(&mut is_first, false);
                            let Ok((_, folder)) = here else {
                                if changes.changed().await.is_err() {
                                    return;
                                }

                                continue;
                            };
                            if !was_first {
                                server.send(channel, &ToWindow::FolderChanged { chat });
                            }

                            let is_same = async || {
                                let here = chat_here(&server, &by, chat).await;
                                here.is_ok_and(|(_, now)| now == folder)
                            };
                            tokio::select! {
                                () = server.watch(channel, chat, &folder) => {}
                                () = async {
                                    while changes.changed().await.is_ok() && is_same().await {}
                                } => {}
                            }
                        }
                    }));
                }
            }
            Request::OpenTerminal { chat, size } => {
                chat_here(&self.server, &self.by, chat).await?;
                let opened = self
                    .terminals
                    .open(&self.server, self.channel, &self.by, chat, size)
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
async fn answer_apart(
    server: &Server,
    channel: ChannelId,
    by: &OpenedBy,
    request: Request,
) -> Result<Reply, Problem> {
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
            let chat = server
                .start_assistant(group, assistant, phone_of(by))
                .await?;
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
                .write_to_assistant(group, assistant, prompt, content, phone_of(by))
                .await?;
            Ok(Reply::Started { chat })
        }
        Request::FindToImport if matches!(by, OpenedBy::Window(_)) => {
            Ok(Reply::Import(server.find_to_import(channel).await?))
        }
        Request::Import(choice) if matches!(by, OpenedBy::Window(_)) => {
            Ok(Reply::Import(server.import(channel, by, &choice).await?))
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
        Request::ForPhone { phone, request } => {
            let OpenedBy::Server(through) = by else {
                return Err(Problem::NotAllowed);
            };
            let is_passed_on = matches!(
                *request,
                Request::StartAssistant { .. } | Request::WriteToAssistant { .. }
            );
            if !is_passed_on {
                return Err(Problem::NotAllowed);
            }

            let by = OpenedBy::Phone {
                phone,
                through: through.clone(),
            };
            Box::pin(answer_apart(server, channel, &by, *request)).await
        }
        _ => Err(Problem::NotAllowed),
    }
}

fn phone_of(by: &OpenedBy) -> Option<&MachineId> {
    match by {
        OpenedBy::Phone { phone, .. } => Some(phone),
        _ => None,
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

/// Whether its folder is one that Runtime made for it, which no other chat can use.
pub fn has_own_folder(chat: &ChatSummary) -> bool {
    chat.folder == ChatFolder::Throwaway
}

/// Whether it is a workspace that was started without a folder. Those its agent starts
/// have to be the same, or they would follow the rules for chats with a folder.
pub fn starts_only_own_folders(chat: &ChatSummary) -> bool {
    has_own_folder(chat) && !chat.tags.contains(&Tag::new(ASSISTANT_TAG))
}

pub fn folder_of(chat: &ChatSummary) -> Option<PathBuf> {
    let chosen = match &chat.folder {
        ChatFolder::Chosen(folder) => Some(folder),
        ChatFolder::Throwaway => None,
    };
    chat.path.as_ref().or(chosen).map(PathBuf::from)
}

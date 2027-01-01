//! Assistants, and the one chat that each of them has.

use std::collections::BTreeSet;

use runtime_protocol::{
    app::{AgentInputs, Change},
    command::{Command, ErrorReason, Reply, StartChat},
    id::{ChatId, GroupId, PromptId, Tag},
    log::ChatFolder,
};
use serde_json::json as value;
use workspaces_protocol::{
    ASSISTANT_TAG, TAG,
    message::AssistantLook,
    record::{
        Assistant, AssistantId, Environment, Key, Secret, Workflow, WorkflowId, Workspace,
        secret_name_problem,
    },
};

use crate::{
    problem::Problem,
    server::Server,
    store::{expects, json},
};

impl Server {
    /// The group of a chat, as far as this machine has a copy of the chat. Anybody in a
    /// group may choose the ID of an assistant, and its chat follows from that.
    async fn known_group(&self, chat: ChatId) -> Result<Option<Option<GroupId>>, Problem> {
        if let Some(known) = self.chat(chat) {
            return Ok(Some(known.group));
        }

        let tags = BTreeSet::new();
        let Reply::Chats(chats) = self.command(Command::ListChats { tags }).await? else {
            return Err(Problem::other("Mycelium Runtime gave an odd answer"));
        };
        let known = chats.iter().find(|known| known.chat == chat);
        Ok(known.map(|known| known.group))
    }

    /// The chat of an assistant, which is started if it has none. If that was deleted, the
    /// assistant gets another one. An assistant that is deleted meanwhile keeps none.
    pub async fn chat_of(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        assistant: &Assistant,
    ) -> Result<ChatId, Problem> {
        let mut assistant = assistant.clone();
        loop {
            let chat = assistant.chat(id);
            let known = self.known_group(chat).await?;
            if known.is_some_and(|known| known != group) {
                return Err(Problem::NotAllowed);
            }

            if self.chat(chat).is_some() {
                return Ok(chat);
            }

            let started = self.command(Command::StartChat(StartChat {
                chat,
                group,
                folder: ChatFolder::Throwaway,
                tags: BTreeSet::from([Tag::new(TAG), Tag::new(ASSISTANT_TAG)]),
                route: assistant.route,
                agent: None,
                limits: Default::default(),
                place: Default::default(),
                inputs: AgentInputs {
                    instructions: Some(Key::Instructions(id).address(group)),
                    environment: Some(Key::Environment(id).address(group)),
                },
                repository: None,
            }));
            match started.await {
                Ok(_) => {
                    let key = Key::Assistant(id);
                    let record = self.read_record::<Assistant>(group, &key);
                    let now = record.await;
                    if now.as_ref().is_ok_and(|now| now.chat(id) == chat) {
                        return Ok(chat);
                    }

                    if matches!(now, Ok(_) | Err(Problem::Gone)) {
                        self.command(Command::DeleteChat { chat }).await?;
                    }

                    assistant = now?;
                }
                Err(problem) if problem.is_refusal(ErrorReason::ChatDeleted) => {
                    self.replace_chat(group, id, chat).await?;
                    assistant = self.read_record(group, &Key::Assistant(id)).await?;
                    let new = assistant.chat(id);
                    if let Err(problem) = self.hand_on_work(group, chat, new).await {
                        eprintln!("The work of the deleted chat {chat} stays with it: {problem}");
                    }
                }
                Err(problem) if problem.is_refusal(ErrorReason::Conflict) => {
                    return Ok(chat);
                }
                Err(problem) => return Err(problem),
            }
        }
    }

    /// Gives an assistant another chat, unless somebody else has done so already.
    async fn replace_chat(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        deleted: ChatId,
    ) -> Result<(), Problem> {
        let new_chat = Some(ChatId::generate());
        self.update(group, &Key::Assistant(id), |old: Option<Assistant>| {
            let old = old.ok_or(Problem::Gone)?;
            if old.chat(id) != deleted {
                return Ok(Some(old));
            }

            Ok(Some(Assistant { new_chat, ..old }))
        })
        .await
    }

    /// Gives what the agent of a deleted chat started to its new chat, and removes what
    /// was only about the deleted one.
    async fn hand_on_work(
        &self,
        group: Option<GroupId>,
        deleted: ChatId,
        new: ChatId,
    ) -> Result<(), Problem> {
        let (workflows, workspaces) = {
            let state = self.state();
            let records = state.records.iter().filter(|((of, _), _)| *of == group);
            let mut workflows: Vec<WorkflowId> = Vec::new();
            let mut workspaces: Vec<Key> = Vec::new();
            for ((_, key), value) in records {
                match key {
                    Key::Workflow(id) => {
                        let workflow = value.read::<Workflow>();
                        if workflow.is_ok_and(|workflow| workflow.proposed_by == deleted) {
                            workflows.push(*id);
                        }
                    }
                    Key::Workspace(_) => {
                        let workspace = value.read::<Workspace>();
                        if workspace.is_ok_and(|it| it.started_by == Some(deleted)) {
                            workspaces.push(key.clone());
                        }
                    }
                    _ => {}
                }
            }

            (workflows, workspaces)
        };
        for id in workflows {
            self.change_workflow(group, id, |workflow| {
                workflow.proposed_by = new;
                Ok(())
            })
            .await?;
        }

        for key in workspaces {
            self.update(group, &key, |workspace: Option<Workspace>| {
                Ok(workspace.map(|workspace| Workspace {
                    started_by: Some(new),
                    ..workspace
                }))
            })
            .await?;
        }

        self.remove(group, &Key::of_chat(deleted)).await
    }

    pub async fn save_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        look: &AssistantLook,
    ) -> Result<(), Problem> {
        if look.name.trim().is_empty() {
            return Err(Problem::other("Enter a name"));
        }

        let now = self.now();
        self.update(group, &Key::Assistant(id), |old: Option<Assistant>| {
            let new_chat = old.as_ref().and_then(|old| old.new_chat);
            Ok(Some(Assistant {
                name: look.name.trim().to_owned(),
                icon: look.icon.clone(),
                colour: look.colour.clone(),
                route: look.route,
                machine: look.machine.clone(),
                created_at: old.map_or(now, |old| old.created_at),
                new_chat,
            }))
        })
        .await
    }

    /// Its chat stays if this machine has no copy of it, because its group is not known.
    pub async fn delete_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
    ) -> Result<(), Problem> {
        loop {
            let place = Key::Assistant(id).address(group);
            let record = self.runtime.read(place.clone()).await?;
            let chat = match &record {
                Some(record) => {
                    let assistant: Assistant = record.value.read().map_err(|_| Problem::Newer)?;
                    assistant.chat(id)
                }
                None => id.first_chat(),
            };
            if self.known_group(chat).await? == Some(group) {
                self.command(Command::DeleteChat { chat }).await?;
            }

            let keys: Vec<Key> = {
                let state = self.state();
                let keys = state.records.iter().map(|((_, key), _)| key);
                let others = keys.filter(|key| {
                    key.is_of_assistant(id, chat) && !matches!(key, Key::Assistant(_))
                });
                others.cloned().collect()
            };
            self.remove(group, &keys).await?;
            let removed = self.write(vec![Change {
                address: place,
                value: None,
                expects: expects(record.as_ref()),
            }]);
            match removed.await {
                Err(problem) if problem.is_change() => {}
                result => return result,
            }
        }
    }

    pub async fn save_secret(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        name: &str,
        secret: &str,
    ) -> Result<(), Problem> {
        check_name(name)?;
        if secret.is_empty() {
            return Err(Problem::other("Enter a value"));
        }

        self.update(group, &Key::Environment(id), |old: Option<Environment>| {
            let mut environment = old.unwrap_or_default();
            environment.insert(name.to_owned(), secret.to_owned());
            Ok(Some(environment))
        })
        .await?;
        let was_wanted = self.is_wanted(group, id, name);
        let key = Key::Secret(id, name.to_owned());
        let saved = Secret::Saved { at: self.now() };
        self.update(group, &key, |_: Option<Secret>| Ok(Some(saved.clone())))
            .await?;
        if was_wanted {
            let text = format!(
                "Mycelium Workspaces: the person saved {name}. It is in your environment now."
            );
            self.tell_assistant(group, id, &text).await?;
        }

        Ok(())
    }

    /// Declines one that the assistant asked for, and keeps an older value of it.
    pub async fn remove_secret(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        name: &str,
    ) -> Result<(), Problem> {
        let key = Key::Secret(id, name.to_owned());
        if self.is_wanted(group, id, name) {
            let environment = self
                .runtime
                .read(Key::Environment(id).address(group))
                .await?;
            let environment = environment.and_then(|record| record.value.read().ok());
            let has_older =
                environment.is_some_and(|environment: Environment| environment.contains_key(name));
            if has_older {
                let saved = Secret::Saved { at: self.now() };
                self.update(group, &key, |_: Option<Secret>| Ok(Some(saved.clone())))
                    .await?;
            } else {
                self.remove(group, &[key]).await?;
            }

            let text = format!("Mycelium Workspaces: the person declined to give you {name}.");
            return self.tell_assistant(group, id, &text).await;
        }

        self.update(group, &Key::Environment(id), |old: Option<Environment>| {
            Ok(old.map(|mut environment| {
                environment.remove(name);
                environment
            }))
        })
        .await?;
        self.remove(group, &[key]).await
    }

    fn is_wanted(&self, group: Option<GroupId>, id: AssistantId, name: &str) -> bool {
        let key = Key::Secret(id, name.to_owned());
        let secret: Option<Secret> = self.state().records.get(group, &key);
        matches!(secret, Some(Secret::Wanted { .. }))
    }

    async fn tell_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        text: &str,
    ) -> Result<(), Problem> {
        let content = json(&value!([{ "type": "text", "text": text }]))?;
        self.write_to_assistant(group, id, PromptId::generate(), content, None)
            .await?;
        Ok(())
    }

    /// The assistant whose chat this is.
    pub fn assistant_of(&self, group: Option<GroupId>, chat: ChatId) -> Option<AssistantId> {
        let state = self.state();
        state.records.iter().find_map(|((of, key), value)| {
            let Key::Assistant(id) = key else {
                return None;
            };
            let assistant: Assistant = value.read().ok()?;
            (*of == group && assistant.chat(*id) == chat).then_some(*id)
        })
    }
}

/// Refuses what cannot be the name of an environment variable of its own.
pub fn check_name(name: &str) -> Result<(), Problem> {
    match secret_name_problem(name) {
        Some(problem) => Err(Problem::other(problem)),
        None => Ok(()),
    }
}

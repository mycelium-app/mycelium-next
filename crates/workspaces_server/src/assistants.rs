//! Assistants, and the one chat that each of them has.

use std::collections::BTreeSet;

use runtime_protocol::{
    app::AgentInputs,
    command::{Command, StartChat},
    id::{ChatId, GroupId, PromptId, Tag},
    log::ChatFolder,
};
use serde_json::json as value;
use workspaces_protocol::{
    ASSISTANT_TAG, TAG,
    message::AssistantLook,
    record::{Assistant, AssistantId, Environment, Key, Secret, secret_name_problem},
};

use crate::{problem::Problem, server::Server, store::json};

impl Server {
    /// The chat of an assistant, which is started if it has none.
    pub async fn chat_of(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        assistant: &Assistant,
    ) -> Result<ChatId, Problem> {
        let chat = id.chat();
        if self.chat(chat).is_some() {
            return Ok(chat);
        }

        self.command(Command::StartChat(StartChat {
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
        }))
        .await?;
        Ok(chat)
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
            Ok(Some(Assistant {
                name: look.name.trim().to_owned(),
                icon: look.icon.clone(),
                colour: look.colour.clone(),
                route: look.route,
                machine: look.machine.clone(),
                created_at: old.map_or(now, |old| old.created_at),
            }))
        })
        .await
    }

    pub async fn delete_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
    ) -> Result<(), Problem> {
        let keys: Vec<Key> = {
            let state = self.state();
            let keys = state.records.iter().map(|((_, key), _)| key);
            keys.filter(|key| key.is_of_assistant(id))
                .cloned()
                .collect()
        };
        let chat = id.chat();
        if self.chat(chat).is_some() {
            self.command(Command::DeleteChat { chat }).await?;
        }

        self.remove(group, &keys).await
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
        self.put(group, &key, &Secret::Saved { at: self.now() })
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
                self.put(group, &key, &Secret::Saved { at: self.now() })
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
        self.write_to_assistant(group, id, PromptId::generate(), content)
            .await?;
        Ok(())
    }

    /// The assistant whose chat this is.
    pub fn assistant_of(&self, group: Option<GroupId>, chat: ChatId) -> Option<AssistantId> {
        let state = self.state();
        state.records.iter().find_map(|((of, key), _)| match key {
            Key::Assistant(id) if *of == group && id.chat() == chat => Some(*id),
            _ => None,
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

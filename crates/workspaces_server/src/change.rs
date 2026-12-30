//! What a person changes in a window.

use runtime_protocol::id::GroupId;
use workspaces_protocol::{
    message::What,
    record::{GoalState, Key, Schedule, Workspace},
};

use crate::{problem::Problem, server::Server};

impl Server {
    pub async fn change(&self, group: Option<GroupId>, what: What) -> Result<(), Problem> {
        match what {
            What::Rename { chat, name } => {
                let name = name.map(|name| name.trim().to_owned());
                let name = name.filter(|name| !name.is_empty());
                self.update(group, &Key::Workspace(chat), |old: Option<Workspace>| {
                    Ok(Some(Workspace {
                        name: name.clone(),
                        ..old.unwrap_or_default()
                    }))
                })
                .await
            }
            What::Seen { chat, at } => {
                self.update(group, &Key::Workspace(chat), |old: Option<Workspace>| {
                    let old = old.unwrap_or_default();
                    let seen_at = old.seen_at.max(Some(at));
                    Ok(Some(Workspace { seen_at, ..old }))
                })
                .await
            }
            What::Forget { chat } => self.remove(group, &Key::of_chat(chat)).await,
            What::SetGoal { chat, text, limits } => self.set_goal(group, chat, text, limits).await,
            What::PauseGoal { chat } => self.set_goal_state(group, chat, GoalState::Paused).await,
            What::ResumeGoal { chat } => self.set_goal_state(group, chat, GoalState::Active).await,
            What::RemoveGoal { chat } => self.remove(group, &[Key::Goal(chat)]).await,
            What::DismissFlag { chat } => self.remove(group, &[Key::Flag(chat)]).await,
            What::SaveAssistant { assistant, look } => {
                self.save_assistant(group, assistant, &look).await
            }
            What::SaveInstructions { assistant, text } => {
                self.put(group, &Key::Instructions(assistant), &text).await
            }
            What::DeleteAssistant { assistant } => self.delete_assistant(group, assistant).await,
            What::SaveSchedule {
                assistant,
                schedule,
                to,
            } => {
                if to.message.trim().is_empty() {
                    return Err(Problem::other("Enter the message to send"));
                }

                let key = Key::Schedule(assistant, schedule);
                self.update(group, &key, |_: Option<Schedule>| Ok(Some(to.clone())))
                    .await
            }
            What::DeleteSchedule {
                assistant,
                schedule,
            } => {
                self.remove(group, &[Key::Schedule(assistant, schedule)])
                    .await
            }
            What::SaveSecret {
                assistant,
                name,
                value,
            } => self.save_secret(group, assistant, &name, &value.0).await,
            What::RemoveSecret { assistant, name } => {
                self.remove_secret(group, assistant, &name).await
            }
            What::StartWorkflow { workflow } => self.start_workflow(group, workflow).await,
            What::DeclineWorkflow { workflow } => self.decline_workflow(group, workflow).await,
            What::ApproveStep { workflow, step } => self.approve_step(group, workflow, &step).await,
            What::ForgetArtefactsSignIn { machine } => {
                self.remove(group, &[Key::Artefacts(machine)]).await
            }
        }
    }
}

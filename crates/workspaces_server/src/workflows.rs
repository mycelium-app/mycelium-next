//! Runs the steps of workflows on the machine of the chat that proposed them.

use std::{collections::BTreeSet, path::Path};

use runtime_client::app::folder::Place;
use runtime_protocol::{
    command::{ChatSummary, Command, StartChat},
    id::{ChatId, GroupId, PromptId, Tag, Timestamp},
    log::{AgentChoice, ChatFolder, Status, TurnEnded, TurnOutcome},
};
use workspaces_protocol::{
    TAG,
    message::StartWorkspace,
    record::{Key, Step, StepState, Work, Workflow, WorkflowId, WorkflowState, Workspace},
};

use crate::{
    answers::Talk,
    problem::Problem,
    server::{LONGEST_WAIT, Server, wait},
    window::{folder_of, has_own_folder},
};

/// How much of one step's answer goes to the steps after it.
const LONGEST_ANSWER: usize = 30_000;

struct Running {
    group: Option<GroupId>,
    id: WorkflowId,
    workflow: Workflow,
    proposed_by: ChatSummary,
}

impl Server {
    /// Never ends.
    pub async fn run_workflows(&self) {
        loop {
            wait(&self.wake.workflows, LONGEST_WAIT).await;
            for running in self.workflows_here() {
                let done = self.go_on(&running).await;
                if let Err(problem) = done
                    && !problem.is_race()
                {
                    eprintln!("The workflow {} did not go on: {problem}", running.id);
                }
            }
        }
    }

    fn workflows_here(&self) -> Vec<Running> {
        let state = self.state();
        if !state.is_read {
            return Vec::new();
        }

        let workflows = state.records.iter().filter_map(|((group, key), value)| {
            let Key::Workflow(id) = key else {
                return None;
            };
            let workflow: Workflow = value.read().ok()?;
            let proposed_by = state.chats.get(&workflow.proposed_by)?;
            let is_here = proposed_by.machine == state.machine && proposed_by.group == *group;
            (is_here && workflow.state == WorkflowState::Running).then(|| Running {
                group: *group,
                id: *id,
                proposed_by: proposed_by.clone(),
                workflow,
            })
        });
        workflows.collect()
    }

    /// Waits while this machine may not run agents of the group, until the chat that
    /// proposed the workflow has moved to one that may.
    async fn go_on(&self, running: &Running) -> Result<(), Problem> {
        if !self.runtime.may_run(running.group).await? {
            return Ok(());
        }

        let steps = &running.workflow.steps;
        for step in steps {
            if let StepState::Running {
                chat: Some(chat),
                since,
            } = step.state
            {
                self.look_after(running, step, chat, since).await?;
            }
        }

        let ready = running.workflow.ready();
        if !ready.is_empty() {
            let now = self.now();
            return self
                .change_workflow(running.group, running.id, |workflow| {
                    for index in workflow.ready() {
                        let step = &mut workflow.steps[index];
                        let is_agent = matches!(step.work, Work::Agent { .. });
                        step.state = StepState::Running {
                            chat: is_agent.then(ChatId::generate),
                            since: now,
                        };
                    }

                    Ok(())
                })
                .await;
        }

        let is_done = |step: &Step| matches!(step.state, StepState::Done { .. });
        if !steps.iter().all(is_done) {
            return Ok(());
        }

        self.change_workflow(running.group, running.id, |workflow| {
            workflow.state = WorkflowState::Done;
            Ok(())
        })
        .await?;
        self.tell_proposer(running).await
    }

    /// Starts the agent of a step if it is missing, and notes how it ended.
    async fn look_after(
        &self,
        running: &Running,
        step: &Step,
        chat: ChatId,
        since: Timestamp,
    ) -> Result<(), Problem> {
        if self.state().gone.contains(&chat) {
            let reason = "Its chat was deleted".to_owned();
            return self.end_step(running, step, failed(chat, reason)).await;
        }

        let Some(summary) = self.chat(chat) else {
            let started = self.start_step(running, step, chat).await;
            return match started {
                Err(problem) if problem.is_final() => {
                    self.end_step(running, step, failed(chat, problem.to_string()))
                        .await
                }
                result => result,
            };
        };

        if summary.status == Status::Failed {
            let reason = "Its agent stopped with an error".to_owned();
            return self.end_step(running, step, failed(chat, reason)).await;
        }

        let look = |talk: &Talk| talk.last_turn().cloned();
        let Some(turn) = self.read_talk(chat, look).await? else {
            if summary.status == Status::Idle {
                self.send_step(running, step, chat).await?;
            }

            return Ok(());
        };
        let state = match problem_of(&turn) {
            Some(reason) => failed(chat, reason),
            None => StepState::Done {
                chat: Some(chat),
                took_ms: self.now().0.saturating_sub(since.0),
            },
        };
        self.end_step(running, step, state).await
    }

    async fn start_step(
        &self,
        running: &Running,
        step: &Step,
        chat: ChatId,
    ) -> Result<(), Problem> {
        let Work::Agent {
            folder, harness, ..
        } = &step.work
        else {
            return Ok(());
        };
        let folder = match folder {
            Some(_) if has_own_folder(&running.proposed_by) => {
                return Err(Problem::OnlyOwnFolders);
            }
            None if has_own_folder(&running.proposed_by) => None,
            named => {
                let own = folder_of(&running.proposed_by).ok_or(Problem::NoFolder)?;
                let folder = match named {
                    Some(folder) => Place::find(&own, folder)?.whole_path(),
                    None => own,
                };
                Some(folder.to_string_lossy().into_owned())
            }
        };
        let agent = harness.clone().map(|harness| AgentChoice {
            harness,
            model: None,
        });
        let start = StartWorkspace {
            chat,
            group: running.group,
            by: running.workflow.proposed_by,
            folder,
            name: Some(step.title.clone()),
            message: String::new(),
        };
        self.start_chat(start, agent).await?;
        self.send_step(running, step, chat).await
    }

    async fn send_step(&self, running: &Running, step: &Step, chat: ChatId) -> Result<(), Problem> {
        let Work::Agent { prompt, .. } = &step.work else {
            return Ok(());
        };
        let mut text = prompt.clone();
        for other in &running.workflow.steps {
            let stands_for = format!("{{{{{}}}}}", other.key);
            if let StepState::Done {
                chat: Some(chat), ..
            } = other.state
                && prompt.contains(&stands_for)
            {
                let answer = self.answer_of(chat).await?;
                text = text.replace(&stands_for, &answer);
            }
        }

        let text = format!(
            "Mycelium Workspaces: this is the step \"{}\" of the workflow \"{}\". Your last \
             message is its result.\n\n{text}",
            step.title, running.workflow.title
        );
        self.send_text(chat, only_prompt_of(chat)?, &text).await
    }

    async fn answer_of(&self, chat: ChatId) -> Result<String, Problem> {
        self.read_talk(chat, |talk| shorten(talk.answer(), LONGEST_ANSWER))
            .await
    }

    async fn end_step(
        &self,
        running: &Running,
        step: &Step,
        state: StepState,
    ) -> Result<(), Problem> {
        self.change_workflow(running.group, running.id, |workflow| {
            let has_failed = matches!(state, StepState::Failed { .. });
            let mut steps = workflow.steps.iter_mut();
            let same = steps.find(|other| other.key == step.key && other.state == step.state);
            same.ok_or(Problem::Contested)?.state = state.clone();
            if has_failed {
                workflow.state = WorkflowState::Failed;
            }

            Ok(())
        })
        .await?;
        let has_failed = matches!(state, StepState::Failed { .. });
        if has_failed {
            self.tell_proposer(running).await?;
        }

        Ok(())
    }

    async fn tell_proposer(&self, running: &Running) -> Result<(), Problem> {
        let text = format!(
            "Mycelium Workspaces: the workflow \"{}\" has ended. Read it with \
             `workspaces_read_workflow` and the ID {}.",
            running.workflow.title, running.id
        );
        let chat = running.workflow.proposed_by;
        self.send_text(chat, PromptId::generate(), &text).await
    }

    pub async fn change_workflow(
        &self,
        group: Option<GroupId>,
        id: WorkflowId,
        change: impl Fn(&mut Workflow) -> Result<(), Problem>,
    ) -> Result<(), Problem> {
        self.update(group, &Key::Workflow(id), |workflow: Option<Workflow>| {
            let mut workflow = workflow.ok_or(Problem::Gone)?;
            change(&mut workflow)?;
            Ok(Some(workflow))
        })
        .await
    }

    pub async fn start_workflow(
        &self,
        group: Option<GroupId>,
        id: WorkflowId,
    ) -> Result<(), Problem> {
        self.change_workflow(group, id, |workflow| {
            if workflow.state == WorkflowState::Proposed {
                workflow.state = WorkflowState::Running;
            }

            Ok(())
        })
        .await
    }

    pub async fn decline_workflow(
        &self,
        group: Option<GroupId>,
        id: WorkflowId,
    ) -> Result<(), Problem> {
        self.change_workflow(group, id, |workflow| {
            for step in workflow.steps.iter_mut().filter(|step| step.is_asking()) {
                step.state = StepState::Declined;
            }

            workflow.state = WorkflowState::Declined;
            Ok(())
        })
        .await
    }

    pub async fn approve_step(
        &self,
        group: Option<GroupId>,
        id: WorkflowId,
        key: &str,
    ) -> Result<(), Problem> {
        let now = self.now();
        self.change_workflow(group, id, |workflow| {
            let mut steps = workflow.steps.iter_mut();
            let step = steps.find(|step| step.key == key).ok_or(Problem::Gone)?;
            if let StepState::Running { chat: None, since } = step.state {
                step.state = StepState::Done {
                    chat: None,
                    took_ms: now.0.saturating_sub(since.0),
                };
            }

            Ok(())
        })
        .await
    }

    /// Starts a chat on this machine and gives it its first message.
    pub async fn start_workspace(&self, mut start: StartWorkspace) -> Result<(), Problem> {
        if let Some(folder) = &start.folder {
            start.folder = Some(self.shared_folder(start.group, folder)?);
        }

        let (chat, text) = (start.chat, start.message.clone());
        self.start_chat(start, None).await?;
        self.send_text(chat, only_prompt_of(chat)?, &text).await
    }

    /// The real folder, if a workspace of the group works in it or around it. An
    /// agent named it, and may have put a link there.
    fn shared_folder(&self, group: Option<GroupId>, folder: &str) -> Result<String, Problem> {
        let folder = Path::new(folder).canonicalize().map_err(Problem::File)?;
        let state = self.state();
        let is_shared = state
            .chats
            .values()
            .filter(|chat| chat.group == group && chat.machine == state.machine)
            .filter_map(|chat| folder_of(chat)?.canonicalize().ok())
            .any(|around| folder.starts_with(around));
        if !is_shared {
            return Err(Problem::Outside);
        }

        Ok(folder.to_string_lossy().into_owned())
    }

    async fn start_chat(
        &self,
        start: StartWorkspace,
        agent: Option<AgentChoice>,
    ) -> Result<(), Problem> {
        self.command(Command::StartChat(StartChat {
            chat: start.chat,
            group: start.group,
            folder: start
                .folder
                .map_or(ChatFolder::Throwaway, ChatFolder::Chosen),
            tags: BTreeSet::from([Tag::new(TAG)]),
            route: None,
            agent,
            limits: Default::default(),
            place: Default::default(),
            inputs: Default::default(),
            repository: None,
        }))
        .await?;
        let key = Key::Workspace(start.chat);
        self.update(start.group, &key, |old: Option<Workspace>| {
            Ok(Some(Workspace {
                name: start.name.clone(),
                started_by: Some(start.by),
                ..old.unwrap_or_default()
            }))
        })
        .await
    }
}

/// The same each time, so that a repeat does not send a second one.
fn only_prompt_of(chat: ChatId) -> Result<PromptId, Problem> {
    let prompt = chat.to_string().parse();
    prompt.map_err(|_| Problem::other("The ID of the chat is not a UUID"))
}

fn failed(chat: ChatId, reason: String) -> StepState {
    StepState::Failed {
        chat: Some(chat),
        reason,
    }
}

fn problem_of(turn: &TurnEnded) -> Option<String> {
    match &turn.outcome {
        TurnOutcome::Finished => None,
        TurnOutcome::Stopped => Some("A person stopped it".to_owned()),
        TurnOutcome::OutOfUsage { .. } => Some("The account has no usage left".to_owned()),
        TurnOutcome::CutShort { reason } => Some(reason.clone()),
        TurnOutcome::Failed { message } => Some(message.clone()),
    }
}

pub fn shorten(text: &str, longest: usize) -> String {
    if text.len() <= longest {
        return text.to_owned();
    }

    let start = text.floor_char_boundary(longest);
    format!("{}\n[The rest is left out]", &text[..start])
}

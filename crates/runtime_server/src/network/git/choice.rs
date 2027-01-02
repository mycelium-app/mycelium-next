//! Which tool a request of Git uses, where several have the same address. A control plane
//! node finds out with the logins, and remembers it.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{MutexGuard as StdMutexGuard, PoisonError},
};

use runtime_protocol::{
    git::GitTools,
    id::{GitToolId, GroupId, MachineId},
    mcp::Secret,
};
use runtime_proxy::messages::git::{Direction, Request, TryLogin};
use serde::{Deserialize, Serialize};

use super::{CHOOSE_GIT_TOOL, GitRequest, login_of, may_speak_for, names_in, targets, tools_in};
use crate::{
    git_questions::GitUse,
    network::{Answer, Facts, Network, Place},
};

/// Asks for the tool that a request is to use, before its rules are applied.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GitChoice {
    pub request: GitRequest,
    pub repository: String,
    pub wanted: Request,
    /// The tool that the chat's repository was chosen from, which comes before the others.
    pub first: Option<GitToolId>,
}

pub enum GitTries {
    Known(GitToolId),
    /// The first that the Git server accepts is the one.
    InOrder(Wanted, Vec<GitTry>),
}

pub struct GitTry {
    pub tool: GitToolId,
    pub name: String,
    pub asked: TryLogin,
}

/// What one choice is for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wanted {
    /// Counts up whenever tools, tokens or rules change.
    made_with: u64,
    first: Option<GitToolId>,
    used: Used,
}

/// What a login was used for.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Used {
    pub group: Option<GroupId>,
    /// Of the repository.
    pub address: String,
    pub direction: Direction,
}

#[derive(Default)]
pub(in crate::network) struct Choices {
    number: u64,
    tools: GitTools,
    tokens: BTreeMap<GitToolId, Secret>,
    made: BTreeMap<Wanted, Made>,
}

#[derive(Default)]
struct Made {
    chosen: Option<GitToolId>,
    /// Those that the server refused after it had accepted them. They come last.
    refused: BTreeSet<GitToolId>,
}

impl Choices {
    /// Forgets everything if something changed since.
    fn keep_up_with(&mut self, facts: &Facts) {
        let tools = tools_in(facts);
        let logins = tools.0.iter().filter_map(|(id, tool)| {
            let login = login_of(facts, *id, tool)?;
            Some((*id, login.token))
        });
        let tokens = logins.collect();
        if self.tools != tools || self.tokens != tokens {
            *self = Self {
                number: self.number + 1,
                tools,
                tokens,
                made: BTreeMap::new(),
            };
        }
    }

    fn keep(&mut self, wanted: Wanted, tool: GitToolId) {
        if wanted.made_with != self.number {
            return;
        }

        let made = self.made.entry(wanted).or_default();
        made.chosen = Some(tool);
        made.refused.remove(&tool);
    }

    fn refuse(&mut self, used: &Used, tool: GitToolId) {
        for (wanted, made) in &mut self.made {
            if wanted.used == *used && made.chosen == Some(tool) {
                made.chosen = None;
                made.refused.insert(tool);
            }
        }
    }
}

impl Network {
    /// Has a control plane node choose. The inner answer is that no tool can be used, or that
    /// the Git server does not say.
    pub async fn ask_for_git_tool(&self, choice: &GitChoice) -> Answer<Answer<GitToolId>> {
        let place = self.place()?;
        place.ask_control_plane(CHOOSE_GIT_TOOL, choice).await
    }

    /// What this control plane node has to try for a request that `machine` made for a chat.
    /// A tool that the group may not use for it is never among them.
    pub fn git_tries(&self, machine: &MachineId, choice: &GitChoice) -> Answer<GitTries> {
        let place = self.place()?;
        let facts = place.facts()?;
        let group = may_speak_for(&facts, machine, choice.request.chat, choice.request.term)?;
        let tools = tools_in(&facts);
        let wanted = GitUse::of(&choice.wanted);
        let targets = targets(&tools, &names_in(&facts), group, &choice.repository)?;
        let first_at_address = targets[0].tool;
        let usable: Vec<_> = targets.into_iter().filter(|it| it.may(&wanted)).collect();
        let untried = usable.first().map_or(first_at_address, |it| it.tool);
        let direction = wanted.direction();
        let tries = usable.into_iter().filter_map(|target| {
            let tool = tools.0.get(&target.tool)?;
            Some(GitTry {
                tool: target.tool,
                name: target.called,
                asked: TryLogin {
                    login: login_of(&facts, target.tool, tool)?,
                    repository: target.repository,
                    direction,
                },
            })
        });
        let mut tries: Vec<_> = tries.collect();
        let used = match tries.as_slice() {
            [] => return Ok(GitTries::Known(untried)),
            [only] => return Ok(GitTries::Known(only.tool)),
            _ => Used {
                group,
                address: choice.repository.clone(),
                direction,
            },
        };

        let choices = place.git_choices(&facts);
        let wanted = Wanted {
            made_with: choices.number,
            first: choice.first,
            used,
        };
        let made = choices.made.get(&wanted);
        let known = made.and_then(|made| made.chosen);
        if let Some(known) = known.filter(|known| tries.iter().any(|it| it.tool == *known)) {
            return Ok(GitTries::Known(known));
        }

        let is_refused = |tool: GitToolId| made.is_some_and(|made| made.refused.contains(&tool));
        tries.sort_by_cached_key(|it| {
            let is_later = Some(it.tool) != choice.first;
            (is_refused(it.tool), is_later, it.name.clone(), it.tool)
        });
        Ok(GitTries::InOrder(wanted, tries))
    }

    /// The Git server accepted the login of this tool.
    pub fn keep_git_choice(&self, wanted: Wanted, tool: GitToolId) -> Answer<()> {
        let place = self.place()?;
        let facts = place.facts()?;
        place.git_choices(&facts).keep(wanted, tool);
        Ok(())
    }
}

impl Place {
    fn git_choices(&self, facts: &Facts) -> StdMutexGuard<'_, Choices> {
        let choices = self.git_choices.lock();
        let mut choices = choices.unwrap_or_else(PoisonError::into_inner);
        choices.keep_up_with(facts);
        choices
    }

    /// The Git server refused what it had accepted, so another tool comes first next time.
    pub(super) fn refuse_git_choice(&self, used: &Used, tool: GitToolId) -> Answer<()> {
        let facts = self.facts()?;
        self.git_choices(&facts).refuse(used, tool);
        Ok(())
    }
}

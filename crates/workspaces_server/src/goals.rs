//! Keeps an agent working until its goal is met.

use std::cmp::Reverse;

use runtime_protocol::{
    command::{ChatSummary, Command, Reply},
    id::{AccountId, ChatId, GroupId, PromptId, Timestamp},
    log::{Status, TurnOutcome},
    settings::Percent,
    usage::UsageWindow,
};
use workspaces_protocol::record::{Goal, GoalLimits, GoalState, Key};

use crate::{
    answers::{EndedTurn, Talk},
    problem::Problem,
    server::{LONGEST_WAIT, Server, wait},
};

const DAY_MS: u64 = 24 * 60 * 60 * 1_000;

impl Server {
    /// Looks after the goals of the chats that work on this machine. Never ends.
    pub async fn tend_goals(&self) {
        loop {
            wait(&self.wake.goals, LONGEST_WAIT).await;
            for (group, chat, goal) in self.goals_here() {
                let tended = self.tend_goal(group, &chat, &goal).await;
                if let Err(problem) = tended
                    && !problem.is_race()
                {
                    eprintln!("The goal of {} was not continued: {problem}", chat.chat);
                }
            }
        }
    }

    fn goals_here(&self) -> Vec<(Option<GroupId>, ChatSummary, Goal)> {
        let state = self.state();
        if !state.is_read {
            return Vec::new();
        }

        let goals = state.records.iter().filter_map(|((group, key), value)| {
            let Key::Goal(chat) = key else {
                return None;
            };
            let chat = state.chats.get(chat)?;
            let is_here = chat.machine == state.machine && chat.group == *group;
            let goal: Goal = value.read().ok()?;
            let is_open = goal.state == GoalState::Active || goal.working_since.is_some();
            (is_here && is_open).then(|| (*group, chat.clone(), goal))
        });
        goals.collect()
    }

    async fn tend_goal(
        &self,
        group: Option<GroupId>,
        chat: &ChatSummary,
        goal: &Goal,
    ) -> Result<(), Problem> {
        let key = Key::Goal(chat.chat);
        let Some(since) = goal.working_since else {
            return match chat.status {
                Status::Idle => self.continue_goal(group, chat, goal).await,
                Status::Working | Status::Waiting => {
                    let now = self.now();
                    self.change_goal(group, &key, goal, |goal| goal.working_since = Some(now))
                        .await
                }
                _ => Ok(()),
            };
        };

        let look = |talk: &Talk| talk.turn_for(goal.prompt, since).cloned();
        if let Some(turn) = self.read_talk(chat.chat, look).await? {
            return self
                .change_goal(group, &key, goal, |goal| end_turn(goal, since, &turn))
                .await;
        }

        if chat.status != Status::Idle {
            return Ok(());
        }

        match goal.prompt {
            Some(prompt) if goal.state == GoalState::Active => {
                self.nudge(group, chat.chat, goal, prompt).await
            }
            _ => {
                let at = chat.last_active;
                self.change_goal(group, &key, goal, |goal| {
                    goal.worked_ms += at.0.saturating_sub(since.0);
                    goal.working_since = None;
                    goal.prompt = None;
                })
                .await
            }
        }
    }

    async fn continue_goal(
        &self,
        group: Option<GroupId>,
        chat: &ChatSummary,
        goal: &Goal,
    ) -> Result<(), Problem> {
        let key = Key::Goal(chat.chat);
        let mut checked = goal.clone();
        if let Some(limit) = self.limit_reached(chat.chat, &mut checked).await? {
            return self
                .change_goal(group, &key, goal, |goal| {
                    note_unknown_windows(goal, &checked);
                    goal.state = GoalState::LimitReached(limit.clone());
                })
                .await;
        }

        let prompt = PromptId::generate();
        let now = self.now();
        self.change_goal(group, &key, goal, |goal| {
            note_unknown_windows(goal, &checked);
            goal.working_since = Some(now);
            goal.prompt = Some(prompt);
            goal.turns += 1;
        })
        .await?;
        let mut goal = goal.clone();
        goal.turns += 1;
        self.nudge(group, chat.chat, &goal, prompt).await
    }

    async fn nudge(
        &self,
        group: Option<GroupId>,
        chat: ChatId,
        goal: &Goal,
        prompt: PromptId,
    ) -> Result<(), Problem> {
        let sent = self.send_text(chat, prompt, &message(goal)).await;
        let reason = match sent {
            Err(problem) if problem.is_final() => problem.to_string(),
            other => return other,
        };
        self.update(group, &Key::Goal(chat), |goal: Option<Goal>| {
            Ok(goal.map(|mut goal| {
                if goal.prompt == Some(prompt) {
                    goal.working_since = None;
                    goal.state = GoalState::Blocked(reason.clone());
                }

                goal
            }))
        })
        .await
    }

    /// Does nothing if the goal is no longer the one that was looked at.
    async fn change_goal(
        &self,
        group: Option<GroupId>,
        key: &Key,
        seen: &Goal,
        change: impl Fn(&mut Goal),
    ) -> Result<(), Problem> {
        self.update(group, key, |goal: Option<Goal>| {
            let mut goal = goal.ok_or(Problem::Gone)?;
            if goal != *seen {
                return Err(Problem::Contested);
            }

            change(&mut goal);
            Ok(Some(goal))
        })
        .await
    }

    /// Also notes in `goal` which of its window limits cannot be checked, unless the
    /// time or the tokens are used up.
    async fn limit_reached(
        &self,
        chat: ChatId,
        goal: &mut Goal,
    ) -> Result<Option<String>, Problem> {
        let limits = &goal.limits;
        if limits.time_ms.is_some_and(|most| goal.worked_ms >= most) {
            return Ok(Some("The time for this goal is used up".to_owned()));
        }

        let used = goal.tokens.unwrap_or(0);
        if limits.tokens.is_some_and(|most| used >= most) {
            return Ok(Some("The tokens for this goal are used up".to_owned()));
        }

        let has_window_limit = limits.short_window.is_some() || limits.weekly_window.is_some();
        let account = if has_window_limit {
            self.read_talk(chat, |talk| talk.account()).await?
        } else {
            None
        };
        let windows = match account {
            Some(account) => self.usage(account).await?,
            None => Vec::new(),
        };
        Ok(window_reached(goal, &windows))
    }

    async fn usage(&self, account: AccountId) -> Result<Vec<UsageWindow>, Problem> {
        let Reply::Accounts(accounts) = self.command(Command::ListAccounts).await? else {
            return Ok(Vec::new());
        };
        let mut accounts = accounts.into_iter();
        let status = accounts.find(|status| status.account == account);
        Ok(status.map(|status| status.usage).unwrap_or_default())
    }

    pub async fn set_goal(
        &self,
        group: Option<GroupId>,
        chat: ChatId,
        text: String,
        limits: GoalLimits,
    ) -> Result<(), Problem> {
        if text.trim().is_empty() {
            return Err(Problem::other("Enter a goal"));
        }

        self.update(group, &Key::Goal(chat), |old: Option<Goal>| {
            let mut goal = old.unwrap_or(Goal {
                text: String::new(),
                limits: GoalLimits::default(),
                state: GoalState::Active,
                worked_ms: 0,
                working_since: None,
                prompt: None,
                tokens: None,
                has_unknown_tokens: false,
                has_unknown_short_window: false,
                has_unknown_weekly_window: false,
                turns: 0,
            });
            goal.text.clone_from(&text);
            goal.limits = limits.clone();
            goal.state = GoalState::Active;
            Ok(Some(goal))
        })
        .await
    }

    pub async fn set_goal_state(
        &self,
        group: Option<GroupId>,
        chat: ChatId,
        state: GoalState,
    ) -> Result<(), Problem> {
        self.update(group, &Key::Goal(chat), |goal: Option<Goal>| {
            let mut goal = goal.ok_or(Problem::Gone)?;
            goal.state = state.clone();
            Ok(Some(goal))
        })
        .await
    }
}

fn end_turn(goal: &mut Goal, since: Timestamp, turn: &EndedTurn) {
    goal.worked_ms += turn.at.0.saturating_sub(since.0);
    goal.working_since = None;
    goal.prompt = None;
    match turn.end.tokens {
        Some(tokens) => *goal.tokens.get_or_insert(0) += tokens,
        None => goal.has_unknown_tokens = true,
    }

    if goal.state != GoalState::Active {
        return;
    }

    goal.state = match &turn.end.outcome {
        TurnOutcome::Finished | TurnOutcome::OutOfUsage { .. } => GoalState::Active,
        TurnOutcome::Stopped => GoalState::Paused,
        TurnOutcome::CutShort { reason } => GoalState::Blocked(reason.clone()),
        TurnOutcome::Failed { message } => GoalState::Blocked(message.clone()),
    };
}

fn note_unknown_windows(goal: &mut Goal, checked: &Goal) {
    goal.has_unknown_short_window = checked.has_unknown_short_window;
    goal.has_unknown_weekly_window = checked.has_unknown_weekly_window;
}

/// The longest window up to a day is the short one, and the longest above that the
/// weekly one.
fn window_reached(goal: &mut Goal, windows: &[UsageWindow]) -> Option<String> {
    let mut windows: Vec<(&UsageWindow, u64)> = windows
        .iter()
        .filter_map(|window| Some((window, window.length_ms?)))
        .collect();
    windows.sort_by_key(|(window, length)| (window.model.is_some(), Reverse(*length)));
    let short = windows.iter().find(|(_, length)| *length <= DAY_MS);
    let weekly = windows.iter().find(|(_, length)| *length > DAY_MS);
    let limits = &goal.limits;
    goal.has_unknown_short_window = limits.short_window.is_some() && short.is_none();
    goal.has_unknown_weekly_window = limits.weekly_window.is_some() && weekly.is_none();
    let is_over = |window: Option<&(&UsageWindow, u64)>, most: Option<u8>| {
        window
            .zip(most)
            .is_some_and(|((window, _), most)| window.used >= Percent::whole(most.into()))
    };
    if is_over(short, limits.short_window) {
        return Some("The account reached the 5-hour limit of this goal".to_owned());
    }

    is_over(weekly, limits.weekly_window)
        .then(|| "The account reached the weekly limit of this goal".to_owned())
}

fn message(goal: &Goal) -> String {
    let text = &goal.text;
    if goal.turns <= 1 {
        return format!(
            "Mycelium Workspaces: a person set a goal for this chat. Work on it until it is \
             met.\n\n{text}\n\nCall `workspaces_report_goal` when it is met, or when you cannot go \
             on without the person. Until then you get another message after each turn."
        );
    }

    format!(
        "Mycelium Workspaces: the goal of this chat is not reported as met. Go on with \
         it.\n\n{text}\n\nCall `workspaces_report_goal` when it is met, or when you cannot go on \
         without the person."
    )
}

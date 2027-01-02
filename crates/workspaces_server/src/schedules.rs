//! Sends the messages of schedules when they are due, each from one machine.

use std::time::Duration;

use jiff::{Timestamp as Instant, civil::Weekday, tz::TimeZone};
use runtime_protocol::{
    app::Change,
    command::{Command, ErrorReason, Reply},
    id::{ChatId, GroupId, MachineId, PromptId, Timestamp},
    raw::RawJson,
};
use workspaces_protocol::{
    message,
    record::{Assistant, AssistantId, Key, Repeats, Run, Schedule, ScheduleId},
};

use crate::{
    problem::Problem,
    server::{LONGEST_WAIT, Server, wait},
    store::{expects, json, json_over},
};

const MINUTE_MS: u64 = 60_000;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;
/// A run that no machine could do is still done this much later.
const LATEST_MS: u64 = HOUR_MS;
/// After this, another machine takes over from one that stopped.
const CLAIM_MS: u64 = 2 * MINUTE_MS;
const KEEP_RUNS_MS: u64 = 2 * DAY_MS;

struct Due {
    group: Option<GroupId>,
    assistant: AssistantId,
    schedule: ScheduleId,
    message: String,
    is_last: bool,
    /// Whether the chat of the assistant has to be started first.
    needs_chat: bool,
    at: Timestamp,
}

impl Server {
    /// Never ends.
    pub async fn keep_schedules(&self) {
        loop {
            let now = self.now();
            for due in self.due_runs(now) {
                let done = self.run_schedule(&due, now).await;
                if let Err(problem) = done
                    && !problem.is_race()
                {
                    eprintln!("The schedule {} did not run: {problem}", due.schedule);
                }
            }

            wait(&self.wake.schedules, self.until_next_run(now)).await;
        }
    }

    fn due_runs(&self, now: Timestamp) -> Vec<Due> {
        let state = self.state();
        let Some(machine) = state.machine.clone().filter(|_| state.is_read) else {
            return Vec::new();
        };
        let records = state.records.iter().filter_map(|((group, key), value)| {
            let Key::Schedule(assistant, id) = key else {
                return None;
            };
            let schedule: Schedule = value.read().ok()?;
            let since = schedule.since.0.max(now.0.saturating_sub(LATEST_MS));
            let at = latest_run(&schedule, Timestamp(since), now)?;
            let run: Option<Run> = state.records.get(*group, &Key::Run(*id, at));
            if run.is_some_and(|run| !can_claim(&run, &machine, now)) {
                return None;
            }

            let owner: Assistant = state.records.get(*group, &Key::Assistant(*assistant))?;
            let is_new = !state.chats.contains_key(&owner.chat(*assistant));
            let is_for_another = is_new && owner.machine.is_some_and(|other| other != machine);
            (!is_for_another).then(|| Due {
                group: *group,
                assistant: *assistant,
                schedule: *id,
                message: schedule.message.clone(),
                is_last: matches!(schedule.repeats, Repeats::Once(_)),
                needs_chat: is_new,
                at,
            })
        });
        records.collect()
    }

    fn until_next_run(&self, now: Timestamp) -> Duration {
        let state = self.state();
        let next = state.records.iter().filter_map(|((_, key), value)| {
            if !matches!(key, Key::Schedule(..)) {
                return None;
            }

            next_run(&value.read().ok()?, now)
        });
        let left = next.min().map(|next| next.0.saturating_sub(now.0));
        left.map_or(LONGEST_WAIT, |left| {
            Duration::from_millis(left).min(LONGEST_WAIT)
        })
    }

    async fn run_schedule(&self, due: &Due, now: Timestamp) -> Result<(), Problem> {
        if due.needs_chat && !self.runtime.may_run(due.group).await? {
            return Ok(());
        }

        let key = Key::Run(due.schedule, due.at);
        let run = self.claim(due, &key, now).await?;
        let text = format!(
            "Mycelium Workspaces: this message comes from a schedule, not from a person who is \
             here now.\n\n{}",
            due.message
        );
        let content = json(&serde_json::json!([{ "type": "text", "text": text }]))?;
        self.write_to_assistant(due.group, due.assistant, run.prompt, content, None)
            .await?;
        self.update(due.group, &key, |run: Option<Run>| {
            Ok(run.map(|run| Run {
                is_done: true,
                ..run
            }))
        })
        .await?;
        self.clean_up(due, now).await
    }

    async fn claim(&self, due: &Due, key: &Key, now: Timestamp) -> Result<Run, Problem> {
        let machine = self.state().machine.clone().ok_or(Problem::NotAllowed)?;
        let record = self.runtime.read(key.address(due.group)).await?;
        let before: Option<Run> = match &record {
            Some(record) => Some(record.value.read().map_err(|_| Problem::Newer)?),
            None => None,
        };
        if before
            .as_ref()
            .is_some_and(|run| !can_claim(run, &machine, now))
        {
            return Err(Problem::Contested);
        }

        let run = Run {
            machine,
            until: Timestamp(now.0 + CLAIM_MS),
            prompt: before.map_or_else(PromptId::generate, |run| run.prompt),
            is_done: false,
        };
        self.write(vec![Change {
            address: key.address(due.group),
            value: Some(json_over(record.as_ref(), &run)?),
            expects: expects(record.as_ref()),
        }])
        .await?;
        Ok(run)
    }

    async fn clean_up(&self, due: &Due, now: Timestamp) -> Result<(), Problem> {
        let oldest = now.0.saturating_sub(KEEP_RUNS_MS);
        let mut keys: Vec<Key> = {
            let state = self.state();
            let keys = state.records.iter().map(|((_, key), _)| key);
            keys.filter(|key| {
                matches!(key, Key::Run(schedule, at) if *schedule == due.schedule && at.0 < oldest)
            })
            .cloned()
            .collect()
        };
        if due.is_last {
            keys.push(Key::Schedule(due.assistant, due.schedule));
        }

        self.remove(due.group, &keys).await
    }

    /// Starts the chat of an assistant on the machine it works on. A repeat does
    /// not start a second one. `phone` is the one that asks for it, if one does.
    pub async fn start_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        phone: Option<&MachineId>,
    ) -> Result<ChatId, Problem> {
        let assistant: Assistant = self.read_record(group, &Key::Assistant(id)).await?;
        let Some(machine) = self.other_home(group, id, &assistant).await? else {
            return self.chat_of(group, id, &assistant).await;
        };
        let request = message::Request::StartAssistant {
            group,
            assistant: id,
        };
        started(Box::pin(self.ask_machine(machine, request, phone)).await?)
    }

    /// The machine that has to start the chat of the assistant, if it is not this one.
    /// One that no machine was chosen for starts on any that runs agents of the group.
    async fn other_home(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        assistant: &Assistant,
    ) -> Result<Option<MachineId>, Problem> {
        if self.chat(assistant.chat(id)).is_some() {
            return Ok(None);
        }

        if let Some(machine) = assistant.machine.clone() {
            let is_here = Some(&machine) == self.state().machine.as_ref();
            return Ok((!is_here).then_some(machine));
        }

        if self.runtime.may_run(group).await? {
            return Ok(None);
        }

        let Reply::Machines(machines) = self.command(Command::ListMachines).await? else {
            return Err(Problem::other("Mycelium Runtime gave an odd answer"));
        };
        let allowed = self.runtime.machines_of(group).await?;
        let mut others = machines.into_iter();
        let found = others.find(|it| it.is_online && allowed.contains(&it.machine));
        Ok(found.map(|it| it.machine))
    }

    /// Sends a message to an assistant from the machine it works on, and starts
    /// its chat if it has none. A repeat does neither twice. `phone` is the one that asks
    /// for it, if one does.
    pub async fn write_to_assistant(
        &self,
        group: Option<GroupId>,
        id: AssistantId,
        prompt: PromptId,
        content: RawJson,
        phone: Option<&MachineId>,
    ) -> Result<ChatId, Problem> {
        let assistant: Assistant = self.read_record(group, &Key::Assistant(id)).await?;
        if let Some(machine) = self.other_home(group, id, &assistant).await? {
            let request = message::Request::WriteToAssistant {
                group,
                assistant: id,
                prompt,
                content,
            };
            return started(Box::pin(self.ask_machine(machine, request, phone)).await?);
        }

        let chat = self.chat_of(group, id, &assistant).await?;
        let sent = self.command(Command::SendPrompt {
            chat,
            prompt,
            content: content.clone(),
        });
        match sent.await {
            Ok(_) => Ok(chat),
            Err(problem) if problem.is_refusal(ErrorReason::ChatNotFound) => {
                let was_listed = self.state().chats.remove(&chat).is_some();
                if !was_listed {
                    return Err(problem);
                }

                Box::pin(self.write_to_assistant(group, id, prompt, content, phone)).await
            }
            Err(problem) => Err(problem),
        }
    }

    pub async fn read_record<T: serde::de::DeserializeOwned>(
        &self,
        group: Option<GroupId>,
        key: &Key,
    ) -> Result<T, Problem> {
        let record = self.runtime.read(key.address(group)).await?;
        let record = record.ok_or(Problem::Gone)?;
        record.value.read().map_err(|_| Problem::Newer)
    }
}

fn started(reply: message::Reply) -> Result<ChatId, Problem> {
    match reply {
        message::Reply::Started { chat } => Ok(chat),
        _ => Err(Problem::other("The other machine gave another answer")),
    }
}

fn can_claim(run: &Run, machine: &MachineId, now: Timestamp) -> bool {
    !run.is_done && (run.machine == *machine || run.until < now)
}

/// The last run that was due after `since`, up to `now`.
fn latest_run(schedule: &Schedule, since: Timestamp, now: Timestamp) -> Option<Timestamp> {
    let mut latest = None;
    let mut after = since;
    while let Some(run) = next_run(schedule, after).filter(|run| *run <= now) {
        latest = Some(run);
        after = run;
    }

    latest
}

/// The first run after a moment. `None` once a schedule for one day is over, and for
/// one that is paused.
fn next_run(schedule: &Schedule, after: Timestamp) -> Option<Timestamp> {
    if schedule.is_paused {
        return None;
    }

    let after = after.max(schedule.since);
    let minute = u64::from(schedule.minute) * MINUTE_MS;
    let (start, every) = match schedule.repeats {
        Repeats::Once(day) => {
            let at = Timestamp(day + minute);
            return (at > after).then_some(at);
        }
        Repeats::Hourly => (minute % HOUR_MS, HOUR_MS),
        _ => (minute, DAY_MS),
    };
    let passed = (after.0 + every - start) / every;
    let mut at = Timestamp(passed * every + start);
    for _ in 0..=31 {
        if is_on_day(schedule.repeats, at) {
            return Some(at);
        }

        at = Timestamp(at.0 + every);
    }

    None
}

fn is_on_day(repeats: Repeats, at: Timestamp) -> bool {
    let Some(date) = i64::try_from(at.0)
        .ok()
        .and_then(|at| Instant::from_millisecond(at).ok())
        .map(|at| at.to_zoned_datetime(TimeZone::UTC).date())
    else {
        return false;
    };
    match repeats {
        Repeats::Weekdays => !matches!(date.weekday(), Weekday::Saturday | Weekday::Sunday),
        Repeats::Weekly(day) => i16::from(date.weekday().to_monday_zero_offset()) == i16::from(day),
        Repeats::Monthly(day) => {
            i16::from(date.day()) == i16::from(day).min(i16::from(date.days_in_month()))
        }
        Repeats::Hourly | Repeats::Daily | Repeats::Once(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Thursday 1 January 2026, 00:00 UTC.
    const NEW_YEAR: u64 = 1_767_225_600_000;

    fn runs(repeats: Repeats, minute: u16, count: usize) -> Vec<(u64, u64)> {
        let schedule = Schedule {
            name: "Check".to_owned(),
            message: "Check".to_owned(),
            repeats,
            minute,
            since: Timestamp(NEW_YEAR),
            is_paused: false,
        };
        let mut at = Timestamp(NEW_YEAR);
        let mut runs = Vec::new();
        while let Some(next) = next_run(&schedule, at).filter(|_| runs.len() < count) {
            runs.push((
                (next.0 - NEW_YEAR) / DAY_MS + 1,
                (next.0 % DAY_MS) / MINUTE_MS,
            ));
            at = next;
        }

        runs
    }

    #[test]
    fn a_schedule_runs_on_its_days_and_never_twice() {
        assert_eq!(runs(Repeats::Hourly, 135, 2), [(1, 15), (1, 75)]);
        assert_eq!(runs(Repeats::Daily, 540, 2), [(1, 540), (2, 540)]);
        assert_eq!(runs(Repeats::Daily, 0, 2), [(2, 0), (3, 0)]);
        assert_eq!(
            runs(Repeats::Weekdays, 540, 3),
            [(1, 540), (2, 540), (5, 540)]
        );
        assert_eq!(runs(Repeats::Weekly(0), 540, 2), [(5, 540), (12, 540)]);
        assert_eq!(runs(Repeats::Monthly(31), 540, 2), [(31, 540), (59, 540)]);
        let once = Repeats::Once(NEW_YEAR + 2 * DAY_MS);
        assert_eq!(runs(once, 540, 5), [(3, 540)]);
    }
}

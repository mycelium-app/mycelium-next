//! Turns the assistants and projects of Mycelium into records of Workspaces.

use std::{
    collections::BTreeSet,
    path::{Component, Path},
};

use jiff::{Timestamp as Instant, tz::TimeZone};
use runtime_protocol::id::{GroupId, MachineId, Timestamp};
use serde::{Deserialize, Serialize};
use workspaces_protocol::{
    import::{Found, FoundAssistant, FoundProject},
    record::{
        Assistant, AssistantId, ProjectId, Repeats, Schedule, ScheduleId, secret_name_problem,
    },
};

const LARGEST_RECORD: usize = 64 * 1024;
const LONGEST_SCHEDULE_NAME: usize = 60;
const DAY: i32 = 24 * 60;
/// Mycelium lists the instructions among the files too.
const INSTRUCTIONS: &str = "AGENTS.md";

/// What Mycelium answers about its setup, without what is not for Workspaces.
#[derive(Clone, Debug, Deserialize)]
pub struct Mycelium {
    pub machines: Vec<Machine>,
    pub assistants: Vec<Known>,
    pub schedules: Vec<KnownSchedule>,
    pub projects: Vec<KnownProject>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// The one machine here with its name or host name.
    pub runtime_machine: Option<MachineId>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Known {
    pub id: AssistantId,
    pub name: String,
    pub description: Option<String>,
    pub group_id: Option<GroupId>,
    pub icon: Option<String>,
    pub colour: Option<String>,
    pub picture: Option<String>,
    pub archived_at: Option<String>,
    pub keeps_todos: bool,
    pub instructions: Option<String>,
    pub secrets: Vec<String>,
    pub files: Vec<KnownFile>,
    pub actions: Vec<Action>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct KnownFile {
    pub path: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Action {}

#[derive(Clone, Debug, Deserialize)]
pub struct KnownSchedule {
    pub id: ScheduleId,
    pub prompt: String,
    pub cron: String,
    pub time_zone: String,
    pub assistant_id: Option<AssistantId>,
    pub action_id: Option<String>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct KnownProject {
    pub id: ProjectId,
    pub name: String,
    pub group_id: Option<GroupId>,
    pub archived_at: Option<String>,
    pub checkouts: Vec<Checkout>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Checkout {
    pub machine_id: String,
    pub path: String,
}

/// Everything in Mycelium that can come here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub assistants: Vec<NewAssistant>,
    pub projects: Vec<NewProject>,
    /// What belongs to none of them, for a person to read.
    pub left_out: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAssistant {
    pub id: AssistantId,
    pub group: Option<GroupId>,
    pub record: Assistant,
    pub instructions: Option<String>,
    pub secrets: BTreeSet<String>,
    pub schedules: Vec<(ScheduleId, Schedule)>,
    /// Paths inside its folder.
    pub files: Vec<String>,
    /// For a person to read, without full stops.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewProject {
    pub id: ProjectId,
    pub group: Option<GroupId>,
    pub name: String,
    pub folders: Vec<NewFolder>,
    /// For a person to read, without full stops.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewFolder {
    pub machine: MachineId,
    pub machine_name: String,
    pub path: String,
}

impl Mycelium {
    pub fn plan(&self, now: Timestamp) -> Plan {
        let assistants = self.assistants.iter();
        let assistants = assistants.filter(|known| known.archived_at.is_none());
        let projects = self.projects.iter();
        let projects = projects.filter(|known| known.archived_at.is_none());
        Plan {
            assistants: assistants.map(|known| self.assistant(known, now)).collect(),
            projects: projects
                .map(|known| project(known, &self.machines))
                .collect(),
            left_out: self.left_out(),
        }
    }

    fn assistant(&self, known: &Known, now: Timestamp) -> NewAssistant {
        let mut notes = Vec::new();
        let schedules = self.schedules_of(known.id, now, &mut notes);
        let (secrets, refused): (BTreeSet<String>, BTreeSet<String>) = known
            .secrets
            .iter()
            .cloned()
            .partition(|name| secret_name_problem(name).is_none());
        if !secrets.is_empty() {
            let secrets = count(secrets.len(), "secret");
            notes.push(format!("Type in {secrets} again"));
        }

        for name in refused {
            notes.push(format!(
                "Left out the secret {name}, because Workspaces cannot use this name"
            ));
        }

        let files = known.files.iter().map(|file| file.path.clone());
        let files = files.filter(|path| path != INSTRUCTIONS);
        let (files, refused): (Vec<String>, Vec<String>) = files.partition(|path| is_inside(path));
        if !refused.is_empty() {
            let files = count(refused.len(), "file");
            notes.push(format!("Left out {files} outside its folder"));
        }

        let instructions = known.instructions.clone().filter(|text| !text.is_empty());
        let has_instructions = instructions.is_some();
        let instructions = instructions.filter(fits);
        if has_instructions && instructions.is_none() {
            notes.push("Left out the instructions, which are over 64 KB".to_owned());
        }

        if !known.actions.is_empty() {
            let actions = count(known.actions.len(), "action");
            notes.push(format!("Left out {actions}"));
        }

        let has_description = known.description.as_ref().is_some_and(|it| !it.is_empty());
        let others = [
            (known.picture.is_some(), "picture"),
            (has_description, "description"),
            (known.keeps_todos, "rule to keep a to-do list"),
        ];
        for (is_there, what) in others {
            if is_there {
                notes.push(format!("Left out the {what}"));
            }
        }

        NewAssistant {
            id: known.id,
            group: known.group_id,
            record: Assistant {
                name: known.name.trim().to_owned(),
                icon: icon(known.icon.as_deref()).to_owned(),
                colour: colour(known.colour.as_deref()).to_owned(),
                route: None,
                machine: None,
                created_at: now,
                new_chat: None,
            },
            instructions,
            secrets,
            schedules,
            files,
            notes,
        }
    }

    fn schedules_of(
        &self,
        assistant: AssistantId,
        now: Timestamp,
        notes: &mut Vec<String>,
    ) -> Vec<(ScheduleId, Schedule)> {
        let mut schedules = Vec::new();
        let mut of_times = Vec::new();
        let mut left_out = Vec::new();
        let mut with_model = 0;
        let all = self.schedules.iter();
        for known in all.filter(|known| known.assistant_id == Some(assistant)) {
            match known.convert(now) {
                Ok((schedule, note)) => {
                    of_times.extend(note);
                    schedules.push((known.id, schedule));
                    with_model += usize::from(known.model.is_some());
                }
                Err(reason) => {
                    let name = short_name(&known.prompt);
                    left_out.push(format!("Left out the schedule “{name}”, {reason}"));
                }
            }
        }

        match schedules.len() {
            0 => {}
            1 => notes.push("1 schedule is paused".to_owned()),
            many => notes.push(format!("{many} schedules are paused")),
        }

        notes.append(&mut of_times);
        if with_model > 0 {
            let of = count(with_model, "schedule");
            notes.push(format!("Left out the model of {of}"));
        }

        notes.append(&mut left_out);
        schedules
    }

    fn left_out(&self) -> Vec<String> {
        let archived = |assistant: &&Known| assistant.archived_at.is_some();
        let gone = |project: &&KnownProject| project.archived_at.is_some();
        let of_chats = |schedule: &&KnownSchedule| schedule.assistant_id.is_none();
        let counted = [
            (
                self.assistants.iter().filter(archived).count(),
                ["1 archived assistant", "archived assistants"],
            ),
            (
                self.projects.iter().filter(gone).count(),
                ["1 archived project", "archived projects"],
            ),
            (
                self.schedules.iter().filter(of_chats).count(),
                [
                    "1 schedule of a chat that is no assistant",
                    "schedules of chats that are no assistants",
                ],
            ),
        ];
        let some = counted.into_iter().filter(|(number, _)| *number > 0);
        some.map(|(number, [one, many])| match number {
            1 => format!("Left out {one}"),
            _ => format!("Left out {number} {many}"),
        })
        .collect()
    }
}

impl KnownSchedule {
    /// With a note if it runs at another time for a part of the year. The error goes on
    /// a sentence about the schedule.
    fn convert(&self, now: Timestamp) -> Result<(Schedule, Option<String>), &'static str> {
        if self.action_id.is_some() {
            return Err("which runs an action");
        }

        if self.prompt.trim().is_empty() {
            return Err("which has no message");
        }

        let times = times(&self.cron, &self.time_zone, now)
            .ok_or("whose times cannot be set in Workspaces")?;
        let schedule = Schedule {
            name: short_name(&self.prompt),
            message: self.prompt.clone(),
            repeats: times.repeats,
            minute: times.minute,
            since: now,
            is_paused: true,
        };
        if !fits(&schedule) {
            return Err("whose message is over 64 KB");
        }

        let note = times.loses_summer_time.then(|| {
            let (hour, minute) = (times.minute / 60, times.minute % 60);
            format!(
                "“{}” runs at {hour:02}:{minute:02} UTC all year, also in summer time",
                schedule.name
            )
        });
        Ok((schedule, note))
    }
}

impl Plan {
    pub fn found(
        &self,
        assistants_here: &BTreeSet<AssistantId>,
        projects_here: &BTreeSet<ProjectId>,
    ) -> Found {
        let assistants = self.assistants.iter().map(|new| FoundAssistant {
            id: new.id,
            name: new.record.name.clone(),
            icon: new.record.icon.clone(),
            colour: new.record.colour.clone(),
            files: new.files.len(),
            schedules: new.schedules.len(),
            is_here: assistants_here.contains(&new.id),
        });
        let projects = self.projects.iter().map(|new| {
            let folders = new.folders.iter();
            FoundProject {
                id: new.id,
                name: new.name.clone(),
                group: new.group,
                machines: folders.map(|folder| folder.machine_name.clone()).collect(),
                is_here: projects_here.contains(&new.id),
            }
        });
        Found {
            assistants: assistants.collect(),
            projects: projects.collect(),
        }
    }
}

fn project(known: &KnownProject, machines: &[Machine]) -> NewProject {
    let mut folders: Vec<NewFolder> = Vec::new();
    let mut notes = Vec::new();
    for Checkout { machine_id, path } in &known.checkouts {
        let mut there = machines.iter();
        let there = there.find(|machine| machine.id == *machine_id);
        let name = there.map_or("another machine", |there| there.name.as_str());
        let Some(machine) = there.and_then(|there| there.runtime_machine.clone()) else {
            notes.push(format!(
                "Left out the folder on {name}, which is no machine here"
            ));
            continue;
        };

        if folders.iter().any(|folder| folder.machine == machine) {
            notes.push(format!(
                "Left out {path} on {name}, because a project has one folder on a machine"
            ));
            continue;
        }

        folders.push(NewFolder {
            machine,
            machine_name: name.to_owned(),
            path: path.clone(),
        });
    }

    NewProject {
        id: known.id,
        group: known.group_id,
        name: known.name.trim().to_owned(),
        folders,
        notes,
    }
}

/// "1 file" or "2 files".
pub fn count(number: usize, what: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {what}{plural}")
}

fn fits(value: &impl Serialize) -> bool {
    let written = serde_json::to_string(value);
    written.is_ok_and(|written| written.len() <= LARGEST_RECORD)
}

fn is_inside(path: &str) -> bool {
    let mut parts = Path::new(path).components();
    !path.is_empty() && parts.all(|part| matches!(part, Component::Normal(_)))
}

/// The start of the first line of a message.
fn short_name(message: &str) -> String {
    let line = message.trim().lines().next().unwrap_or_default().trim();
    if line.chars().count() <= LONGEST_SCHEDULE_NAME {
        return line.to_owned();
    }

    let kept: String = line.chars().take(LONGEST_SCHEDULE_NAME - 1).collect();
    format!("{}…", kept.trim_end())
}

fn icon(name: Option<&str>) -> &str {
    match name {
        Some("home" | "house") => "house",
        Some(name @ ("briefcase" | "code" | "star" | "book" | "flask" | "basket")) => name,
        _ => "speech",
    }
}

fn colour(name: Option<&str>) -> &str {
    match name {
        Some("amber") => "yellow",
        Some("rose") => "pink",
        Some("violet") => "purple",
        Some(name @ ("blue" | "green")) => name,
        _ => "grey",
    }
}

struct Times {
    repeats: Repeats,
    /// Of the day, in UTC.
    minute: u16,
    /// It keeps to UTC as its zone is now, and the zone changes later.
    loses_summer_time: bool,
}

/// `None` for what a schedule here cannot say.
fn times(cron: &str, zone: &str, now: Timestamp) -> Option<Times> {
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hour, day, "*", weekday] = fields[..] else {
        return None;
    };
    let minute = i32::from(number(minute, 0..=59)?);
    let zone = TimeZone::get(zone).ok()?;
    let now = Instant::from_millisecond(i64::try_from(now.0).ok()?).ok()?;
    let ahead = zone.to_offset(now).seconds() / 60;
    if (hour, day, weekday) == ("*", "*", "*") {
        let mut later = zone.following(now).take(4);
        let keeps_minute = later.all(|change| (change.offset().seconds() / 60 - ahead) % 60 == 0);
        return keeps_minute.then_some(Times {
            repeats: Repeats::Hourly,
            minute: (minute - ahead).rem_euclid(60).try_into().ok()?,
            loses_summer_time: false,
        });
    }

    let hour = i32::from(number(hour, 0..=23)?);
    let minute = hour * 60 + minute - ahead;
    let moved = minute.div_euclid(DAY);
    let repeats = match (day, weekday) {
        ("*", "*") => Repeats::Daily,
        ("*", "1-5") if moved == 0 => Repeats::Weekdays,
        ("*", weekday) => {
            let from_monday = i32::from(number(weekday, 0..=7)?) + 6 + moved;
            Repeats::Weekly(from_monday.rem_euclid(7).try_into().ok()?)
        }
        (day, "*") if moved == 0 => Repeats::Monthly(number(day, 1..=28)?.try_into().ok()?),
        _ => return None,
    };
    Some(Times {
        repeats,
        minute: minute.rem_euclid(DAY).try_into().ok()?,
        loses_summer_time: zone.following(now).next().is_some(),
    })
}

fn number(text: &str, allowed: std::ops::RangeInclusive<u16>) -> Option<u16> {
    let number = text.parse().ok()?;
    allowed.contains(&number).then_some(number)
}
